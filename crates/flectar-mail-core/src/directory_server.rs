//! The LDAP server that is an account's company directory, for accounts that
//! have none at Microsoft 365 (graph/directory.rs). The account's
//! `company_directory` setting says whether it is searched. The server and
//! its password are in the credential store alone, so neither a backup nor
//! device sync carries them.

use crate::{
    Core,
    accounts::credentials::{self, Slot},
    db::repo,
    error::{CoreError, Result},
    graph::directory::unavailable,
    ldap::{self, Found},
    models::AccountConfig,
};
use serde::{Deserialize, Serialize};

/// It has no `Debug`, so that the password can't get into a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryServer {
    pub host: String,
    pub port: u16,
    /// Encrypted after a STARTTLS and not from the start. There is no
    /// connection without encryption.
    pub starttls: bool,
    /// The branch of the directory to search, such as `dc=example,dc=com`.
    pub base: String,
    /// Empty for a server that lets anybody search.
    pub user: String,
    pub password: String,
}

impl Core {
    /// The account's server, without its password.
    pub async fn directory_server(&self, account: i64) -> Result<Option<DirectoryServer>> {
        let server = self.saved_directory_server(account).await?;
        Ok(server.map(|server| DirectoryServer {
            password: String::new(),
            ..server
        }))
    }

    /// Searches `server` once. If it answers, it becomes the account's
    /// company directory on this device.
    pub async fn set_directory_server(
        &self,
        account: i64,
        mut server: DirectoryServer,
    ) -> Result<()> {
        for typed in [&mut server.host, &mut server.base, &mut server.user] {
            *typed = typed.trim().to_owned();
        }
        if server.host.is_empty() || server.port == 0 {
            return Err(CoreError::Other(
                "the LDAP server's address or port is missing".into(),
            ));
        }
        if server.user.is_empty() {
            server.password.clear();
        } else if server.password.is_empty() {
            // Servers take a name without a password for nobody's (RFC 4513,
            // section 5.1.2), so the sign-in would seem to work.
            return Err(CoreError::Auth(
                "the password for the LDAP server is missing".into(),
            ));
        }
        let config = self.db.read(move |c| eligible(c, account)).await?;
        // Only that it answers matters, not whom it finds.
        ldap::search(&config, &server, "aa").await?;
        credentials::store_async(
            self.credentials.clone(),
            account,
            Slot::DirectoryServer,
            serde_json::to_string(&server)?,
        )
        .await?;
        self.switch_directory_server(account, true).await
    }

    /// Turns the search off and forgets the server and its password.
    pub async fn remove_directory_server(&self, account: i64) -> Result<()> {
        self.switch_directory_server(account, false).await?;
        credentials::delete_async(self.credentials.clone(), account, Slot::DirectoryServer).await
    }

    pub(crate) async fn search_directory_server(
        &self,
        config: &AccountConfig,
        query: &str,
    ) -> Result<Found> {
        let server = self
            .saved_directory_server(config.id)
            .await?
            .ok_or_else(|| CoreError::NotFound("the account's LDAP server".into()))?;
        ldap::search(config, &server, query).await
    }

    async fn saved_directory_server(&self, account: i64) -> Result<Option<DirectoryServer>> {
        let store = self.credentials.clone();
        match credentials::load_async(store, account, Slot::DirectoryServer).await {
            Ok(saved) => Ok(Some(serde_json::from_str(&saved)?)),
            Err(error) if credentials::is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn switch_directory_server(&self, account: i64, enabled: bool) -> Result<()> {
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = eligible(&tx, account)?;
                config.settings.company_directory = enabled;
                repo::accounts::set_settings(&tx, account, &config.settings)?;
                tx.commit()?;
                Ok(())
            })
            .await
    }
}

fn eligible(conn: &rusqlite::Connection, account: i64) -> Result<AccountConfig> {
    repo::accounts::get_config(conn, account)?
        .filter(AccountConfig::can_use_directory_server)
        .ok_or_else(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        accounts::credentials::DevelopmentFileCredentialStore,
        config::Paths,
        db::testutil,
        ldap::test_server::{Directory, PASSWORD, done, entry, reference},
        models::{AccountSettings, MailProtocol, Provider},
        sieve::test_server::CERT,
    };
    use std::sync::Arc;

    async fn core() -> (tempfile::TempDir, Core) {
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        ));
        let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir.path()), credentials)
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                let mut config = repo::accounts::get_config(conn, 1)?.unwrap();
                config.settings.connection.trusted_certificate_pem = CERT.into();
                repo::accounts::set_settings(conn, 1, &config.settings)
            })
            .await
            .unwrap();
        (dir, core)
    }

    fn server(port: u16, password: &str) -> DirectoryServer {
        DirectoryServer {
            host: " 127.0.0.1 ".into(),
            port,
            starttls: true,
            base: "dc=example".into(),
            user: "cn=reader,dc=example".into(),
            password: password.into(),
        }
    }

    async fn settings(core: &Core) -> AccountSettings {
        let config = core
            .db
            .read(|conn| repo::accounts::get_config(conn, 1))
            .await;
        config.unwrap().unwrap().settings
    }

    #[test]
    fn accounts_of_google_microsoft_and_no_server_have_no_ldap_server() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let mut config = eligible(&conn, 1).unwrap();
        for provider in [Provider::Gmail, Provider::Microsoft] {
            config.provider = provider;
            assert!(!config.can_use_directory_server());
        }
        config.provider = Provider::Generic;
        config.mail_protocol = MailProtocol::Local;
        assert!(!config.can_use_directory_server());
        config.mail_protocol = MailProtocol::Jmap;
        assert!(config.can_use_directory_server());
        config.settings.connection.oauth_login_email = Some("owner@example.org".into());
        assert!(!config.can_use_directory_server());
    }

    #[tokio::test]
    async fn an_ldap_server_is_the_company_directory_until_it_is_removed() {
        let (_dir, core) = core().await;
        let ann = [
            ("CN", "Ann Example"),
            ("givenName", "Ann"),
            ("sn", "Example"),
            ("mail", "ann@example.org"),
            ("title", "Head"),
            ("ou", "Library"),
        ];
        let nobody = [("cn", "Printer"), ("mail", "not an address")];
        let answers = vec![entry(&ann), reference(), entry(&nobody), done(4)];
        let directory = Directory::start(true, answers).await;
        assert!(core.search_company_directory(1, "ann").await.is_err());

        // A name without a password never reaches the server.
        for password in ["", "wrong"] {
            let refused = core.set_directory_server(1, server(directory.port, password));
            assert!(matches!(refused.await, Err(CoreError::Auth(_))));
            assert_eq!(directory.asked().is_empty(), password.is_empty());
            assert!(core.directory_server(1).await.unwrap().is_none());
            assert!(!settings(&core).await.company_directory);
        }

        core.set_directory_server(1, server(directory.port, PASSWORD))
            .await
            .unwrap();
        let saved = core.directory_server(1).await.unwrap().unwrap();
        assert_eq!((&*saved.host, &*saved.password), ("127.0.0.1", ""));
        let settings_json = serde_json::to_string(&settings(&core).await).unwrap();
        for secret in [PASSWORD, "cn=reader", "dc=example"] {
            assert!(!settings_json.contains(secret), "{secret}");
        }

        let matches = core.search_company_directory(1, " ann ").await.unwrap();
        assert!(matches.more);
        let [person] = &matches.people[..] else {
            panic!("{} people", matches.people.len());
        };
        assert_eq!(person.name, "Ann Example");
        assert_eq!((&*person.given, &*person.surname), ("Ann", "Example"));
        assert_eq!(person.email, "ann@example.org");
        assert_eq!(
            (&*person.job_title, &*person.department),
            ("Head", "Library")
        );
        let photos = core.company_directory_photos(&matches).await.unwrap();
        assert!(photos.is_empty());
        let saved_contacts = core.list_contacts("ann".into(), Some(1), 10).await;
        assert!(saved_contacts.unwrap().is_empty());

        core.remove_directory_server(1).await.unwrap();
        assert!(core.directory_server(1).await.unwrap().is_none());
        assert!(core.search_company_directory(1, "ann").await.is_err());
    }

    #[tokio::test]
    async fn a_server_that_lets_anybody_search_gets_no_sign_in() {
        let (_dir, core) = core().await;
        let directory = Directory::start(false, vec![done(0)]).await;
        let open = DirectoryServer {
            starttls: false,
            user: " ".into(),
            ..server(directory.port, PASSWORD)
        };
        core.set_directory_server(1, open).await.unwrap();
        assert_eq!((directory.asked().len(), directory.searches()), (1, 1));
    }
}
