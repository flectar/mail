//! The account list of a portable account backup.
//!
//! Version 2 records each account exactly as Flectar stores it. Version 1 was
//! written before connection security became explicit: it named the incoming
//! server `imapHost`/`imapPort`, used the provider `imap` for generic servers,
//! stored Gmail accounts with the protocol `imap`, and could leave security
//! to the `auto` port rule. Version 1 entries are converted with the same
//! rules the database migration applies to stored accounts.

use crate::models::PortableAccountConfig;
use serde_json::{Map, Value};

mod composer;
pub use composer::{BackupSignature, Composer, Contents, Report, Restore};

pub const FORMAT: &str = "flectar-mail-account-backup";
pub const VERSION: u64 = 2;

/// Parse the `accounts` array of a backup written with format `version`.
pub fn parse_accounts(version: u64, accounts: Value) -> Result<Vec<PortableAccountConfig>, String> {
    if !matches!(version, 1 | VERSION) {
        return Err("this backup version is not supported".into());
    }
    let Value::Array(entries) = accounts else {
        return Err("backup has no accounts list".into());
    };
    entries
        .into_iter()
        .map(|entry| {
            let entry = if version == 1 {
                upgrade_version_1(entry)?
            } else {
                entry
            };
            serde_json::from_value(entry).map_err(|error| format!("invalid account data: {error}"))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Server {
    Incoming,
    Smtp,
}

fn upgrade_version_1(entry: Value) -> Result<Value, String> {
    let Value::Object(mut account) = entry else {
        return Err("invalid account data: an account must be an object".into());
    };
    let provider = match account.get("provider").and_then(Value::as_str) {
        Some("imap") => "generic",
        Some(provider) => provider,
        None => return Err("invalid account data: missing provider".into()),
    }
    .to_owned();
    let protocol = if provider == "gmail" {
        "gmail".to_owned()
    } else {
        match account.get("mailProtocol") {
            None => "imap".to_owned(),
            Some(Value::String(protocol)) => protocol.clone(),
            Some(_) => return Err("invalid account data: mailProtocol must be text".into()),
        }
    };
    account.insert("provider".into(), Value::String(provider));
    account.insert("mailProtocol".into(), Value::String(protocol));
    for (old, new) in [("imapHost", "incomingHost"), ("imapPort", "incomingPort")] {
        let value = account
            .remove(old)
            .ok_or_else(|| format!("invalid account data: missing {old}"))?;
        account.insert(new.into(), value);
    }

    let incoming_port = port(&account, "incomingPort")?;
    let smtp_port = port(&account, "smtpPort")?;
    let mut settings = match account.remove("settings") {
        None => Map::new(),
        Some(Value::Object(settings)) => settings,
        Some(_) => return Err("invalid account data: settings must be an object".into()),
    };
    let connection = match settings.remove("connection") {
        None => Map::new(),
        Some(Value::Object(connection)) => connection,
        Some(_) => return Err("invalid account data: connection must be an object".into()),
    };
    let certificate = match connection.get("trustedCertificatePem") {
        None => Value::String(String::new()),
        Some(Value::String(pem)) => Value::String(pem.clone()),
        Some(_) => {
            return Err("invalid account data: trustedCertificatePem must be text".into());
        }
    };
    let mut upgraded = Map::new();
    upgraded.insert(
        "incomingSecurity".into(),
        explicit_security(
            connection.get("imapSecurity"),
            incoming_port,
            Server::Incoming,
        )?
        .into(),
    );
    upgraded.insert(
        "smtpSecurity".into(),
        explicit_security(connection.get("smtpSecurity"), smtp_port, Server::Smtp)?.into(),
    );
    upgraded.insert("trustedCertificatePem".into(), certificate);
    settings.insert("connection".into(), Value::Object(upgraded));
    account.insert("settings".into(), Value::Object(settings));
    Ok(Value::Object(account))
}

fn port(account: &Map<String, Value>, key: &str) -> Result<u64, String> {
    account
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("invalid account data: {key} must be a port number"))
}

/// The mode a version 1 setting selected. `auto` (or no value) used STARTTLS
/// on the cleartext access/submission ports and TLS everywhere else.
fn explicit_security(
    stored: Option<&Value>,
    port: u64,
    server: Server,
) -> Result<&'static str, String> {
    match stored {
        None => Ok(conventional_security(port, server)),
        Some(Value::String(mode)) => match mode.as_str() {
            "auto" => Ok(conventional_security(port, server)),
            "tls" => Ok("tls"),
            "starttls" => Ok("starttls"),
            other => Err(format!(
                "invalid account data: unsupported connection security {other:?}"
            )),
        },
        Some(_) => Err("invalid account data: connection security must be text".into()),
    }
}

fn conventional_security(port: u64, server: Server) -> &'static str {
    let starttls = match server {
        Server::Incoming => port == 143,
        Server::Smtp => port != 465,
    };
    if starttls { "starttls" } else { "tls" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        AccountSettings, AuthKind, ConnectionSecurity, MailConnectionSettings, MailHistory,
        MailProtocol, Provider, Signature, SignatureDefaults,
    };
    use crate::{Core, config::Paths, signatures};
    use serde_json::json;

    fn version_1(provider: &str, extra: Value) -> Value {
        let mut account = json!({
            "email": "me@example.test",
            "displayName": "Me",
            "provider": provider,
            "authKind": if provider == "imap" { "password" } else { "oauth2" },
            "username": "me",
            "jmapUrl": "",
            "imapHost": "mail.example.test",
            "imapPort": 993,
            "smtpHost": "mail.example.test",
            "smtpPort": 587
        });
        for (key, value) in extra.as_object().unwrap() {
            account[key] = value.clone();
        }
        account
    }

    #[test]
    fn version_1_accounts_convert_like_stored_accounts() {
        let accounts = parse_accounts(
            1,
            json!([
                version_1("imap", json!({})),
                version_1(
                    "imap",
                    json!({
                        "imapPort": 143,
                        "smtpPort": 465,
                        "settings": {
                            "mailHistory": "oneYear",
                            "connection": {
                                "imapSecurity": "auto",
                                "smtpSecurity": "auto",
                                "trustedCertificatePem": "PEM"
                            }
                        }
                    })
                ),
                version_1(
                    "imap",
                    json!({
                        "mailProtocol": "jmap",
                        "jmapUrl": "https://jmap.example.test",
                        "settings": {
                            "connection": {"imapSecurity": "starttls", "smtpSecurity": "tls"}
                        }
                    })
                ),
                version_1("gmail", json!({"smtpPort": 465})),
                version_1("microsoft", json!({})),
            ]),
        )
        .unwrap();

        let summary = accounts
            .iter()
            .map(|account| {
                (
                    account.provider,
                    account.mail_protocol,
                    account.incoming_port,
                    account.settings.connection.incoming_security,
                    account.settings.connection.smtp_security,
                )
            })
            .collect::<Vec<_>>();
        use ConnectionSecurity::{Starttls, Tls};
        assert_eq!(
            summary,
            [
                (Provider::Generic, MailProtocol::Imap, 993, Tls, Starttls),
                (Provider::Generic, MailProtocol::Imap, 143, Starttls, Tls),
                (Provider::Generic, MailProtocol::Jmap, 993, Starttls, Tls),
                (Provider::Gmail, MailProtocol::Gmail, 993, Tls, Tls),
                (Provider::Microsoft, MailProtocol::Imap, 993, Tls, Starttls),
            ]
        );
        assert_eq!(accounts[0].settings.mail_history, MailHistory::SixMonths);
        assert_eq!(accounts[1].settings.mail_history, MailHistory::OneYear);
        assert_eq!(
            accounts[1].settings.connection.trusted_certificate_pem,
            "PEM"
        );
        assert_eq!(accounts[1].incoming_host, "mail.example.test");
    }

    #[test]
    fn version_1_rejects_values_it_could_not_contain() {
        for extra in [
            json!({"settings": {"connection": {"imapSecurity": "none"}}}),
            json!({"settings": {"connection": {"smtpSecurity": 1}}}),
            json!({"settings": []}),
            json!({"imapPort": "993"}),
        ] {
            assert!(parse_accounts(1, json!([version_1("imap", extra.clone())])).is_err());
        }
        let mut missing_host = version_1("imap", json!({}));
        missing_host.as_object_mut().unwrap().remove("imapHost");
        assert!(parse_accounts(1, json!([missing_host])).is_err());
    }

    #[test]
    fn current_backups_round_trip_and_unknown_versions_are_rejected() {
        let account = PortableAccountConfig {
            email: "me@example.test".into(),
            display_name: None,
            name: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "me".into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
            incoming_host: "mail.example.test".into(),
            incoming_port: 143,
            smtp_host: "mail.example.test".into(),
            smtp_port: 587,
            settings: AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Starttls,
                ConnectionSecurity::Starttls,
            )),
        };
        let value = serde_json::to_value([&account]).unwrap();
        assert_eq!(value[0]["incomingHost"], "mail.example.test");
        assert_eq!(parse_accounts(VERSION, value.clone()).unwrap(), [account]);
        assert!(parse_accounts(VERSION + 1, value).is_err());
        assert!(parse_accounts(VERSION, json!({})).is_err());
        let version_1_shape = json!([version_1("imap", json!({}))]);
        assert!(
            parse_accounts(VERSION, version_1_shape).is_err(),
            "current backups never carry version 1 names"
        );
    }

    fn accounts(emails: &[&str]) -> Vec<PortableAccountConfig> {
        let entries = emails
            .iter()
            .map(|email| version_1("imap", json!({"email": email})));
        parse_accounts(1, entries.collect()).unwrap()
    }

    #[tokio::test]
    async fn composer_data_round_trips_without_local_ids_or_usage_counts() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        core.import_account_configs(accounts(&["me@example.test"]))
            .await
            .unwrap();
        let account_id = core.list_accounts().await.unwrap()[0].id;
        for (id, html) in [("long", "<b>Alex</b>"), ("short", "A.")] {
            core.save_signature(Signature {
                id: id.into(),
                account_id,
                name: "Work".into(),
                html: html.into(),
            })
            .await
            .unwrap();
        }
        core.set_signature_defaults(
            account_id,
            SignatureDefaults {
                new_id: Some("long".into()),
                reply_id: Some("short".into()),
            },
        )
        .await
        .unwrap();
        let template = core
            .save_snippet(
                None,
                "Thanks".into(),
                Some("ty".into()),
                Some("Hello".into()),
                "Hi {{recipient.first_name}}".into(),
            )
            .await
            .unwrap();
        core.use_snippet(template.id).await.unwrap();

        core.save_sender_identity(
            account_id,
            "team@example.test".into(),
            Some("Our team".into()),
            Some("inbox@example.test".into()),
        )
        .await
        .unwrap();
        let backup = core.account_backup().await.unwrap();
        let file = serde_json::to_value(backup.composer).unwrap();
        assert_eq!(
            file,
            json!({
                "byAccount": {"me@example.test": {"signatures": [
                    {"name":"Work","html":"<b>Alex</b>","forNewMail":true,"forReplies":false},
                    {"name":"Work","html":"A.","forNewMail":false,"forReplies":true}
                ], "manualSenders": [{"email":"team@example.test", "displayName":"Our team", "replyToEmail":"inbox@example.test"}]}},
                "templates": [{"name":"Thanks","shortcut":"ty","subject":"Hello","bodyText":"Hi {{recipient.first_name}}"}]
            })
        );

        let other_dir = tempfile::tempdir().unwrap();
        let other = Core::start_mail_ui(Paths::for_tests(other_dir.path()))
            .await
            .unwrap();
        other
            .import_account_configs(accounts(&["another@example.test"]))
            .await
            .unwrap();
        for count in [1, 0] {
            let configs = backup
                .configs
                .iter()
                .map(PortableAccountConfig::from)
                .collect();
            let composer = serde_json::from_value(file.clone()).unwrap();
            let mut restore = Restore::new(configs, composer).unwrap();
            restore.approve_signature_defaults(&[0, 1].into());
            assert_eq!(
                other.import_account_backup(restore).await.unwrap(),
                Report {
                    accounts: count,
                    signatures: 2 * count,
                    senders: count,
                    templates: count,
                    ..Report::default()
                }
            );
        }
        let restored = other.account_backup().await.unwrap();
        assert_eq!(serde_json::to_value(restored.composer).unwrap(), file);
        let signatures = restored.settings.signature_list;
        assert_ne!(signatures[0].account_id, account_id);
        assert_ne!(signatures[0].id, "long");
        let templates = other.list_snippets().await.unwrap();
        assert_eq!(templates[0].usage_count, 0);
    }

    #[tokio::test]
    async fn merge_keeps_local_defaults_and_shortcuts_and_cleans_untrusted_html() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        core.import_account_configs(accounts(&["alexsmith@gmail.com"]))
            .await
            .unwrap();
        let account_id = core.list_accounts().await.unwrap()[0].id;
        let local = core
            .save_snippet(None, "Mine".into(), Some("hi".into()), None, "Hello".into())
            .await
            .unwrap();
        core.use_snippet(local.id).await.unwrap();
        let file = json!({
            "byAccount": {"alex.smith@googlemail.com": {"signatures": [{
                "name":"New", "html":"<b>Alex</b><script>run()</script><img src='https://example.test/x'>",
                "forNewMail":true, "forReplies":true
            }]}},
            "templates": [
                {"name":"Mine","shortcut":"other","bodyText":"Hello"},
                {"name":"New","shortcut":"hi","bodyText":"Hello"},
                {"name":"New","shortcut":"hi","bodyText":"Hello"},
                {"name":"New","subject":"Subject only","bodyText":""}
            ]
        });
        for _ in 0..2 {
            let composer = serde_json::from_value(file.clone()).unwrap();
            let mut restore =
                Restore::new(accounts(&["Alex.Smith@googlemail.com"]), composer).unwrap();
            restore.approve_signature_defaults(&[0].into());
            assert_eq!(
                core.import_account_backup(restore).await.unwrap().accounts,
                0
            );
        }
        let settings = core.get_settings().await.unwrap();
        assert!(settings.signature_defaults.is_empty());
        assert_eq!(settings.signature_list.len(), 1);
        assert_eq!(settings.signature_list[0].account_id, account_id);
        assert_eq!(settings.signature_list[0].html, "<b>Alex</b>");
        let templates = core.list_snippets().await.unwrap();
        assert_eq!(templates.len(), 3);
        assert_eq!(templates[0].id, local.id);
        assert_eq!(templates[0].usage_count, 1);
        assert_eq!(templates[0].shortcut.as_deref(), Some("hi"));
        assert!(templates[1..].iter().all(|t| t.shortcut.is_none()));
    }

    #[tokio::test]
    async fn a_file_cannot_approve_its_own_signature_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let composer = serde_json::from_value(json!({
            "byAccount":{"me@example.test":{"signatures":[
                {"name":"New","html":"One","forNewMail":true,"approved":true},
                {"name":"Reply","html":"Two","forReplies":true}
            ]}}
        }))
        .unwrap();
        let mut restore = Restore::new(accounts(&["me@example.test"]), composer).unwrap();
        let (email, reply) = restore.signature_defaults().nth(1).unwrap();
        assert_eq!(email, "me@example.test");
        assert_eq!(reply.name, "Reply");
        restore.approve_signature_defaults(&[1].into());
        core.import_account_backup(restore).await.unwrap();
        let settings = core.get_settings().await.unwrap();
        let saved = &settings.signature_list[1];
        let defaults = &settings.signature_defaults[&saved.account_id.to_string()];
        assert!(defaults.new_id.is_none());
        assert_eq!(defaults.reply_id.as_ref(), Some(&saved.id));
    }

    #[tokio::test]
    async fn manual_senders_need_review_and_cannot_replace_existing_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let file = json!({"byAccount":{"me@example.test":{"manualSenders":[
            {"email":"ME@example.test","replyToEmail":"other@example.test"},
            {"email":"team@example.test","replyToEmail":"other@example.test",
             "verificationStatus":"accepted","isProviderDefault":true,
             "bcc":[{"email":"other@example.test"}]},
            {"email":"Team@example.test"}
        ]}}});
        let mut configs = accounts(&["me@example.test"]);
        configs[0].settings.default_sender_email = Some("team@example.test".into());
        core.import_account_backup(
            Restore::new(
                configs.clone(),
                serde_json::from_value(file.clone()).unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let id = core.list_accounts().await.unwrap()[0].id;
        let all = core.list_sender_identities(id).await.unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].is_primary && all[0].reply_to_email.is_none());
        assert!(!all[1].is_selectable());
        assert!(!all[1].is_provider_default);
        assert!(all[1].bcc.is_empty());
        assert!(core.default_sender_identity(id).await.unwrap().is_primary);
        assert!(
            core.set_default_sender_identity(id, all[1].email.clone())
                .await
                .is_err()
        );
        core.save_sender_identity(id, all[1].email.clone(), Some("Local".into()), None)
            .await
            .unwrap();
        assert!(core.default_sender_identity(id).await.unwrap().is_primary);
        core.set_default_sender_identity(id, all[1].email.clone())
            .await
            .unwrap();
        core.import_account_backup(
            Restore::new(configs, serde_json::from_value(file).unwrap()).unwrap(),
        )
        .await
        .unwrap();
        let kept = core.default_sender_identity(id).await.unwrap();
        assert_eq!(kept.email, "team@example.test");
        assert_eq!(kept.display_name.as_deref(), Some("Local"));
        assert!(kept.reply_to_email.is_none());
    }

    #[tokio::test]
    async fn a_file_cannot_grant_a_provider_managed_address() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let gmail = version_1("gmail", json!({"email":"me@gmail.com"}));
        let jmap = version_1(
            "imap",
            json!({"mailProtocol":"jmap", "jmapUrl":"https://example.test"}),
        );
        let configs = parse_accounts(1, json!([gmail, jmap])).unwrap();
        let data = json!({"manualSenders":[{"email":"new@example.test"}]});
        let composer = serde_json::from_value(json!({"byAccount":{
            "me@gmail.com":data, "me@example.test":data
        }}))
        .unwrap();
        core.import_account_backup(Restore::new(configs, composer).unwrap())
            .await
            .unwrap();
        for account in core.list_accounts().await.unwrap() {
            let identities = core.list_sender_identities(account.id).await.unwrap();
            if account.mail_protocol == MailProtocol::Gmail {
                assert_eq!(identities.len(), 1);
            } else {
                assert_eq!(identities.len(), 2);
                assert!(!identities[1].is_selectable());
            }
            assert!(
                core.save_sender_identity(account.id, "new@example.test".into(), None, None)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn copies_require_a_choice_for_each_new_account() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let mut configs = accounts(&["off@example.test", "on@example.test"]);
        for config in &mut configs {
            config.settings.copies = serde_json::from_value(json!({
                "cc": [{"email":"archive@example.test"}], "approved":true
            }))
            .unwrap();
            config.settings.identity_copies = serde_json::from_value(json!({
                "Alias@example.test": {"bcc":[{"email":"private@example.test"}]}
            }))
            .unwrap();
        }
        let mut restore = Restore::new(configs.clone(), Composer::default()).unwrap();
        restore.approve_copies([1].into());
        core.import_account_backup(restore).await.unwrap();
        // Even a later approval cannot change either existing account.
        let mut again = Restore::new(configs.clone(), Composer::default()).unwrap();
        again.approve_copies([0].into());
        assert_eq!(
            core.import_account_backup(again).await.unwrap(),
            Report::default()
        );
        let saved = core.list_account_configs().await.unwrap();
        let off = &saved
            .iter()
            .find(|c| c.email == "off@example.test")
            .unwrap()
            .settings;
        assert!(off.copies.is_empty() && off.identity_copies.is_empty());
        let on = &saved
            .iter()
            .find(|c| c.email == "on@example.test")
            .unwrap()
            .settings;
        assert_eq!(on.copies.cc[0].email, "archive@example.test");
        assert_eq!(
            on.identity_copies["alias@example.test"].bcc[0].email,
            "private@example.test"
        );
        configs[0].settings.copies.cc[0].email = "*@example.test".into();
        assert!(Restore::new(configs, Composer::default()).is_err());
    }

    #[test]
    fn backup_limits_templates_and_identifies_an_invalid_item() {
        let check = |file| {
            Restore::new(
                accounts(&["me@example.test"]),
                serde_json::from_value(file).unwrap(),
            )
        };
        let template = json!({"name":"é".repeat(256),"bodyText":"Hi"});
        assert!(check(json!({"templates":vec![template.clone(); 1000]})).is_ok());
        assert!(check(json!({"templates":vec![template; 1001]})).is_err());
        let message = |file| check(file).err().unwrap().to_string();
        assert!(
            message(json!({"templates":[{"name":"Offer".repeat(52),"bodyText":"Hi"}]}))
                .contains("Offer")
        );
        let error = message(
            json!({"byAccount":{"me@example.test":{"signatures":[{"name":"Work".repeat(26),"html":"Hi"}]}}}),
        );
        assert!(error.contains("Work") && error.contains("me@example.test"));
    }

    #[tokio::test]
    async fn full_accounts_skip_only_the_items_that_do_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let full = (0..signatures::MAX_SIGNATURES_PER_ACCOUNT)
            .map(|n| json!({"name": n.to_string(), "html": "Hi"}))
            .collect::<Vec<_>>();
        let senders = (1..crate::sender_identities::MAX_IDENTITIES)
            .map(|n| json!({"email":format!("alias{n}@example.test")}))
            .collect::<Vec<_>>();
        let first =
            json!({"byAccount":{"full@example.test":{"signatures":full, "manualSenders":senders}}});
        core.import_account_backup(
            Restore::new(
                accounts(&["full@example.test"]),
                serde_json::from_value(first).unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let composer = serde_json::from_value(json!({
            "byAccount":{"full@example.test":{
                "signatures":[{"name":"0","html":"Hi"},{"name":"Extra","html":"Hi"}],
                "manualSenders":[{"email":"alias1@example.test"},{"email":"extra@example.test"}]
            }},
            "templates":[{"name":"New","bodyText":"Hello"}]
        }))
        .unwrap();
        let restore = Restore::new(
            accounts(&["new@example.test", "full@example.test"]),
            composer,
        )
        .unwrap();
        assert_eq!(
            core.import_account_backup(restore).await.unwrap(),
            Report {
                accounts: 1,
                templates: 1,
                skipped_signatures: 1,
                skipped_senders: 1,
                ..Report::default()
            }
        );
        assert_eq!(core.list_accounts().await.unwrap().len(), 2);
        assert_eq!(core.list_snippets().await.unwrap().len(), 1);
        assert_eq!(
            core.get_settings().await.unwrap().signature_list.len(),
            signatures::MAX_SIGNATURES_PER_ACCOUNT
        );
    }

    #[tokio::test]
    async fn invalid_composer_data_and_failed_merges_leave_the_setup_intact() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        core.import_account_configs(accounts(&["local@example.test"]))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_template BEFORE INSERT ON snippets
                                BEGIN SELECT RAISE(ABORT, 'cannot write template'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for file in [
            json!({"byAccount":{"outside@example.test":{"signatures":[{"name":"Other","html":"Hello"}]}}}),
            json!({"byAccount":{"new@example.test":{"manualSenders":[{"email":"*@example.test"}]}}}),
            json!({"byAccount":{"new@example.test":{"signatures":[
                {"name":"One","html":"One","forReplies":true},
                {"name":"Two","html":"Two","forReplies":true}
            ]}}}),
            json!({"templates":[{"name":"Bad","subject":"Hi\r\nBcc: other@example.test","bodyText":"Hi"}]}),
            json!({"templates":[{"name":"Bad","bodyText":"   "}]}),
            json!({"byAccount":{"local@example.test":{"signatures":[{"name":"Extra","html":"Hi"}]}},
                   "templates":[{"name":"New","bodyText":"Hello"}]}),
        ] {
            let composer = serde_json::from_value(file).unwrap();
            let result = match Restore::new(
                accounts(&["new@example.test", "local@example.test"]),
                composer,
            ) {
                Ok(restore) => core.import_account_backup(restore).await,
                Err(error) => Err(error),
            };
            assert!(result.is_err());
            assert_eq!(core.list_accounts().await.unwrap().len(), 1);
            assert!(core.list_snippets().await.unwrap().is_empty());
            assert!(core.get_settings().await.unwrap().signature_list.is_empty());
        }
    }
}
