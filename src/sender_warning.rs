//! The line above a message whose sender the account's server doubts.

use crate::{SenderWarning, mail::MailMessage, reader_host::ReaderRef};
use flectar_mail_core::link_safety::{shown_domain, shown_email};
use flectar_mail_core::models::DoubtReason;

pub(crate) fn project(reader: &ReaderRef, email: &MailMessage) {
    let ui = reader.global::<SenderWarning>();
    let Some(doubt) = &email.sender_doubt else {
        clear(reader);
        return;
    };
    if ui.get_message_id() != email.id {
        ui.set_details_open(false);
    }
    let as_shown = |domain: &str| shown_domain(domain).unwrap_or_else(|| domain.to_owned());
    let own = email.address.rsplit('@').next().unwrap_or_default();
    let (kind, through) = match &doubt.reason {
        DoubtReason::Unconfirmed => ("unconfirmed", String::new()),
        DoubtReason::Through(domain) => ("through", as_shown(domain)),
        DoubtReason::Unclear => ("unclear", String::new()),
    };
    ui.set_message_id(email.id);
    ui.set_kind(kind.into());
    ui.set_address(shown_email(&email.address).into());
    ui.set_domain(as_shown(own).into());
    ui.set_through(through.into());
    ui.set_spf(doubt.failed.spf);
    ui.set_dkim(doubt.failed.dkim);
    ui.set_dmarc(doubt.failed.dmarc);
    ui.set_shown(true);
}

pub(crate) fn clear(reader: &ReaderRef) {
    let ui = reader.global::<SenderWarning>();
    ui.set_shown(false);
    ui.set_details_open(false);
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use flectar_mail_core::models::{FailedChecks, SenderDoubt};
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

    fn message(id: i32, address: &str, reason: Option<DoubtReason>) -> MailMessage {
        let fixture = serde_json::json!({
            "id": id, "account": "me@example.org", "folder": "INBOX", "sender": "Sender",
            "address": address, "initials": "S", "subject": "Invoice", "preview": "",
            "label_summary": "", "unread": false, "starred": false, "has_attachments": false,
        });
        let mut message = MailMessage::from_fixture(serde_json::from_value(fixture).unwrap());
        message.sender_doubt = reason.map(|reason| SenderDoubt {
            reason,
            failed: FailedChecks {
                spf: true,
                ..FailedChecks::default()
            },
        });
        message
    }

    #[test]
    fn the_line_names_the_sender_and_goes_with_its_message() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let reader = ReaderRef::main(&app);
        let ui = reader.global::<SenderWarning>();
        let unconfirmed = |id| message(id, "bank@example.org", Some(DoubtReason::Unconfirmed));

        project(&reader, &unconfirmed(1));
        assert!(ui.get_shown());
        assert_eq!(ui.get_kind(), "unconfirmed");
        assert_eq!(ui.get_address(), "bank@example.org");
        assert!(ui.get_spf() && !ui.get_dkim() && !ui.get_dmarc());

        // The details stay open while the same message loads again, and close
        // for the sender's next one.
        ui.set_details_open(true);
        project(&reader, &unconfirmed(1));
        assert!(ui.get_details_open());
        project(&reader, &unconfirmed(2));
        assert!(ui.get_shown() && !ui.get_details_open());

        // A domain whose letters could pass for others shows in ASCII.
        let look_alike = "xn--pple-43d.com";
        let through = DoubtReason::Through(look_alike.into());
        project(&reader, &message(3, "hi@xn--bcher-kva.de", Some(through)));
        assert_eq!(ui.get_kind(), "through");
        assert_eq!(ui.get_through(), look_alike);
        assert_eq!(ui.get_domain(), "bücher.de");

        project(&reader, &message(4, "sender@example.org", None));
        assert!(!ui.get_shown());
    }
}
