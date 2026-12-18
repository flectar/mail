//! Host-independent core startup for integration tests.

use flectar_mail_core::{
    Core, accounts::credentials::DevelopmentFileCredentialStore, config::Paths, error::Result,
};
use std::sync::Arc;

pub(crate) async fn start(paths: Paths) -> Result<Core> {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(paths.keyring_file()));
    Core::start_mail_ui_with_credentials(paths, credentials).await
}
