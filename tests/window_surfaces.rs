//! On macOS a frame is drawn into a surface that isn't on screen, after what
//! that one lacks was copied from the one that is. Whichever it is, it has to
//! come out as if the whole window were drawn again.
#[path = "../crates/i-slint-backend-winit/renderer/sw/kept_surfaces.rs"]
mod kept_surfaces;

use kept_surfaces::{KeptSurfaces, Rect, damage, set_bits};
use std::{cell::RefCell, collections::HashSet};

const WIDTH: usize = 64;
const HEIGHT: usize = 40;
/// Rows are padded, as the system's may be.
const STRIDE: usize = 80;
const ALPHA: u32 = 0xff00_0000;

/// Numbers that look random and are the same in every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

struct Surface {
    id: usize,
    pixels: Vec<u32>,
    volatile: bool,
}

/// Copies `rects` from one surface to another. The strides are pixels in a row
/// of each.
fn copy(to: (&mut [u32], usize), from: (&[u32], usize), rects: &[Rect]) {
    for &[x, y, w, h] in rects {
        for row in y..y + h {
            to.0[row * to.1 + x..][..w].copy_from_slice(&from.0[row * from.1 + x..][..w]);
        }
    }
}

fn whole_rows(pixels: &[u32], stride: usize) -> Vec<u32> {
    pixels
        .chunks(stride)
        .flat_map(|row| &row[..WIDTH])
        .copied()
        .collect()
}

#[test]
fn a_frame_in_any_surface_shows_everything() {
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let mut surfaces = KeptSurfaces::new();
    // What a window drawn as a whole each time shows.
    let mut expected = vec![0_u32; WIDTH * HEIGHT];
    let mut on_screen = vec![0_u32; WIDTH * HEIGHT];
    let held = RefCell::new(HashSet::new());
    let (mut made, mut waited, mut unchanged, mut emptied, mut most) = (0, 0, 0, 0, 0);
    let mut hidden = 0;
    let mut waiting: Vec<Rect> = Vec::new();
    let mut last = None;

    for frame in 0..6000_u32 {
        // The window server lets go of the surfaces when it likes.
        held.borrow_mut().retain(|_| numbers.below(3) != 0);
        if numbers.below(500) == 0 {
            surfaces.clear();
            if numbers.below(2) == 0 {
                // The window was hidden, and its layer shows nothing any more.
                hidden += 1;
                on_screen.fill(0);
                assert!(surfaces.is_empty() && surfaces.shown().is_none());
            }
        }
        if numbers.below(20) == 0 {
            // A rest, in which the system may take what isn't on screen.
            for spare in surfaces.spare() {
                let spare: &mut Surface = &mut spare.surface;
                if !held.borrow().contains(&spare.id) {
                    spare.volatile = true;
                }
            }
        }

        // Up to four changes, and sometimes none.
        for _ in 0..numbers.below(5) {
            let (x, y) = (numbers.below(WIDTH), numbers.below(HEIGHT));
            let (w, h) = (
                1 + numbers.below(WIDTH - x),
                1 + numbers.below((HEIGHT - y).min(9)),
            );
            let color = frame * 7 + 1;
            for row in y..y + h {
                expected[row * WIDTH + x..][..w].fill(color);
            }
            waiting.push([x, y, w, h]);
        }

        let whole = surfaces.is_empty();
        let taken = surfaces.take(
            (WIDTH, HEIGHT),
            |surface| held.borrow().contains(&surface.id),
            || {
                made += 1;
                Ok::<_, ()>(Surface {
                    id: made,
                    pixels: vec![0; STRIDE * HEIGHT],
                    volatile: false,
                })
            },
        );
        let Some(mut next) = taken.unwrap() else {
            // What changed is drawn with the next frame.
            waited += 1;
            continue;
        };
        // Often nobody holds the one on screen, and still it isn't drawn into.
        let shown = surfaces.shown().map(|surface| surface.id);
        assert_ne!(shown, Some(next.surface.id));
        assert!(whole || shown == last, "the one on screen is still there");
        if std::mem::take(&mut next.surface.volatile) && numbers.below(2) == 0 {
            emptied += 1;
            next.surface.pixels.fill(0);
            next.stale = vec![[0, 0, WIDTH, HEIGHT]];
        }
        let changed = if whole {
            vec![[0, 0, WIDTH, HEIGHT]]
        } else {
            if !next.stale.is_empty() {
                let shown = &surfaces.shown().unwrap().pixels;
                copy(
                    (&mut next.surface.pixels, STRIDE),
                    (shown, STRIDE),
                    &next.stale,
                );
            }
            std::mem::take(&mut waiting)
        };
        if changed.is_empty() {
            unchanged += 1;
            assert_eq!(whole_rows(&next.surface.pixels, STRIDE), on_screen);
            surfaces.put_back(next);
            continue;
        }
        waiting.clear();
        copy(
            (&mut next.surface.pixels, STRIDE),
            (&expected, WIDTH),
            &changed,
        );
        set_bits(&mut next.surface.pixels, STRIDE, &changed, ALPHA);
        on_screen = whole_rows(&next.surface.pixels, STRIDE);
        let opaque: Vec<u32> = expected.iter().map(|pixel| pixel | ALPHA).collect();
        assert!(on_screen == opaque, "frame {frame}");
        held.borrow_mut().insert(next.surface.id);
        last = Some(next.surface.id);
        surfaces.presented(next, &changed);
        most = most.max(surfaces.spare().len() + 1);
    }
    assert_eq!(most, 3);
    assert!(hidden > 2, "{hidden}");
    assert!(
        waited > 100 && unchanged > 100 && emptied > 100,
        "all of it came: {waited} {unchanged} {emptied}"
    );
}

#[test]
fn the_surface_on_screen_stays_the_shown_one() {
    let mut surfaces = KeptSurfaces::new();
    let present = |surfaces: &mut KeptSurfaces<u8>, held: &[u8], made: u8, damage: &[Rect]| {
        let next = surfaces
            .take(
                (9, 9),
                |surface| held.contains(surface),
                || Ok::<_, ()>(made),
            )
            .unwrap()
            .unwrap();
        if damage.is_empty() {
            surfaces.put_back(next);
        } else {
            surfaces.presented(next, damage);
        }
    };
    present(&mut surfaces, &[], 1, &[[0, 0, 9, 9]]);
    present(&mut surfaces, &[1], 2, &[[1, 1, 2, 2]]);
    assert_eq!(surfaces.shown(), Some(&2));
    // Made, or taken from either place, for a frame without a change.
    present(&mut surfaces, &[1, 2], 3, &[]);
    assert_eq!(surfaces.shown(), Some(&2));
    present(&mut surfaces, &[3, 2], 4, &[]);
    assert_eq!(surfaces.shown(), Some(&2));
    present(&mut surfaces, &[1, 2], 4, &[]);
    assert_eq!(surfaces.shown(), Some(&2));
    assert_eq!(surfaces.spare().len(), 2);
    assert!(
        surfaces
            .take((9, 9), |_| true, || Ok::<_, ()>(4))
            .unwrap()
            .is_none(),
        "no fourth one"
    );
}

#[test]
fn nothing_is_drawn_into_the_one_on_screen() {
    let mut surfaces = KeptSurfaces::new();
    let mut made = 0;
    // Nobody ever holds one, as far as the window server says.
    let mut frame = |surfaces: &mut KeptSurfaces<u8>, damage: Rect| {
        let next = surfaces.take(
            (9, 9),
            |_| false,
            || {
                made += 1;
                Ok::<_, ()>(made)
            },
        );
        let next = next.unwrap().unwrap();
        let taken = (next.surface, next.stale.clone());
        surfaces.presented(next, &[damage]);
        taken
    };
    let whole = [0, 0, 9, 9];
    assert_eq!(frame(&mut surfaces, whole), (1, vec![whole]));
    assert_eq!(frame(&mut surfaces, [1, 1, 2, 2]), (2, vec![whole]));
    // From here on two are enough, and each lacks what the other one got.
    assert_eq!(frame(&mut surfaces, [3, 3, 1, 1]), (1, vec![[1, 1, 2, 2]]));
    assert_eq!(frame(&mut surfaces, [5, 5, 1, 1]), (2, vec![[3, 3, 1, 1]]));

    let held = |surface: &u8| *surface == 1;
    let third = surfaces.take((9, 9), held, || Ok::<_, ()>(7));
    assert_eq!(third.unwrap().unwrap().surface, 7, "2 is free but shown");
}

#[test]
fn damage_is_cut_to_the_frame() {
    let region = [
        (-5, 2, 10, 3),
        (95, 48, 10, 10),
        (200, 0, 5, 5),
        (i32::MAX, 0, 5, 5),
    ];
    assert_eq!(
        damage(region.into_iter(), (100, 50)),
        [[0, 2, 5, 3], [95, 48, 5, 2]]
    );
}

#[test]
fn a_long_list_of_what_is_missing_becomes_its_bounds() {
    let mut surfaces = KeptSurfaces::new();
    let take = |surfaces: &mut KeptSurfaces<u8>, name| {
        surfaces
            .take((99, 99), |surface| *surface != name, || Ok::<_, ()>(name))
            .unwrap()
            .unwrap()
    };
    let first = take(&mut surfaces, 1);
    surfaces.presented(first, &[[0, 0, 99, 99]]);
    let second = take(&mut surfaces, 2);
    surfaces.presented(second, &[[10, 10, 5, 5]]);
    for at in 0..7 {
        // The other two in turns, as the one on screen isn't taken.
        let other = take(&mut surfaces, if at % 2 == 0 { 3 } else { 2 });
        surfaces.presented(other, &[[20 + at, 0, 1, 1]]);
    }
    let first = take(&mut surfaces, 1);
    assert_eq!(first.stale.len(), 8);
    surfaces.put_back(first);
    // Nothing is missing any more, and nine changes are one rectangle.
    let many: Vec<Rect> = (0..9).map(|at| [at, 40 + at, 2, 2]).collect();
    let second = take(&mut surfaces, 2);
    surfaces.presented(second, &many);
    assert_eq!(take(&mut surfaces, 1).stale, [[0, 40, 10, 10]]);
}
