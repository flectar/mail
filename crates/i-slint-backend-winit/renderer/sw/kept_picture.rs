//! What softbuffer's buffer still holds of the window. The window system can discard what was
//! presented, as when a window is mapped or was covered. The picture then only has to be
//! presented again, as long as the buffer has all of it.

use core::cell::Cell;

pub struct KeptPicture {
    /// Every pixel of the buffer is the window's. After its pages were given back, only what is
    /// drawn since is there, until a frame draws everything.
    whole: Cell<bool>,
    /// The window doesn't show what was presented.
    discarded: Cell<bool>,
}

impl KeptPicture {
    /// Of a window that hasn't shown anything.
    pub fn new() -> Self {
        Self {
            whole: Cell::new(false),
            discarded: Cell::new(true),
        }
    }

    /// The window system discarded what was presented.
    pub fn discard(&self) {
        self.discarded.set(true);
    }

    /// The buffer's pages were given back. Its age stays 1, as frames that only draw what changed
    /// still can.
    pub fn give_back(&self) {
        self.whole.set(false);
    }

    /// Before a frame goes into a buffer of this age. Returns whether it has to draw everything,
    /// whatever the age says.
    pub fn draws_all(&self, age: u8) -> bool {
        if age == 0 {
            self.whole.set(false);
        }
        self.discarded.get() && !self.whole.get()
    }

    /// After the frame. Returns whether to present everything, and not only what was drawn.
    pub fn drawn(&self, everything: bool) -> bool {
        if everything {
            self.whole.set(true);
        }
        self.discarded.take()
    }
}
