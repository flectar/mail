//! Well-known server settings for OAuth providers. Password/IMAP presets for
//! Fastmail, iCloud, and similar providers live in the Slint onboarding flow.

use crate::models::{ConnectionSecurity, MailConnectionSettings, MailProtocol};

pub struct ProviderServers {
    pub mail_protocol: MailProtocol,
    pub incoming_host: &'static str,
    pub incoming_port: u16,
    pub incoming_security: ConnectionSecurity,
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    pub smtp_security: ConnectionSecurity,
}

impl ProviderServers {
    pub fn connection(&self) -> MailConnectionSettings {
        MailConnectionSettings::new(self.incoming_security, self.smtp_security)
    }
}

/// Gmail synchronizes and sends through its REST API. The SMTP endpoint is
/// recorded for completeness and is not contacted. The IMAP endpoint only
/// waits in IDLE to wake the sync when new mail arrives (#677).
pub const GMAIL: ProviderServers = ProviderServers {
    mail_protocol: MailProtocol::Gmail,
    incoming_host: "imap.gmail.com",
    incoming_port: 993,
    incoming_security: ConnectionSecurity::Tls,
    smtp_host: "smtp.gmail.com",
    smtp_port: 465,
    smtp_security: ConnectionSecurity::Tls,
};

/// Gmail's IMAP and POP3 servers, also under their older names, for accounts
/// that sign in with an app password.
pub const GMAIL_INCOMING_HOSTS: [&str; 4] = [
    "imap.gmail.com",
    "imap.googlemail.com",
    "pop.gmail.com",
    "pop.googlemail.com",
];

/// The servers that Gmail and Google Workspace send mail through.
pub const GMAIL_SMTP_HOSTS: [&str; 3] = [
    "smtp.gmail.com",
    "smtp.googlemail.com",
    "smtp-relay.gmail.com",
];

/// No IMAP or SMTP fallback for a Graph sign-in. Endpoints are fixed by
/// the Graph client and never taken from an account or backup.
pub const GRAPH: ProviderServers = ProviderServers {
    mail_protocol: MailProtocol::Graph,
    incoming_host: "graph.microsoft.com",
    incoming_port: 443,
    incoming_security: ConnectionSecurity::Tls,
    smtp_host: "",
    smtp_port: 0,
    smtp_security: ConnectionSecurity::Tls,
};

pub const MICROSOFT: ProviderServers = ProviderServers {
    mail_protocol: MailProtocol::Imap,
    incoming_host: "outlook.office365.com",
    incoming_port: 993,
    incoming_security: ConnectionSecurity::Tls,
    smtp_host: "smtp.office365.com",
    smtp_port: 587,
    smtp_security: ConnectionSecurity::Starttls,
};
