// Settings backups write every preference in one `serde_json::json!` object,
// and past about 40 keys its expansion needs more than the default 128 levels.
#![recursion_limit = "256"]

// Keep the application implementation in one compilation unit while exposing
// it to the thin desktop and mobile platform launchers.
pub use flectar_mail_core;
include!("main.rs");
