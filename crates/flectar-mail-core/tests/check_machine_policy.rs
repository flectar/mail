use flectar_mail_core::managed_settings::{self, Policy};

#[test]
fn check_registry() {
    let expected = match std::env::var("EXPECTED_UPDATE_POLICY").unwrap().as_str() {
        "free" => Policy::UserChoice,
        "on" => Policy::Forced(true),
        "off" => Policy::Forced(false),
        "error" => Policy::Unavailable,
        _ => panic!("missing expected result"),
    };
    assert_eq!(managed_settings::check_for_updates(), expected);
}
