//! The notice of messages being saved as files (#1672), which can take minutes
//! and goes on beside everything else: others may cover it, and it comes back
//! after them. How each save ended is told in every case.
use super::*;
use tokio::sync::oneshot;

/// The saves that run, and what the user hasn't been told of those that ended.
#[derive(Default)]
pub(super) struct Saves {
    /// The number of each that runs, and what stops it.
    running: Vec<(u64, Option<oneshot::Sender<()>>)>,
    last: u64,
    /// One has run for long enough to show.
    slow: bool,
    /// The user closed the notice, or chose Cancel.
    closed: bool,
    /// How saves ended. The first one stays here while its notice shows, so
    /// that it comes back if another takes its place.
    ended: std::collections::VecDeque<Ended>,
    timer: slint::Timer,
}

/// How a save ended, as its notice tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) text: UiMessage,
    /// A second line, or nothing.
    pub(crate) note: UiMessage,
    /// Not everything was saved, so it stays until the user closes it.
    pub(crate) stays: bool,
}

/// A save starts, which ends early once `stop` is told or dropped. Returns
/// its number for [`ended`].
pub(crate) fn saving(stop: oneshot::Sender<()>) -> u64 {
    let mut number = 0;
    with_undo(|undo| {
        let mut saves = undo.saves.borrow_mut();
        saves.last += 1;
        number = saves.last;
        saves.running.push((number, Some(stop)));
        saves.closed = false;
        let weak = Rc::downgrade(undo);
        saves.timer.start(
            slint::TimerMode::SingleShot,
            WORKING_NOTICE_AFTER,
            move || {
                if let Some(undo) = weak.upgrade() {
                    undo.saves_take_long();
                }
            },
        );
    });
    number
}

/// The save `number` ended: tell so, if there is something to tell.
pub(crate) fn ended(number: u64, told: Vec<Ended>) {
    with_undo(|undo| {
        {
            let mut saves = undo.saves.borrow_mut();
            saves.running.retain(|(running, _)| *running != number);
            saves.ended.extend(told);
            if saves.running.is_empty() {
                saves.timer.stop();
                saves.slow = false;
            }
        }
        // The question for a permission comes back by itself. Any other
        // notice has its time first.
        let shown = undo.shown.borrow().clone();
        match shown {
            Some(Shown::Saving) => undo.hide_notice(),
            None | Some(Shown::Permission(_)) => undo.show_saves(),
            Some(_) => {}
        }
    });
}

impl Undo {
    pub(super) fn saves_take_long(self: &Rc<Self>) {
        self.saves.borrow_mut().slow = true;
        if self.shown.borrow().is_none() {
            self.show_saves();
        }
    }

    /// Show how a save ended, or that one runs, if there is such news.
    pub(super) fn show_saves(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let (ended, runs) = {
            let saves = self.saves.borrow();
            let runs = saves.slow && !saves.closed && !saves.running.is_empty();
            (saves.ended.front().cloned(), runs)
        };
        if let Some(ended) = ended {
            let hide_after = (!ended.stays).then_some(ANSWER_NOTICE_FOR);
            self.show(&app, Shown::Saved, ended.text, "", hide_after);
            app.global::<Notice>().set_note(ended.note);
        } else if runs && self.shown.borrow().is_none() {
            let text = UiMessage::plain("Saving…");
            self.show(&app, Shown::Saving, text, "cancel-save", None);
        }
    }

    /// The notice that showed is gone: `gone` was read, or its time is over.
    pub(super) fn saves_read(&self, gone: Option<&Shown>) {
        if gone == Some(&Shown::Saved) {
            self.saves.borrow_mut().ended.pop_front();
        }
    }

    /// The user closed the notice that messages are being saved. They still
    /// are.
    pub(super) fn close_saves(self: &Rc<Self>) {
        self.saves.borrow_mut().closed = true;
        self.hide_notice();
    }

    /// Save no more messages. How many are saved is told once each save has
    /// ended.
    pub(super) fn cancel_saves(self: &Rc<Self>) {
        for (_, stop) in &mut self.saves.borrow_mut().running {
            stop.take();
        }
        self.close_saves();
    }
}
