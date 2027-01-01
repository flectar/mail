//! A metered connection on HarmonyOS (#253), as Network Kit tells the host
//! for the default network: mobile data or a network the user marked as
//! metered. The system tells of changes through callbacks, but reading the
//! answer again every quarter minute is soon enough to pause or resume
//! downloads, and registers nothing with the system.

use flectar_mail_core::tasks::SpawnTask as _;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(15);

/// Whether the host told how to ask; without it, no connection is metered.
pub(super) fn watch(
    changed: impl Fn(bool) + Send + Sync + 'static,
    runtime: &tokio::runtime::Handle,
) -> bool {
    if crate::platform::connection_metered().is_none() {
        return false;
    }
    runtime.spawn_task(async move {
        let mut tick = tokio::time::interval(EVERY);
        loop {
            tick.tick().await;
            if let Some(metered) = crate::platform::connection_metered() {
                changed(metered);
            }
        }
    });
    true
}
