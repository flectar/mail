//! Who hears what Android tells of the network. Its process outlives a
//! window, and the next one has a mail store of its own, so what is told goes
//! to the window there is now.

use flectar_mail_core::connectivity::Report;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

type Register = Box<dyn Fn(bool) -> bool + Send + Sync>;
type Reported = Arc<dyn Fn(Report) + Send + Sync>;

pub(super) struct NetworkWatch {
    /// Has the system call back (`true`), upon which it answers right away,
    /// or stop. Whether that worked.
    register: OnceLock<Register>,
    window: Mutex<Option<Reported>>,
    /// One at a time has the system call back or stop.
    order: Mutex<()>,
}

impl NetworkWatch {
    pub(super) const fn new() -> Self {
        Self {
            register: OnceLock::new(),
            window: Mutex::new(None),
            order: Mutex::new(()),
        }
    }

    /// Supply what registers with the system, once.
    pub(super) fn configure(&self, register: impl Fn(bool) -> bool + Send + Sync + 'static) {
        let _ = self.register.set(Box::new(register));
    }

    /// The system told of the network.
    pub(super) fn told(&self, report: Report) {
        let window = lock(&self.window).clone();
        if let Some(reported) = window {
            reported(report);
        }
    }

    /// Tell `reported` from now on, and nobody else.
    pub(super) fn follow(
        &self,
        reported: impl Fn(Report) + Send + Sync + 'static,
        in_front: impl Fn() -> bool,
        cost: impl Fn() -> Option<Report>,
    ) {
        *lock(&self.window) = Some(Arc::new(reported));
        // Registered anew, the system answers this window too.
        self.register(|| false, &cost);
        self.register(in_front, cost);
    }

    /// The app came to the front or left it, as `in_front` says. The system
    /// calls back only while it is there, so that nothing wakes it in the
    /// background. When it won't, `cost` is read at least.
    pub(super) fn register(&self, in_front: impl Fn() -> bool, cost: impl Fn() -> Option<Report>) {
        let _order = lock(&self.order);
        let Some(register) = self.register.get() else {
            return;
        };
        if lock(&self.window).is_none() {
            return;
        }
        let in_front = in_front();
        if !register(in_front)
            && in_front
            && let Some(cost) = cost()
        {
            self.told(cost);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn costs(metered: bool) -> Report {
        Report {
            metered: Some(metered),
            ..Report::default()
        }
    }

    type Heard = Arc<Mutex<Vec<Report>>>;

    fn window(watch: &NetworkWatch) -> Heard {
        let heard = Heard::default();
        let told = Arc::clone(&heard);
        watch.follow(
            move |report| lock(&told).push(report),
            || true,
            || Some(costs(true)),
        );
        heard
    }

    /// A system that answers whoever registers, as Android does, unless it is
    /// registered already.
    fn system(watch: &'static NetworkWatch) -> Arc<AtomicBool> {
        let registered = Arc::new(AtomicBool::new(false));
        let now = Arc::clone(&registered);
        watch.configure(move |register| {
            if !now.swap(register, Ordering::SeqCst) && register {
                watch.told(costs(false));
            }
            true
        });
        registered
    }

    #[test]
    fn the_window_there_is_now_hears_of_the_network() {
        static WATCH: NetworkWatch = NetworkWatch::new();
        let registered = system(&WATCH);
        // No window yet.
        WATCH.register(|| true, || None);
        assert!(!registered.load(Ordering::SeqCst));

        let first = window(&WATCH);
        assert_eq!(*lock(&first), [costs(false)]);
        // The next one gets an answer of its own, and all that follows.
        let second = window(&WATCH);
        assert_eq!(*lock(&second), [costs(false)]);
        WATCH.told(costs(true));
        assert_eq!(*lock(&second), [costs(false), costs(true)]);
        assert_eq!(lock(&first).len(), 1);

        WATCH.register(|| false, || None);
        assert!(!registered.load(Ordering::SeqCst));
    }

    #[test]
    fn a_system_that_calls_nobody_back_is_asked_on_each_return() {
        static WATCH: NetworkWatch = NetworkWatch::new();
        WATCH.configure(|_| false);
        let heard = window(&WATCH);
        assert_eq!(*lock(&heard), [costs(true)]);
        WATCH.register(|| false, || Some(costs(false)));
        assert_eq!(lock(&heard).len(), 1);
        WATCH.register(|| true, || Some(costs(false)));
        assert_eq!(*lock(&heard), [costs(true), costs(false)]);
    }
}
