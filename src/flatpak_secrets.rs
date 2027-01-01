//! Where the Flatpak keeps credentials.
//!
//! Inside the sandbox, Flectar Mail seals the profile's credentials in a file
//! with the secret the desktop's keyring keeps for it, which it gets through
//! the Secret portal. The app then needs no access to the user's whole
//! keyring, which Flathub requires. When the portal gives no secret, the
//! keyring is used over D-Bus, which works once the user grants the Flatpak
//! that access ([`PortalCredentialStore`]).

use ashpd::desktop::ResponseError;
use ashpd::desktop::secret::Secret;
use flectar_mail_core::accounts::credentials::{
    CredentialStoreHandle, PortalCredentialStore, PortalSecret, SystemCredentialStore,
};
use flectar_mail_core::config::Paths;
use flectar_mail_core::error::{CoreError, Result};
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use std::pin::pin;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;

/// What the user can run to let the Flatpak reach the keyring.
const GRANT_KEYRING: &str =
    "flatpak override --user --talk-name=org.freedesktop.secrets com.flectar.mail";
const PORTAL: &str = "org.freedesktop.portal.Desktop";

pub(crate) fn credential_store(paths: &Paths) -> CredentialStoreHandle {
    Arc::new(PortalCredentialStore::new(
        paths.data_dir.join("credentials.sealed"),
        Arc::new(SystemCredentialStore::for_profile(paths)),
        GRANT_KEYRING,
        retrieve_secret,
        SystemCredentialStore::default_keyring_locked,
    ))
}

/// Asks the Secret portal for the app's secret. The answer comes once the user
/// answers a prompt it shows.
fn retrieve_secret() -> Result<PortalSecret> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
    match runtime.block_on(retrieve()) {
        Ok(secret) => Ok(PortalSecret::Secret(secret)),
        Err(error) if no_portal(&error) => Ok(PortalSecret::NoPortal(error.to_string())),
        Err(ashpd::Error::Response(ResponseError::Other)) => {
            Ok(PortalSecret::Refused("it refused the request".into()))
        }
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(PortalSecret::Cancelled),
        Err(error) => Err(CoreError::CredentialStoreUnavailable(format!(
            "the Secret portal didn't return Flectar Mail's secret: {error}"
        ))),
    }
}

/// The secret, once the portal says the request succeeded. Before 0.14.1,
/// ashpd's own `secret::retrieve` reads without checking that, so a refused
/// request, which writes nothing, looks like an empty secret.
async fn retrieve() -> ashpd::Result<Vec<u8>> {
    let portal = Secret::new().await?;
    let (mut reader, writer) = UnixStream::pair()?;
    match select(pin!(portal.retrieve(&writer)), pin!(portal_restarted())).await {
        Either::Left((answer, _)) => answer?.response()?,
        Either::Right(_) => return Err(ashpd::Error::NoResponse),
    }
    // KWallet writes the secret out just after it answers, so this reads until
    // the backend closes its copy of the writer too.
    drop(writer);
    let mut secret = Vec::with_capacity(64);
    reader.read_to_end(&mut secret).await?;
    Ok(secret)
}

/// Returns once the portal has restarted or quit, which loses the requests
/// made before.
pub(crate) async fn portal_restarted() {
    let watch = async {
        let connection = zbus::Connection::session().await?;
        let bus = zbus::fdo::DBusProxy::new(&connection).await?;
        let mut owners = bus
            .receive_name_owner_changed_with_args(&[(0, PORTAL)])
            .await?;
        while let Some(change) = owners.next().await {
            if change.args()?.old_owner().is_some() {
                return Ok(());
            }
        }
        std::future::pending::<zbus::Result<()>>().await
    };
    if watch.await.is_err() {
        std::future::pending().await
    }
}

fn no_portal(error: &ashpd::Error) -> bool {
    match error {
        ashpd::Error::PortalNotFound(_) => true,
        ashpd::Error::Zbus(zbus::Error::MethodError(name, _, _)) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownMethod"
                | "org.freedesktop.DBus.Error.UnknownObject"
        ),
        _ => false,
    }
}
