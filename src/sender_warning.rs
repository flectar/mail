//! The line above a message whose sender the mail server couldn't confirm.

use crate::{SenderWarning, mail::MailMessage, reader_host::ReaderRef};

pub(crate) fn project(reader: &ReaderRef, email: &MailMessage) {
    let ui = reader.global::<SenderWarning>();
    let Some(checks) = email.failed_checks else {
        clear(reader);
        return;
    };
    if ui.get_address() != email.address.as_str() {
        ui.set_checks_open(false);
    }
    ui.set_address(email.address.as_str().into());
    ui.set_spf(checks.spf);
    ui.set_dkim(checks.dkim);
    ui.set_dmarc(checks.dmarc);
    ui.set_shown(true);
}

pub(crate) fn clear(reader: &ReaderRef) {
    let ui = reader.global::<SenderWarning>();
    ui.set_shown(false);
    ui.set_checks_open(false);
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use flectar_mail_core::models::FailedChecks;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

    use super::*;
    use crate::AppWindow;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn message(address: &str, failed_checks: Option<FailedChecks>) -> MailMessage {
        let fixture = serde_json::json!({
            "id": 1, "account": "me@example.org", "folder": "INBOX", "sender": "Sender",
            "address": address, "initials": "S", "subject": "Invoice", "preview": "",
            "label_summary": "", "unread": false, "starred": false, "has_attachments": false,
        });
        let mut message = MailMessage::from_fixture(serde_json::from_value(fixture).unwrap());
        message.failed_checks = failed_checks;
        message
    }

    #[test]
    fn the_warning_names_the_address_and_goes_with_its_message() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let reader = ReaderRef::main(&app);
        let ui = reader.global::<SenderWarning>();
        let checks = FailedChecks {
            spf: true,
            dkim: false,
            dmarc: true,
        };

        project(&reader, &message("bank@example.org", Some(checks)));
        assert!(ui.get_shown());
        assert_eq!(ui.get_address(), "bank@example.org");
        assert!(ui.get_spf() && !ui.get_dkim() && ui.get_dmarc());

        // The list of checks stays open while the same message loads again.
        ui.set_checks_open(true);
        project(&reader, &message("bank@example.org", Some(checks)));
        assert!(ui.get_checks_open());
        project(&reader, &message("shop@example.org", Some(checks)));
        assert!(ui.get_shown() && !ui.get_checks_open());

        project(&reader, &message("sender@example.org", None));
        assert!(!ui.get_shown());
    }
}
