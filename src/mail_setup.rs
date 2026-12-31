//! Certificate import for manual mail accounts. Certificates are public trust
//! material; private keys must never enter account settings or backups.
use super::*;

pub(super) fn register(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    documents: &std::sync::Arc<dyn documents::DocumentProvider>,
) {
    let weak = app.as_weak();
    let runtime = runtime.clone();
    let provider = std::sync::Arc::clone(documents);
    app.on_import_mail_certificate(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if app.get_account_setup_in_progress() {
            return;
        }
        let import = provider.import_with(documents::DocumentDialog {
            title: "Import server certificate".into(),
            filter: Some(("PEM certificate".into(), &["pem", "crt", "cer"])),
            directory: None,
        });
        let request: documents::DocumentFuture<Option<String>> = Box::pin(async move {
            // Read before the document is dropped: a host's staged copy lives
            // only as long as the ImportedDocument.
            let Some(document) = import.await? else {
                return Ok(None);
            };
            read_certificate(document.path()).await.map(Some)
        });
        let weak = app.as_weak();
        forget_import(&app);
        documents::run_request(&runtime, request, move |result| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.get_account_setup_in_progress() {
                return;
            }
            show_import(&app, result);
        });
    });
}

/// Takes the note of an import away as another certificate is chosen, so that
/// screen readers read out how that one ends too, though it may end the same
/// way. Why the last try to connect failed stays.
fn forget_import(app: &AppWindow) {
    if app.global::<AccountFormStatus>().get_good() {
        app.set_sync_status(UiMessage::EMPTY);
    }
}

/// Tells in the open account form how the import ended. One that was called
/// off changes nothing.
fn show_import(app: &AppWindow, result: Result<Option<String>, String>) {
    match result {
        Ok(Some(pem)) => {
            app.set_trusted_certificate_pem(pem.into());
            app.set_sync_success(UiMessage::plain(
                "Certificate imported. Connect to verify the server.",
            ));
        }
        Ok(None) => return,
        Err(error) => {
            app.set_sync_status(UiMessage::failed("Certificate import failed: {}", error))
        }
    }
    let status = app.global::<AccountFormStatus>();
    status.set_imports(status.get_imports().wrapping_add(1));
}

async fn read_certificate(path: &std::path::Path) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    let pem =
        String::from_utf8(bytes).map_err(|_| "Choose a PEM-encoded certificate".to_string())?;
    if pem.trim().is_empty() {
        return Err("The certificate file is empty".into());
    }
    flectar_mail_core::net::tls::trusted_certificates(&pem).map_err(|e| e.to_string())?;
    Ok(pem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::AccessibleRole;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use std::ops::ControlFlow;

    /// The elements of `role` that read `label`, also those behind the form.
    fn parts(app: &AppWindow, role: AccessibleRole, label: &str) -> Vec<ItemRc> {
        slint::platform::update_timers_and_animations();
        let window = i_slint_core::window::WindowInner::from_pub(app.window());
        let mut parts = Vec::new();
        let _ = ItemRc::new_root(window.component()).visit_descendants(|item| {
            let named = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.accessible_role() == role && named.as_deref() == Some(label) {
                parts.push(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        parts
    }

    /// An imported certificate is told of as a success, also to screen
    /// readers, and one that is refused as an error. Both show before the
    /// first try to connect (#1630).
    #[test]
    fn an_imported_certificate_is_no_error() {
        const IMPORTED: &str = "Certificate imported. Connect to verify the server.";
        const REFUSED: &str = "Certificate import failed: The certificate file is empty";
        // The form's note is read out by itself.
        let success = |app: &AppWindow| {
            let live = parts(app, AccessibleRole::Text, IMPORTED)
                .iter()
                .filter_map(|text| {
                    text.accessible_string_property(AccessibleStringProperty::LiveRegion)
                })
                .collect::<Vec<_>>();
            live == ["polite"]
        };
        // The box for errors has a field, to copy its text from. A closed form
        // is hidden and keeps its own.
        let fields = |app: &AppWindow, text| {
            parts(app, AccessibleRole::TextInput, text)
                .iter()
                .filter(|field| field.is_visible())
                .count()
        };

        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = crate::mail_window_tests::Headless(window);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        for (settings, open) in [
            (true, "Add mail account"),
            (false, "Connect another provider"),
        ] {
            let app = AppWindow::new().unwrap();
            app.window().set_size(slint::PhysicalSize::new(1320, 1600));
            app.set_startup_ready(true);
            if settings {
                // With mail there is no welcome screen.
                app.global::<LocalMailUi>().set_account_id(1);
                app.set_settings_tab("Accounts".into());
                app.invoke_open_settings();
            }
            app.show().unwrap();
            parts(&app, AccessibleRole::Button, open)[0]
                .accessible_action(&AccessibilityAction::Default);

            show_import(&app, Ok(None));
            assert!(!success(&app), "{open}");
            show_import(&app, Ok(Some("certificate".into())));
            assert_eq!(app.get_trusted_certificate_pem(), "certificate");
            assert!(success(&app), "{open}");
            // Another one is read out as well.
            forget_import(&app);
            assert!(!success(&app), "{open}");
            show_import(&app, Ok(Some("another".into())));
            assert!(success(&app), "{open}");
            assert_eq!(fields(&app, IMPORTED), 0, "{open}");

            show_import(&app, Err("The certificate file is empty".into()));
            // Once, in the form, and not on the page behind it as well.
            assert_eq!(fields(&app, REFUSED), 1, "{open}");
            // An error stays until there is a new result.
            forget_import(&app);
            assert_eq!(fields(&app, REFUSED), 1, "{open}");
            assert!(!success(&app), "{open}");
            if settings {
                // The page has it once the form is closed.
                app.set_account_form_open(false);
                assert_eq!(fields(&app, REFUSED), 1, "{open}");
            }
        }
    }

    /// What Google said goes to the form apart from the text, and goes with
    /// the next status. Any other failure keeps it in the text (#2104).
    #[test]
    fn googles_answer_comes_apart_from_the_text() {
        use flectar_mail_core::error::CoreError;
        const ANSWER: &str = "imap.gmail.com (Application-specific password required)";
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = crate::mail_window_tests::Headless(window);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        let form = app.global::<AccountFormStatus>();
        let say = |message: UiMessage| {
            app.set_sync_status(message.clone());
            crate::ui_message::translated(&app, &message)
        };
        let failed = crate::exchange_setup::mail_setup_failed;

        for for_smtp in [true, false] {
            let error = CoreError::AppPasswordNeeded {
                answer: ANSWER.into(),
                for_smtp,
            };
            let text = say(failed(error));
            // As the status outside the form has it.
            assert_eq!(
                text,
                "Account setup failed: Use an app password created in your Google Account. Keep your regular Google password private."
            );
            assert_eq!(form.get_app_password_answer(), ANSWER);
            assert_eq!(form.get_app_password_for_smtp(), for_smtp);
            say(UiMessage::plain("Testing the IMAP connection…"));
            assert_eq!(form.get_app_password_answer(), "");
            assert!(!form.get_app_password_for_smtp());
        }
        let text = say(failed(CoreError::Auth("Invalid credentials".into())));
        assert_eq!(
            text,
            "Account setup failed: auth failed: Invalid credentials"
        );
        assert_eq!(form.get_app_password_answer(), "");
    }
}
