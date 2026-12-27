//! Which of a window's surfaces the next frame is drawn into, and what that one lacks. Slint keeps
//! no picture of its own beside them: a surface that is drawn into again first gets what changed
//! since from the one on screen.

/// A rectangle in pixels: x, y, width, height.
pub type Rect = [usize; 4];

/// Surfaces the window server may still hold, beyond which a frame waits for one.
const MAX_SURFACES: usize = 3;
/// Stale rectangles a surface keeps before they are merged into one.
const MAX_STALE: usize = 8;

pub struct Kept<S> {
    pub surface: S,
    /// What changed on screen since this surface was last drawn into.
    pub stale: Vec<Rect>,
    /// Where it was, for a frame that turns out not to change anything.
    index: usize,
}

/// The least recently presented first, so the last one is on screen and holds the whole picture.
pub struct KeptSurfaces<S>(Vec<Kept<S>>);

impl<S> KeptSurfaces<S> {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Forgets them all. The next frame has to be drawn whole.
    pub fn clear(&mut self) {
        self.0 = Vec::new();
    }

    /// Whether no surface holds a picture, so that the next frame has to be drawn whole.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The surface on screen.
    pub fn shown(&self) -> Option<&S> {
        self.0.last().map(|kept| &kept.surface)
    }

    /// The surfaces that aren't on screen.
    pub fn spare(&mut self) -> &mut [Kept<S>] {
        self.0.split_last_mut().map_or(&mut [], |(_, spare)| spare)
    }

    /// Takes out a surface to draw the next frame into, or makes one of `size`. None while the
    /// window server holds as many as there may be. The one on screen is never taken, not even
    /// while the window server says that it doesn't use it: it could read half a frame there,
    /// Core Animation may not notice that the same surface changed, and the others are copied
    /// from it.
    pub fn take<E>(
        &mut self,
        size: (usize, usize),
        in_use: impl Fn(&S) -> bool,
        make: impl FnOnce() -> Result<S, E>,
    ) -> Result<Option<Kept<S>>, E> {
        if let Some(index) = self.spare().iter().position(|kept| !in_use(&kept.surface)) {
            let mut kept = self.0.remove(index);
            kept.index = index;
            return Ok(Some(kept));
        }
        if self.0.len() >= MAX_SURFACES {
            return Ok(None);
        }
        Ok(Some(Kept {
            surface: make()?,
            stale: vec![[0, 0, size.0, size.1]],
            index: 0,
        }))
    }

    /// Puts back a surface that holds what is on screen, as the frame changed nothing. The one on
    /// screen stays the last.
    pub fn put_back(&mut self, mut kept: Kept<S>) {
        kept.stale.clear();
        self.0.insert(kept.index, kept);
    }

    /// Keeps a surface that is on screen now, in which `damage` changed.
    pub fn presented(&mut self, mut kept: Kept<S>, damage: &[Rect]) {
        for other in &mut self.0 {
            add_stale(&mut other.stale, damage);
        }
        kept.stale.clear();
        self.0.push(kept);
    }
}

/// Adds the damage to what a surface lacks, merged into one rectangle when it grows long.
fn add_stale(stale: &mut Vec<Rect>, damage: &[Rect]) {
    stale.extend_from_slice(damage);
    if stale.len() > MAX_STALE {
        let left = stale.iter().map(|r| r[0]).min().unwrap_or(0);
        let top = stale.iter().map(|r| r[1]).min().unwrap_or(0);
        let right = stale.iter().map(|r| r[0] + r[2]).max().unwrap_or(0);
        let bottom = stale.iter().map(|r| r[1] + r[3]).max().unwrap_or(0);
        *stale = vec![[left, top, right - left, bottom - top]];
    }
}

/// The rendered region, each rectangle as x, y, width and height, cut to the frame, which the copy
/// must not pass.
pub fn damage(
    region: impl Iterator<Item = (i32, i32, u32, u32)>,
    (width, height): (usize, usize),
) -> Vec<Rect> {
    let cut = |at: i32, end: usize| (at.max(0) as usize).min(end);
    region
        .filter_map(|(x, y, w, h)| {
            let (left, right) = (cut(x, width), cut(x.saturating_add_unsigned(w), width));
            let (top, bottom) = (cut(y, height), cut(y.saturating_add_unsigned(h), height));
            (left < right && top < bottom).then(|| [left, top, right - left, bottom - top])
        })
        .collect()
}

/// Copies `rects` from one surface to another. The strides are pixels in a row of each.
pub fn copy(to: (&mut [u32], usize), from: (&[u32], usize), rects: &[Rect]) {
    for &[x, y, w, h] in rects {
        for row in y..y + h {
            to.0[row * to.1 + x..][..w].copy_from_slice(&from.0[row * from.1 + x..][..w]);
        }
    }
}

/// Sets `bits` in every pixel of `rects`.
pub fn set_bits(pixels: &mut [u32], stride: usize, rects: &[Rect], bits: u32) {
    if bits == 0 {
        return;
    }
    for &[x, y, w, h] in rects {
        for row in y..y + h {
            for pixel in &mut pixels[row * stride + x..][..w] {
                *pixel |= bits;
            }
        }
    }
}
