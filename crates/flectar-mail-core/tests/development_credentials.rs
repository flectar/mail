//! Debug builds of the desktop store keep secrets in the plaintext file
//! FLECTAR_MAIL_CREDENTIALS_INSECURE_FILE names instead of the system
//! keychain, for development containers without one. The variable is
//! process-wide, so this binary has one test.
#![cfg(all(desktop, debug_assertions))]

use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot, SystemCredentialStore,
};
use flectar_mail_core::config::Paths;

#[test]
fn the_variable_keeps_desktop_secrets_in_its_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secrets.json");
    // SAFETY: this binary has no other test reading the environment.
    unsafe { std::env::set_var("FLECTAR_MAIL_CREDENTIALS_INSECURE_FILE", &path) };
    let system = SystemCredentialStore::for_profile(&Paths::for_tests(directory.path()));
    let file = DevelopmentFileCredentialStore::new(&path);

    system.store(7, Slot::Password, "password").unwrap();
    system
        .store(7, Slot::RefreshToken, "refresh-token")
        .unwrap();
    system.store(8, Slot::Password, "other-account").unwrap();
    assert_eq!(file.load(7, Slot::Password).unwrap(), "password");
    assert_eq!(system.load(7, Slot::RefreshToken).unwrap(), "refresh-token");

    system.delete(7, Slot::Password).unwrap();
    assert!(file.load(7, Slot::Password).is_err());
    system.delete_all(7).unwrap();
    assert!(file.load(7, Slot::RefreshToken).is_err());
    assert_eq!(file.load(8, Slot::Password).unwrap(), "other-account");
}
