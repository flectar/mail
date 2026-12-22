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
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;

/// What the user can run to let the Flatpak reach the keyring.
const GRANT_KEYRING: &str =
    "flatpak override --user --talk-name=org.freedesktop.secrets com.flectar.mail";
/// Long enough for the user to unlock the keyring when the portal asks.
const PORTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub(crate) fn credential_store(paths: &Paths) -> CredentialStoreHandle {
    Arc::new(PortalCredentialStore::new(
        paths.data_dir.join("credentials.sealed"),
        Arc::new(SystemCredentialStore::for_profile(paths)),
        GRANT_KEYRING,
        retrieve_secret,
        SystemCredentialStore::default_keyring_locked,
    ))
}

/// Asks the Secret portal for the app's secret.
fn retrieve_secret() -> Result<PortalSecret> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
    let retrieved =
        runtime.block_on(async { tokio::time::timeout(PORTAL_TIMEOUT, retrieve()).await });
    match retrieved {
        Ok(Ok(secret)) => Ok(PortalSecret::Secret(secret)),
        Ok(Err(error)) if no_portal(&error) => Ok(PortalSecret::NoPortal(error.to_string())),
        Ok(Err(ashpd::Error::Response(ResponseError::Other))) => {
            Ok(PortalSecret::Refused("it refused the request".into()))
        }
        Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => {
            Err(CoreError::CredentialStoreUnavailable(
                "the request for Flectar Mail's secret was cancelled; try again and allow it"
                    .into(),
            ))
        }
        Ok(Err(error)) => Err(CoreError::CredentialStoreUnavailable(format!(
            "the Secret portal didn't return Flectar Mail's secret: {error}"
        ))),
        Err(_) => Err(CoreError::CredentialStoreUnavailable(
            "the Secret portal didn't answer; unlock your keyring and try again".into(),
        )),
    }
}

/// The secret, once the portal says the request succeeded. Before 0.14.1,
/// ashpd's own `secret::retrieve` reads without checking that, so a refused
/// request, which writes nothing, looks like an empty secret.
async fn retrieve() -> ashpd::Result<Vec<u8>> {
    let portal = Secret::new().await?;
    let (mut reader, writer) = UnixStream::pair()?;
    portal.retrieve(&writer).await?.response()?;
    // KWallet writes the secret out just after it answers, so this reads until
    // the backend closes its copy of the writer too.
    drop(writer);
    let mut secret = Vec::with_capacity(64);
    reader.read_to_end(&mut secret).await?;
    Ok(secret)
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
