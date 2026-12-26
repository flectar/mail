//! The network on Android, as its ConnectivityManager calls the host back
//! about the default network while the app is in front. Coming back to the
//! front stands in for waking from sleep.

use super::Report;

/// Whether the host can tell. The first answer about the cost is read at
/// once, before any account downloads.
pub(super) fn watch(reported: impl Fn(Report) + Send + Sync + 'static) -> bool {
    let Some(cost) = cost() else {
        return false;
    };
    reported(cost);
    crate::platform::follow_network(reported);
    true
}

/// Whether the connection is metered now, once the host told how to ask.
pub(super) fn cost() -> Option<Report> {
    crate::platform::connection_metered().map(|metered| Report {
        metered: Some(metered),
        ..Report::default()
    })
}
