use crate::error::Result;
use crate::models::Settings;
use rusqlite::{Connection, OptionalExtension, params};

pub fn get(conn: &Connection) -> Result<Settings> {
    let json: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match json {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None => Ok(Settings::default()),
    }
}

pub fn set(conn: &Connection, settings: &Settings) -> Result<()> {
    conn.execute(
        "INSERT INTO app_settings (key, value) VALUES ('settings', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![serde_json::to_string(settings)?],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::models::MarkRead;

    #[test]
    fn sender_icons_follow_remote_images_until_chosen() {
        let mut settings = Settings::default();
        assert!(!settings.shows_sender_icons());
        settings.load_remote_images = true;
        assert!(settings.shows_sender_icons());
        settings.sender_icons = Some(false);
        assert!(!settings.shows_sender_icons());
        settings.load_remote_images = false;
        settings.sender_icons = Some(true);
        assert!(settings.shows_sender_icons());
    }

    #[test]
    fn defaults_when_unset_and_roundtrip() {
        let c = testutil::conn();
        let d = get(&c).unwrap();
        assert!(d.notifications_enabled);
        assert_eq!(d.sync_interval_minutes, 5);
        assert!(d.auto_advance);
        assert!(d.auto_labels_enabled);
        assert_eq!(d.mark_read, MarkRead::Immediately);
        assert!(!d.load_remote_images);
        assert!(!d.monochrome_sidebar_icons);
        assert_eq!(d.app_icon, crate::models::AppIcon::Orange);
        assert!(d.show_avatars);
        assert!(d.group_mail_by_date);
        assert!(d.show_tabs);
        assert!(d.conversation_view);
        assert!(d.collect_outgoing_contacts);
        assert!(!d.collect_incoming_contacts);
        assert!(!d.contact_suggest_all_accounts);
        assert!(d.suggest_learned_contacts);
        assert!(d.spelling_enabled);
        assert_eq!(d.spelling_languages, None);
        assert!(d.remove_link_tracking);
        assert!(d.single_key_shortcuts);
        assert!(d.keyboard_shortcuts.is_empty());
        assert_eq!(d.workspace_layout, "default");
        assert_eq!(d.compose_font, "default");
        assert_eq!(d.compose_text_size, "normal");
        assert_eq!(d.first_weekday, crate::models::FirstWeekday::Automatic);
        assert_eq!(d.theme_preset, "default");
        assert_eq!(
            d.message_appearance,
            crate::models::MessageAppearance::System
        );
        assert_eq!(d.custom_theme.light_primary, "#0969DA");
        assert!(d.mail_profiles.is_empty());
        assert!(d.active_mail_profile.is_none());
        assert!(!d.show_account_badges);
        assert!(d.download_directory.is_empty());
        assert_eq!(d.swipe_left_action, crate::models::SwipeAction::Archive);
        assert_eq!(d.swipe_right_action, crate::models::SwipeAction::ToggleRead);

        let mut s = d.clone();
        s.theme = "carbon".into();
        s.message_appearance = crate::models::MessageAppearance::Light;
        s.first_weekday = crate::models::FirstWeekday::Sunday;
        s.notifications_enabled = false;
        s.monochrome_sidebar_icons = true;
        s.app_icon = crate::models::AppIcon::Graphite;
        s.show_avatars = false;
        s.group_mail_by_date = false;
        s.show_tabs = false;
        s.conversation_view = false;
        s.workspace_layout = "minimal".into();
        s.contact_suggest_all_accounts = true;
        s.theme_preset = "teal".into();
        s.download_directory = "/srv/downloads".into();
        s.swipe_left_action = crate::models::SwipeAction::Trash;
        s.swipe_right_action = crate::models::SwipeAction::ToggleStar;
        s.custom_theme.light_primary = "#006B7A".into();
        s.signature_list.push(crate::models::Signature {
            id: "a".into(),
            account_id: 1,
            name: "Work".into(),
            html: "<b>Dean</b>".into(),
        });
        s.signature_defaults.insert(
            "1".into(),
            crate::models::SignatureDefaults {
                new_id: Some("a".into()),
                reply_id: None,
            },
        );
        s.ai_automation_rules.push(crate::models::AiAutomationRule {
            id: "invoice".into(),
            name: "Invoices".into(),
            source_prompt: "For vendor invoices, move to Important".into(),
            instruction: "It is a vendor invoice".into(),
            enabled: true,
            actions: vec![crate::models::AiAutomationAction {
                kind: "route_to".into(),
                value: "important".into(),
            }],
        });
        s.mail_profiles.push(crate::models::MailProfile {
            id: "work".into(),
            name: "Work".into(),
            color: "#3B82F6".into(),
            account_ids: vec![1, 2],
        });
        s.active_mail_profile = Some("work".into());
        s.spelling_enabled = false;
        s.spelling_languages = Some(vec!["en_GB".into(), "de_DE".into()]);
        s.remove_link_tracking = false;
        s.single_key_shortcuts = false;
        s.keyboard_shortcuts.insert(
            "linux".into(),
            std::collections::BTreeMap::from([
                (
                    "archive".into(),
                    vec![vec!["Control".into(), "Shift".into(), "e".into()]],
                ),
                ("spam".into(), Vec::new()),
            ]),
        );
        set(&c, &s).unwrap();

        let back = get(&c).unwrap();
        assert_eq!(back.theme, "carbon");
        assert_eq!(
            back.message_appearance,
            crate::models::MessageAppearance::Light
        );
        assert_eq!(back.first_weekday, crate::models::FirstWeekday::Sunday);
        assert!(!back.notifications_enabled);
        assert!(back.monochrome_sidebar_icons);
        assert_eq!(back.app_icon, crate::models::AppIcon::Graphite);
        assert!(!back.show_avatars);
        assert!(!back.group_mail_by_date);
        assert!(!back.show_tabs);
        assert!(!back.conversation_view);
        assert!(back.contact_suggest_all_accounts);
        assert_eq!(back.workspace_layout, "minimal");
        assert_eq!(back.theme_preset, "teal");
        assert_eq!(back.download_directory, "/srv/downloads");
        assert_eq!(back.custom_theme.light_primary, "#006B7A");
        assert_eq!(back.signature_list.len(), 1);
        assert_eq!(back.signature_list[0].html, "<b>Dean</b>");
        assert_eq!(back.ai_automation_rules, s.ai_automation_rules);
        assert_eq!(back.mail_profiles, s.mail_profiles);
        assert_eq!(back.active_mail_profile.as_deref(), Some("work"));
        assert!(!back.spelling_enabled);
        assert_eq!(back.spelling_languages, s.spelling_languages);
        assert!(!back.remove_link_tracking);
        assert!(!back.single_key_shortcuts);
        assert_eq!(back.keyboard_shortcuts, s.keyboard_shortcuts);
        assert_eq!(
            back.signature_defaults
                .get("1")
                .and_then(|d| d.new_id.as_deref()),
            Some("a")
        );
    }

    /// Blobs written before new fields existed must deserialize with defaults.
    #[test]
    fn old_blob_gets_field_defaults() {
        let c = testutil::conn();
        c.execute(
            "INSERT INTO app_settings (key, value) VALUES ('settings',
             '{\"theme\":\"snow\",\"undoSendSeconds\":20,\"loadRemoteImages\":true}')",
            [],
        )
        .unwrap();
        let s = get(&c).unwrap();
        assert_eq!(s.theme, "snow");
        assert_eq!(s.undo_send_seconds, 20);
        assert_eq!(s.compose_font, "default");
        assert_eq!(s.compose_text_size, "normal");
        assert!(s.load_remote_images);
        assert_eq!(s.mark_read, MarkRead::Immediately);
        assert!(!s.monochrome_sidebar_icons);
        assert_eq!(s.app_icon, crate::models::AppIcon::Orange);
        assert!(s.show_avatars);
        assert!(s.group_mail_by_date);
        assert!(s.show_tabs);
        assert!(s.conversation_view);
        assert!(s.collect_outgoing_contacts);
        assert!(!s.collect_incoming_contacts);
        assert!(!s.contact_suggest_all_accounts);
        assert!(s.suggest_learned_contacts);
        assert!(s.spelling_enabled);
        assert_eq!(s.spelling_languages, None);
        assert!(s.remove_link_tracking);
        assert!(s.single_key_shortcuts);
        assert!(s.keyboard_shortcuts.is_empty());
        assert_eq!(s.workspace_layout, "default");
        assert_eq!(s.first_weekday, crate::models::FirstWeekday::Automatic);
        assert_eq!(s.theme_preset, "default");
        assert_eq!(s.custom_theme, crate::models::CustomTheme::default());
        assert!(s.notifications_enabled);
        assert_eq!(s.sync_interval_minutes, 5);
        assert!(s.auto_advance);
        assert!(s.auto_labels_enabled);
        assert!(s.ai_automation_rules.is_empty());
        assert!(s.mail_profiles.is_empty());
        assert!(s.active_mail_profile.is_none());
        assert!(!s.show_account_badges);
        assert!(s.download_directory.is_empty());
        assert!(!s.ai.ready());
    }

    #[test]
    fn malformed_settings_are_reported_instead_of_silently_reset() {
        let c = testutil::conn();
        c.execute(
            "INSERT INTO app_settings (key, value) VALUES ('settings', '{not-json')",
            [],
        )
        .unwrap();

        assert!(get(&c).is_err());
    }
}
