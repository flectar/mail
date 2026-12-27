// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Asks the desktop's settings portal for its settings, ahead of the event loop.

use std::pin::pin;

use futures::channel::oneshot;
use futures::future::{Either, join_all, select};
use zbus::connection::Builder;
use zbus::proxy::SignalStream;
use zbus::zvariant::OwnedValue;

/// A setting's namespace and key.
pub type Key = (&'static str, &'static str);

pub struct Answers {
    /// The value of each key, in their order. The portal doesn't have all of them.
    pub values: Vec<Option<OwnedValue>>,
    /// Every `SettingChanged` since before the values were read.
    pub changes: SignalStream<'static>,
}

/// Asks on a thread of its own. Without one there is nothing to wait for.
pub fn ask_ahead(
    bus: impl FnOnce() -> zbus::Result<Builder<'static>> + Send + 'static,
    keys: Vec<Key>,
) -> Option<oneshot::Receiver<zbus::Result<Answers>>> {
    let (mut tell, answers) = oneshot::channel();
    std::thread::Builder::new()
        .name("desktop-settings".into())
        .spawn(move || {
            let answers = zbus::block_on(async {
                let asking = pin!(async { ask(bus()?, &keys).await });
                // A portal may never answer, and the application may end before it does.
                match select(asking, tell.cancellation()).await {
                    Either::Left((answers, _)) => Some(answers),
                    Either::Right(_) => None,
                }
            });
            if let Some(answers) = answers {
                let _ = tell.send(answers);
            }
        })
        .ok()?;
    Some(answers)
}

/// Reads all `keys` concurrently, so the whole batch costs roughly one round-trip instead of one
/// per setting.
pub async fn ask(bus: Builder<'static>, keys: &[Key]) -> zbus::Result<Answers> {
    let connection = bus.build().await?;
    let portal: zbus::Proxy<'static> = zbus::proxy::Builder::new(&connection)
        .interface("org.freedesktop.portal.Settings")?
        .path("/org/freedesktop/portal/desktop")?
        .destination("org.freedesktop.portal.Desktop")?
        .build()
        .await?;
    // Subscribe before the initial read so no change is missed in the gap between them.
    let changes = portal.receive_signal("SettingChanged").await?;
    let answers = join_all(keys.iter().map(|key| read(&portal, key))).await;
    let values = answers.into_iter().map(Result::ok).collect();
    Ok(Answers { values, changes })
}

/// Reads one setting.
/// Portals older than 1.15 (Ubuntu 22.04 and earlier) only implement the deprecated `Read`,
/// whose extra variant wrapping `downcast_ref()` unwraps transparently.
async fn read(portal: &zbus::Proxy<'_>, key: &Key) -> zbus::Result<OwnedValue> {
    #[cfg_attr(slint_nightly_test, allow(non_exhaustive_omitted_patterns))]
    match portal.call("ReadOne", key).await {
        Err(zbus::Error::MethodError(name, ..))
            if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
        {
            portal.call("Read", key).await
        }
        result => result,
    }
}
