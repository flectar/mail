//! Shared fixtures for tests that need host-independent core and document services.

use flectar_mail_core::{
    Core, accounts::credentials::DevelopmentFileCredentialStore, config::Paths,
};
use std::sync::Arc;

pub(crate) async fn start_core(paths: Paths) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(paths.keyring_file()));
    Core::start_mail_ui_with_credentials(paths, credentials)
        .await
        .expect("starting the test core")
}

pub(crate) struct NoDocuments;

impl crate::documents::DocumentProvider for NoDocuments {
    fn import(
        &self,
    ) -> crate::documents::DocumentFuture<Option<crate::documents::ImportedDocument>> {
        Box::pin(async { Ok(None) })
    }

    fn export(
        &self,
        _path: std::path::PathBuf,
        _name: String,
    ) -> crate::documents::DocumentFuture<bool> {
        Box::pin(async { Ok(false) })
    }
}
