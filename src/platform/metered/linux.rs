//! The network and waking on Linux. The desktop portal's network monitor,
//! which Flatpak allows and GNOME and KDE serve, tells whether there is a
//! network and whether it is metered (#253), or else NetworkManager does on
//! the system bus. The kernel tells of waking.

use super::Report;
use flectar_mail_core::tasks::SpawnTask as _;
use futures_util::{FutureExt, StreamExt};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{Connection, Proxy, proxy::SignalStream};

const BUS_TIMEOUT: Duration = Duration::from_secs(3);
/// NetworkManager's `NMMetered`: yes, or a guess of yes, which it gives for
/// a phone's hotspot. 0 is unknown, 2 no, and 4 a guess of no.
const METERED: [u32; 2] = [1, 3];
/// NetworkManager's `NMState` from here on has a default route:
/// `NM_STATE_CONNECTED_SITE`, and `NM_STATE_CONNECTED_GLOBAL`.
const CONNECTED_SITE: u32 = 60;
const NETWORK_MANAGER: &str = "org.freedesktop.NetworkManager";
const NETWORK_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";

pub(super) fn watch(
    reported: impl Fn(Report) + Send + Sync + 'static,
    woke: impl Fn() + Send + Sync + 'static,
    runtime: &tokio::runtime::Handle,
) {
    runtime.spawn_task(async move {
        // The connection the other portals share, so this adds no thread. The
        // limit leaves time for a new one after a portal that never answers.
        let session = tokio::time::timeout(BUS_TIMEOUT * 2, crate::notifications::session_bus());
        if let Ok(Some(session)) = session.await
            && portal(&session, &reported).await
        {
            return;
        }
        if let Some(system) = in_time(Connection::system()).await {
            network_manager(&system, &reported).await;
        }
    });
    runtime.spawn_task(async move {
        if let Err(error) = follow_waking(woke).await {
            tracing::warn!(%error, "waking from sleep won't be noticed");
        }
    });
}

/// The answer of a bus, or of a service on it, that may never come.
async fn in_time<T>(answer: impl Future<Output = zbus::Result<T>>) -> Option<T> {
    tokio::time::timeout(BUS_TIMEOUT, answer).await.ok()?.ok()
}

/// Follow the portal's answer. Whether the portal answered at all.
async fn portal(session: &Connection, reported: &impl Fn(Report)) -> bool {
    let monitor = Proxy::new(
        session,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.NetworkMonitor",
    );
    let Some(monitor) = in_time(monitor).await else {
        return false;
    };
    let Some(mut changes) = in_time(monitor.receive_signal("changed")).await else {
        return false;
    };
    let Some(first) = ask_portal(&monitor).await else {
        return false;
    };
    reported(first);
    // It also tells of routes that come and go, as with a VPN, while its
    // answers stay the same.
    while next(&mut changes).await {
        if let Some(now) = ask_portal(&monitor).await {
            reported(now);
        }
    }
    true
}

/// Wait for a signal, and take all that came with it: one question answers
/// them, and the answer to it would wait behind them.
async fn next(changes: &mut SignalStream<'_>) -> bool {
    let came = changes.next().await.is_some();
    while changes.next().now_or_never().flatten().is_some() {}
    came
}

async fn ask_portal(monitor: &Proxy<'_>) -> Option<Report> {
    let available: bool = in_time(monitor.call("GetAvailable", &())).await?;
    let metered: bool = in_time(monitor.call("GetMetered", &())).await?;
    Some(answer(available, metered, None))
}

/// Follow NetworkManager's answer, where there's no portal.
async fn network_manager(system: &Connection, reported: &impl Fn(Report)) {
    // Asked anew each time, instead of the copies a proxy keeps, which may
    // not have followed the change yet.
    let properties = Proxy::new(
        system,
        NETWORK_MANAGER,
        NETWORK_MANAGER_PATH,
        "org.freedesktop.DBus.Properties",
    );
    let Some(properties) = in_time(properties).await else {
        return;
    };
    let Some(mut changes) = in_time(properties.receive_signal("PropertiesChanged")).await else {
        return;
    };
    if let Some(first) = ask_network_manager(&properties).await {
        reported(first);
    }
    while next(&mut changes).await {
        if let Some(now) = ask_network_manager(&properties).await {
            reported(now);
        }
    }
}

async fn ask_network_manager(properties: &Proxy<'_>) -> Option<Report> {
    let state = property(properties, "State").await?;
    let metered = property(properties, "Metered").await?;
    let primary = property(properties, "PrimaryConnection").await;
    Some(answer(
        u32::try_from(state).ok()? >= CONNECTED_SITE,
        METERED.contains(&u32::try_from(metered).ok()?),
        primary.and_then(|path| {
            let path = OwnedObjectPath::try_from(path).ok()?;
            path.rsplit('/').next()?.parse().ok()
        }),
    ))
}

async fn property(properties: &Proxy<'_>, name: &str) -> Option<OwnedValue> {
    in_time(properties.call("Get", &(NETWORK_MANAGER, name))).await
}

/// Without a network, nothing is known of what the next one costs.
fn answer(available: bool, metered: bool, network: Option<u64>) -> Report {
    Report {
        available: Some(available),
        metered: available.then_some(metered),
        network,
    }
}

/// Call `woke` each time the computer resumes. A timer that is never due and
/// that the kernel cancels when the clock is set (timerfd_create(2)) is also
/// canceled on resuming, and needs no permission, where asking logind takes
/// one in Flatpak. How long the computer slept tells the two apart.
async fn follow_waking(woke: impl Fn()) -> io::Result<()> {
    // SAFETY: an `OwnedFd` stays open, and the same, until it is dropped, and
    // the `AsyncFd` keeps it to itself.
    let timer = unsafe { AsyncFd::register_with_interest(never_due()?, Interest::READABLE)? };
    let mut slept = flectar_mail_core::net::slept();
    loop {
        match timer.async_io(Interest::READABLE, read).await {
            Err(error) if error.raw_os_error() == Some(libc::ECANCELED) => {
                let now = flectar_mail_core::net::slept();
                // The two clocks aren't read at the same instant.
                if now.saturating_sub(slept) >= Duration::from_secs(1) {
                    slept = now;
                    woke();
                }
            }
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
}

/// A timer on the clock people can set, due at the end of time.
fn never_due() -> io::Result<OwnedFd> {
    // SAFETY: the call takes no pointers, and the descriptor it returns
    // belongs to nobody else.
    let timer = unsafe {
        let timer =
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC);
        if timer < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(timer)
    };
    let never = libc::itimerspec {
        it_interval: libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: libc::timespec {
            tv_sec: libc::time_t::MAX,
            tv_nsec: 0,
        },
    };
    let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
    // SAFETY: `never` is valid for the call, which only reads it.
    let set = unsafe {
        libc::timerfd_settime(
            timer.as_raw_fd(),
            flags,
            &raw const never,
            std::ptr::null_mut(),
        )
    };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(timer)
}

/// Fails with `ECANCELED` once after each time the timer was canceled.
fn read(timer: &OwnedFd) -> io::Result<()> {
    let mut expirations = 0u64;
    // SAFETY: the kernel writes at most the 8 bytes `expirations` has.
    let read = unsafe {
        libc::read(
            timer.as_raw_fd(),
            (&raw mut expirations).cast(),
            size_of::<u64>(),
        )
    };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
