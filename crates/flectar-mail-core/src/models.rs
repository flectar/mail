//! Data models shared by the core and native application. Serialized field
//! names remain stable for persisted JSON and provider-facing payloads.

use serde::{Deserialize, Serialize};

/// The service behind an account. It decides how the user signs in and which
/// provider extras (calendars, aliases) exist; [`MailProtocol`] decides how
/// mail itself is synchronized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Any standards-based server the user configures by hand.
    Generic,
    Gmail,
    Microsoft,
}

impl Provider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Gmail => "gmail",
            Self::Microsoft => "microsoft",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "generic" => Some(Self::Generic),
            "gmail" => Some(Self::Gmail),
            "microsoft" => Some(Self::Microsoft),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    Password,
    Oauth2,
    /// The Kerberos sign-in the computer holds, which an Exchange account
    /// signs in with as the principal in its user name (#809). Nothing
    /// secret is kept.
    Device,
}

/// The wire protocol an account uses for mail. Every synchronization,
/// mailbox, and action code path dispatches on this value exhaustively, so a
/// protocol can never silently inherit another protocol's behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailProtocol {
    /// The Gmail REST API for synchronization, labels, drafts, and sending.
    Gmail,
    /// Microsoft Graph for an Outlook or Microsoft 365 mailbox.
    Graph,
    /// IMAP access with SMTP submission.
    Imap,
    /// RFC 8620/8621 JMAP Mail and EmailSubmission.
    Jmap,
    /// POP3 download into folders that exist only on this device, with SMTP
    /// submission.
    Pop3,
    /// No server at all: mail the user imported, kept in folders that exist
    /// only on this device. There is at most one such account, and it has no
    /// address, sign-in, or settings, so it never sends.
    Local,
    /// Exchange Web Services, for the Exchange Servers organizations run
    /// themselves (#809).
    Exchange,
}

impl MailProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::Imap => "imap",
            Self::Jmap => "jmap",
            Self::Pop3 => "pop3",
            Self::Local => "local",
            Self::Exchange => "exchange",
            Self::Graph => "graph",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "gmail" => Some(Self::Gmail),
            "imap" => Some(Self::Imap),
            "jmap" => Some(Self::Jmap),
            "pop3" => Some(Self::Pop3),
            "local" => Some(Self::Local),
            "exchange" => Some(Self::Exchange),
            "graph" => Some(Self::Graph),
            _ => None,
        }
    }

    /// Whether one message can belong to several mailboxes at once (Gmail
    /// labels, JMAP `mailboxIds`). Single-folder protocols store location in
    /// `messages.folder_id` alone.
    pub const fn has_multi_mailbox_messages(self) -> bool {
        match self {
            Self::Gmail | Self::Jmap => true,
            Self::Imap | Self::Pop3 | Self::Local | Self::Exchange | Self::Graph => false,
        }
    }
}

/// The strongest receiver-reported authentication result that the mail UI
/// may present for a message. These values describe message/domain
/// authentication, not whether the content itself is safe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderVerification {
    #[default]
    None,
    /// The visible From domain passed DMARC and an aligned DKIM signature.
    Domain,
    /// Microsoft 365's composite authentication passed.
    Microsoft,
    /// The receiver completed BIMI validation without reporting verified
    /// authority evidence.
    Bimi,
    /// BIMI passed and the receiver reports valid authority evidence
    /// (for example a VMC or CMC).
    Brand,
}

impl SenderVerification {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Domain => "domain",
            Self::Microsoft => "microsoft",
            Self::Bimi => "bimi",
            Self::Brand => "brand",
        }
    }

    pub fn from_storage(value: &str) -> Self {
        match value {
            "domain" => Self::Domain,
            "microsoft" => Self::Microsoft,
            "bimi" => Self::Bimi,
            "brand" => Self::Brand,
            _ => Self::None,
        }
    }

    pub fn is_verified(self) -> bool {
        self != Self::None
    }
}

impl AuthKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Oauth2 => "oauth2",
            Self::Device => "device",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "password" => Some(Self::Password),
            "oauth2" => Some(Self::Oauth2),
            "device" => Some(Self::Device),
            _ => None,
        }
    }
}

/// How much existing server history an account downloads in the background.
/// This is deliberately a download boundary, not a retention policy: reducing
/// the window never deletes mail that is already available locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MailHistory {
    OneMonth,
    ThreeMonths,
    SixMonths,
    OneYear,
    All,
}

/// What an account downloads ahead of time within its mail history (#253).
/// Anything not downloaded comes from the server when it's opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DownloadPolicy {
    /// Headers alone: messages download when they're opened.
    Headers,
    /// Headers and messages, with attachments when they're opened.
    #[default]
    Messages,
    /// Messages and their attachments, up to
    /// [`DownloadPolicy::LARGEST_ATTACHMENT`] each, to open offline.
    Everything,
}

impl DownloadPolicy {
    /// Attachments larger than this download when they're opened, as their
    /// provider's sending limits are often about this size.
    pub const LARGEST_ATTACHMENT: i64 = 25 * 1024 * 1024;

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Headers => "headers",
            Self::Messages => "messages",
            Self::Everything => "everything",
        }
    }

    pub fn from_storage(value: &str) -> Option<Self> {
        match value {
            "headers" => Some(Self::Headers),
            "messages" => Some(Self::Messages),
            "everything" => Some(Self::Everything),
            _ => None,
        }
    }
}

impl MailHistory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneMonth => "oneMonth",
            Self::ThreeMonths => "threeMonths",
            Self::SixMonths => "sixMonths",
            Self::OneYear => "oneYear",
            Self::All => "all",
        }
    }

    pub fn from_storage(value: &str) -> Option<Self> {
        match value {
            "oneMonth" => Some(Self::OneMonth),
            "threeMonths" => Some(Self::ThreeMonths),
            "sixMonths" => Some(Self::SixMonths),
            "oneYear" => Some(Self::OneYear),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub const fn months(self) -> Option<u32> {
        match self {
            Self::OneMonth => Some(1),
            Self::ThreeMonths => Some(3),
            Self::SixMonths => Some(6),
            Self::OneYear => Some(12),
            Self::All => None,
        }
    }

    /// UTC calendar-date boundary used by Gmail and IMAP searches. Calendar
    /// months match the user-facing labels better than fixed 30-day buckets.
    pub fn cutoff_date_at(self, timestamp_ms: i64) -> Option<chrono::NaiveDate> {
        let months = self.months()?;
        let at = chrono::DateTime::from_timestamp_millis(timestamp_ms)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH);
        at.date_naive()
            .checked_sub_months(chrono::Months::new(months))
    }

    pub fn cutoff_ms_at(self, timestamp_ms: i64) -> Option<i64> {
        self.cutoff_date_at(timestamp_ms).and_then(|date| {
            date.and_hms_opt(0, 0, 0)
                .map(|value| value.and_utc().timestamp_millis())
        })
    }
}

/// Transport security of one mail connection. Stored explicitly for every
/// account so the server port never decides whether a connection is
/// encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionSecurity {
    /// TLS from the first byte.
    Tls,
    /// A plaintext greeting upgraded with STARTTLS before any credentials
    /// are sent. A server that refuses the upgrade is never used.
    Starttls,
    /// No encryption: the password and every message cross the network in
    /// the clear. Only password sign-in is allowed this way.
    None,
}

impl ConnectionSecurity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::Starttls => "starttls",
            Self::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tls" => Some(Self::Tls),
            "starttls" => Some(Self::Starttls),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub const fn is_encrypted(self) -> bool {
        match self {
            Self::Tls | Self::Starttls => true,
            Self::None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailConnectionSettings {
    /// Security of the incoming mail server (IMAP).
    pub incoming_security: ConnectionSecurity,
    pub smtp_security: ConnectionSecurity,
    /// Additional trust anchors for this account only; normal hostname and
    /// validity checks still apply. Contains public certificates, never keys.
    #[serde(default)]
    pub trusted_certificate_pem: String,
    /// Server certificates the user accepted for this account although they
    /// don't name its servers (#891). Each covers one certificate on one
    /// host and port, and waives only the name check.
    #[serde(default)]
    pub certificate_exceptions: Vec<CertificateException>,
    /// The account's servers the user allowed older encryption, DHE key
    /// exchange, because they offer nothing newer (#721).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dhe_servers: Vec<DheServer>,
    /// The proxy the account's connections go through: the app's, none, or
    /// its own (#250).
    #[serde(default)]
    pub proxy: crate::net::proxy::AccountProxy,
    /// How the incoming server is signed in to (#252).
    #[serde(default)]
    pub incoming_login: LoginMethod,
    /// How the SMTP server is signed in to.
    #[serde(default)]
    pub smtp_login: LoginMethod,
    /// The SMTP server's own username, when it isn't the account's. Its
    /// password is saved apart, or is the account's when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp_username: Option<String>,
    /// How long to wait for the account's servers, in seconds, when it isn't
    /// the standard [`crate::net::timeouts::STANDARD`] (#252).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_timeout_secs: Option<u32>,
    /// For a shared mailbox, the address of the account it was added from,
    /// whose sign-in opens it: a Microsoft 365 one keeps no tokens of its
    /// own, and [`AccountConfig::email`] and `username` hold the shared
    /// address; a JMAP one keeps no password of its own, and
    /// [`AccountConfig::jmap_account_id`] names the shared account in that
    /// account's JMAP Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_login_email: Option<String>,
}

impl MailConnectionSettings {
    pub fn new(incoming_security: ConnectionSecurity, smtp_security: ConnectionSecurity) -> Self {
        Self {
            incoming_security,
            smtp_security,
            trusted_certificate_pem: String::new(),
            certificate_exceptions: Vec::new(),
            dhe_servers: Vec::new(),
            proxy: crate::net::proxy::AccountProxy::App,
            incoming_login: LoginMethod::Automatic,
            smtp_login: LoginMethod::Automatic,
            smtp_username: None,
            server_timeout_secs: None,
            oauth_login_email: None,
        }
    }

    /// How long to wait for the account's servers before giving up (#252).
    pub fn server_timeout(&self) -> std::time::Duration {
        self.server_timeout_secs
            .map_or(crate::net::timeouts::STANDARD, |seconds| {
                std::time::Duration::from_secs(u64::from(seconds))
            })
    }
}

/// A server certificate the user accepted for one of an account's servers
/// although it is issued for other names, as when a hosting provider serves
/// its own certificate for every domain it hosts (#891). The certificate's
/// chain and validity period are still checked, and a new certificate,
/// such as a renewed one, needs to be accepted again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateException {
    /// The server's host name as the account names it.
    pub host: String,
    pub port: u16,
    /// SHA-256 of the server's certificate (DER), as lowercase hex.
    pub sha256: String,
    /// What the certificate says, to show beside a new certificate the
    /// server presents later: the DNS names it's issued for, the
    /// organization it's issued to and who issued it.
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(default)]
    pub issuer: String,
    /// When the certificate expires, in seconds since 1970, to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<i64>,
}

impl CertificateException {
    /// Whether this exception is for the server at `host` and `port`. Host
    /// names compare without regard to case, as DNS names do.
    pub fn is_for(&self, host: &str, port: u16) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host)
    }
}

/// One of an account's servers that the user allowed DHE key exchange,
/// which the app otherwise doesn't offer, because the server offers no
/// ECDHE (#721). DHE stays limited to the groups the app checked in advance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DheServer {
    /// The server's host name as the account names it.
    pub host: String,
    pub port: u16,
}

impl DheServer {
    /// Whether this is the server at `host` and `port`, host names compared
    /// without regard to case.
    pub fn is_for(&self, host: &str, port: u16) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host)
    }
}

/// How Flectar Mail signs in to a server with a password (#252).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginMethod {
    /// As the server offers, with SASL PLAIN where it's announced and the
    /// plain login command otherwise or when PLAIN fails.
    #[default]
    Automatic,
    /// SASL PLAIN (RFC 4616), as IMAP's AUTHENTICATE PLAIN and POP3's and
    /// SMTP's AUTH PLAIN.
    Plain,
    /// The plain login command, as IMAP's LOGIN, POP3's USER and PASS and
    /// SMTP's AUTH LOGIN.
    Login,
    /// No sign-in, for an SMTP server that relays the mail of its network.
    None,
}

impl LoginMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Plain => "plain",
            Self::Login => "login",
            Self::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "automatic" => Some(Self::Automatic),
            "plain" => Some(Self::Plain),
            "login" => Some(Self::Login),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Who files a copy after an SMTP submission. API transports own their filing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SentCopyPolicy {
    #[default]
    Auto,
    Server,
    Client,
}

impl SentCopyPolicy {
    pub fn should_append(self, provider: Provider) -> bool {
        match self {
            Self::Auto => !matches!(provider, Provider::Gmail | Provider::Microsoft),
            Self::Server => false,
            Self::Client => true,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Server => "server",
            Self::Client => "client",
        }
    }

    pub fn from_storage(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "server" => Some(Self::Server),
            "client" => Some(Self::Client),
            _ => None,
        }
    }
}

/// How an account's messages start: formatted, or as plain text only. Each message can change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageFormat {
    #[default]
    Formatted,
    PlainText,
}

impl MessageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Formatted => "formatted",
            Self::PlainText => "plainText",
        }
    }

    pub fn from_storage(value: &str) -> Option<Self> {
        match value {
            "formatted" => Some(Self::Formatted),
            "plainText" => Some(Self::PlainText),
            _ => None,
        }
    }
}

/// How long a POP3 account leaves downloaded mail on its server. Mail is
/// removed from the server only once this device has stored it, and every
/// choice but `Always` also removes mail deleted here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeepOnServer {
    #[default]
    Always,
    UntilDeleted,
    SevenDays,
    FourteenDays,
    ThirtyDays,
    UntilDownloaded,
}

impl KeepOnServer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::UntilDeleted => "untilDeleted",
            Self::SevenDays => "sevenDays",
            Self::FourteenDays => "fourteenDays",
            Self::ThirtyDays => "thirtyDays",
            Self::UntilDownloaded => "untilDownloaded",
        }
    }

    pub fn from_storage(value: &str) -> Option<Self> {
        match value {
            "always" => Some(Self::Always),
            "untilDeleted" => Some(Self::UntilDeleted),
            "sevenDays" => Some(Self::SevenDays),
            "fourteenDays" => Some(Self::FourteenDays),
            "thirtyDays" => Some(Self::ThirtyDays),
            "untilDownloaded" => Some(Self::UntilDownloaded),
            _ => None,
        }
    }

    /// How many days downloaded mail stays on the server, when that's
    /// limited.
    pub const fn days(self) -> Option<u32> {
        match self {
            Self::Always | Self::UntilDeleted => None,
            Self::SevenDays => Some(7),
            Self::FourteenDays => Some(14),
            Self::ThirtyDays => Some(30),
            Self::UntilDownloaded => Some(0),
        }
    }

    /// Whether mail deleted here is removed from the server.
    pub const fn removes_deleted(self) -> bool {
        !matches!(self, Self::Always)
    }
}

/// How often an account checks for new mail (#251).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckInterval {
    /// As often as Settings has every account check.
    #[default]
    App,
    /// Every this many minutes, one of [`CheckInterval::MINUTES`].
    Minutes(u32),
    /// Only when the user asks, and when the app starts.
    Manual,
}

impl CheckInterval {
    /// The intervals an account can check at.
    pub const MINUTES: [u32; 5] = [1, 5, 15, 30, 60];

    /// Whether an account can be set to check this way.
    pub fn is_offered(self) -> bool {
        match self {
            Self::App | Self::Manual => true,
            Self::Minutes(minutes) => Self::MINUTES.contains(&minutes),
        }
    }
}

/// Typed contents of `accounts.settings_json`.
///
/// Flectar Mail Sync takes them to the user's other devices, but for those in
/// `PER_DEVICE_ACCOUNT_SETTINGS`. A new field that syncs is always written,
/// also when it is empty: a device that updates takes on what the others have
/// only for a field that is always there, and a field left out can't be
/// emptied on the others. It goes here and not into a type inside, such as
/// [`MailConnectionSettings`]: versions that don't know a field there drop it
/// when they write the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSettings {
    // Missing fields can occur in imported development-era configuration.
    // Apply the same bounded default as a newly created account so an absent
    // value never triggers an unbounded mailbox download.
    #[serde(default = "default_mail_history")]
    pub mail_history: MailHistory,
    /// What this device downloads ahead of time within the mail history
    /// (#253). Each device keeps its own, as it goes with the device's
    /// storage and network.
    #[serde(default)]
    pub download: DownloadPolicy,
    #[serde(default)]
    pub security: crate::mail_security::MailSecurity,
    pub connection: MailConnectionSettings,
    /// The sender identity Flectar should preselect for new messages. The
    /// authenticated account address remains the account/login identity.
    #[serde(default)]
    pub default_sender_email: Option<String>,
    /// The name people see next to the sign-in address in mail from it, as
    /// the user chose it (#1219). `None` sends with the name the provider
    /// gives, if any. Always written, null too, as Flectar Mail Sync carries
    /// a field a record leaves out over from the copy it replaces.
    #[serde(default)]
    pub sender_name: Option<String>,
    #[serde(default)]
    pub sent_copy_policy: SentCopyPolicy,
    /// POP3 accounts only.
    #[serde(default)]
    pub keep_on_server: KeepOnServer,
    /// How new messages start.
    #[serde(default)]
    pub message_format: MessageFormat,
    /// Replies and forwards to messages that are plain text only start in plain text, also
    /// when new messages start formatted.
    #[serde(default = "plain_text_replies_default")]
    pub plain_text_replies: bool,
    /// Replies start below the original they quote, which goes into the
    /// message as text to answer between its lines (#544).
    #[serde(default)]
    pub reply_below_quote: bool,
    /// Archived mail goes to folders by its date, inside the Archive.
    #[serde(default)]
    pub archive_by: crate::archive_by_date::ArchiveBy,
    /// Archived mail went to folders by its date at some time, so the Archive
    /// lists what is in those too.
    #[serde(default)]
    pub archived_by_date: bool,
    /// Why the server refused this device one of those folders, until it
    /// makes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_refused: Option<String>,
    /// A signature goes into a message under the standard `-- ` line, which
    /// lets mail apps tell it from the message and leave it out of quotes.
    #[serde(default = "signature_separator_default")]
    pub signature_separator: bool,
    /// New messages ask for a read receipt (RFC 8098), which each message
    /// can still change.
    #[serde(default)]
    pub request_read_receipts: bool,
    /// IMAP accounts only: list and sync the folders the user subscribed to
    /// (RFC 9051 6.3.7), plus the Inbox, a folder for each purpose Flectar
    /// Mail files mail into, and the folders rules file into.
    #[serde(default)]
    pub subscribed_folders_only: bool,
    /// How often the account checks for new mail.
    #[serde(default)]
    pub check_interval: CheckInterval,
    /// IMAP, JMAP, Gmail and Exchange accounts: the server tells of new
    /// mail as it arrives (IMAP IDLE, JMAP's event source; for Gmail, IMAP
    /// IDLE wakes the sync through its API; for Exchange, the streaming
    /// notifications of its web services). Off, the account checks at its
    /// interval instead. An account that checks only when asked doesn't
    /// listen either.
    #[serde(default = "push_default")]
    pub push: bool,
    /// New mail in the account shows notifications and counts on the app icon,
    /// as far as the app's own settings have them (#1926). Each device keeps
    /// its own. Read in SQL too (`repo::accounts::NOTIFIES`).
    #[serde(default = "notifications_default")]
    pub notifications: bool,
    /// Copies every message written from the account starts with, whichever
    /// sender identity it's from (#252).
    #[serde(default)]
    pub copies: AutomaticCopies,
    /// Copies the messages written from one of the account's sender
    /// identities start with too, by the identity's address in lowercase.
    #[serde(default)]
    pub identity_copies: std::collections::BTreeMap<String, AutomaticCopies>,
    /// The folders of an IMAP account chosen by hand for roles such as Sent,
    /// as their paths by role (#252). A role without one goes to the folder
    /// the server suggests. Always written, empty too: Flectar Mail Sync
    /// keeps the fields a record leaves out as a newer version's.
    #[serde(default)]
    pub folder_roles: std::collections::BTreeMap<String, String>,
    /// The folders hidden from the sidebar and the Move to list, with the
    /// folders in them, by their paths (#253). Their mail still syncs. Always
    /// written, empty too, as `folder_roles` is.
    #[serde(default)]
    pub hidden_folders: std::collections::BTreeSet<String>,
    /// The account's folders and Gmail labels kept at the top of the sidebar,
    /// by their paths, with the place each has among the favorites of all
    /// accounts. See `repo::favorite_folders`. Always written, empty too, as
    /// `folder_roles` is.
    #[serde(default)]
    pub favorite_folders: std::collections::BTreeMap<String, i64>,
    /// IMAP accounts: the folders this device leaves out of its background
    /// sync, by their paths (#253). Opening one checks it once. The Inbox,
    /// Sent, Drafts and Scheduled always sync. Each device keeps its own, as
    /// it does `mail_history`.
    #[serde(default)]
    pub unsynced_folders: std::collections::BTreeSet<String>,
    /// The Microsoft Entra tenant a Microsoft account signed in from, as its
    /// ID token's `tid` claim names it. Every personal Microsoft account
    /// shares one, [`PERSONAL_MICROSOFT_TENANT`]. Accounts that last signed
    /// in before it was kept have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microsoft_tenant: Option<String>,
    /// Only this device may send recipient prefixes to this account's
    /// Microsoft 365 directory, and only after an explicit opt-in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub company_directory: bool,
    /// For a JMAP account, the shared accounts of its Session, by id, whose
    /// shared mailbox the user removed. They aren't added again by
    /// themselves, only from Add shared mailbox. Kept even when empty, as
    /// Flectar Mail Sync carries a field a record leaves out over from the
    /// copy it replaces (see `keep_unknown_fields`), so a list emptied here
    /// would come back.
    #[serde(default)]
    pub declined_shared_accounts: std::collections::BTreeSet<String>,
    /// For a JMAP shared mailbox, that the user can't send from it, as the
    /// server last said. Always written, `false` too, as Flectar Mail Sync
    /// keeps the fields a record leaves out as a newer version's. Another
    /// device's word counts only until this one has asked the server.
    #[serde(default)]
    pub receives_only: bool,
}

/// The tenant of every personal Microsoft account (Outlook.com, Hotmail),
/// as Microsoft documents it for the ID token's `tid` claim.
pub const PERSONAL_MICROSOFT_TENANT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

/// Whether `email` is at one of Outlook.com's own domains, such as
/// outlook.com, hotmail.co.uk or live.fr, which only personal Microsoft
/// accounts have. Work domains merely starting with one, such as a
/// university's live.example.edu, aren't.
pub fn personal_microsoft_address(email: &str) -> bool {
    let domain = email
        .rsplit_once('@')
        .map_or("", |(_, domain)| domain)
        .trim()
        .to_ascii_lowercase();
    let Some((brand, rest)) = domain.split_once('.') else {
        return false;
    };
    let country = |code: &str| code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase());
    let suffix = match rest.split_once('.') {
        None => rest == "com" || country(rest),
        Some((second, code)) => matches!(second, "co" | "com") && country(code),
    };
    matches!(
        domain.as_str(),
        "msn.com" | "passport.com" | "windowslive.com"
    ) || (matches!(brand, "outlook" | "hotmail" | "live") && suffix)
}

const fn plain_text_replies_default() -> bool {
    true
}

const fn signature_separator_default() -> bool {
    true
}

const fn push_default() -> bool {
    true
}

const fn notifications_default() -> bool {
    true
}

impl AccountSettings {
    /// Settings of a newly created account. Connection security has no
    /// default: every account records the modes it was configured with.
    pub fn new(connection: MailConnectionSettings) -> Self {
        Self {
            mail_history: default_mail_history(),
            download: DownloadPolicy::default(),
            security: Default::default(),
            connection,
            default_sender_email: None,
            sender_name: None,
            sent_copy_policy: SentCopyPolicy::Auto,
            keep_on_server: KeepOnServer::Always,
            message_format: MessageFormat::Formatted,
            plain_text_replies: plain_text_replies_default(),
            reply_below_quote: false,
            archive_by: Default::default(),
            archived_by_date: false,
            archive_refused: None,
            signature_separator: signature_separator_default(),
            request_read_receipts: false,
            subscribed_folders_only: false,
            check_interval: CheckInterval::App,
            push: push_default(),
            notifications: notifications_default(),
            folder_roles: std::collections::BTreeMap::new(),
            hidden_folders: std::collections::BTreeSet::new(),
            favorite_folders: std::collections::BTreeMap::new(),
            unsynced_folders: std::collections::BTreeSet::new(),
            copies: AutomaticCopies::default(),
            identity_copies: std::collections::BTreeMap::new(),
            microsoft_tenant: None,
            company_directory: false,
            declined_shared_accounts: std::collections::BTreeSet::new(),
            receives_only: false,
        }
    }

    /// The copies a message written from `identity` starts with: the
    /// account's, the identity's own, and the Bcc its provider keeps.
    pub fn copies_for(&self, identity: &SenderIdentity) -> AutomaticCopies {
        let own = self
            .identity_copies
            .get(&identity.email.trim().to_lowercase())
            .cloned()
            .unwrap_or_default();
        let provider = AutomaticCopies {
            cc: Vec::new(),
            bcc: identity.bcc.clone(),
        };
        self.copies.clone().and(&own).and(&provider)
    }
}

const fn default_mail_history() -> MailHistory {
    MailHistory::SixMonths
}

#[cfg(test)]
mod account_settings_tests {
    use super::*;

    const MINIMAL_SETTINGS: &str =
        r#"{"connection":{"incomingSecurity":"tls","smtpSecurity":"starttls"}}"#;

    #[test]
    fn keep_on_server_defaults_to_always_and_survives_serialization() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert_eq!(settings.keep_on_server, KeepOnServer::Always);
        for keep in [
            KeepOnServer::Always,
            KeepOnServer::UntilDeleted,
            KeepOnServer::SevenDays,
            KeepOnServer::FourteenDays,
            KeepOnServer::ThirtyDays,
            KeepOnServer::UntilDownloaded,
        ] {
            settings.keep_on_server = keep;
            let restored: AccountSettings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored.keep_on_server, keep);
            assert_eq!(KeepOnServer::from_storage(keep.as_str()), Some(keep));
        }
        assert!(!KeepOnServer::Always.removes_deleted());
        assert_eq!(KeepOnServer::UntilDeleted.days(), None);
        assert_eq!(KeepOnServer::FourteenDays.days(), Some(14));
        assert_eq!(KeepOnServer::UntilDownloaded.days(), Some(0));
    }

    #[test]
    fn message_format_defaults_and_choices_survive_serialization() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        // Accounts from before the choice start formatted, with plain-text replies to plain text.
        assert_eq!(settings.message_format, MessageFormat::Formatted);
        assert!(settings.plain_text_replies);
        // And replies above the original, until the account says otherwise.
        assert!(!settings.reply_below_quote);
        assert!(!AccountSettings::new(settings.connection.clone()).reply_below_quote);
        settings.reply_below_quote = true;
        let restored: AccountSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(restored.reply_below_quote);
        // Signatures go in under a separator line, until the account says otherwise.
        assert!(settings.signature_separator);
        assert!(AccountSettings::new(settings.connection.clone()).signature_separator);
        settings.signature_separator = false;
        let restored: AccountSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(!restored.signature_separator);
        let new = AccountSettings::new(settings.connection.clone());
        assert_eq!(
            (new.message_format, new.plain_text_replies),
            (MessageFormat::Formatted, true)
        );
        for format in [MessageFormat::Formatted, MessageFormat::PlainText] {
            settings.message_format = format;
            settings.plain_text_replies = false;
            let restored: AccountSettings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(
                (restored.message_format, restored.plain_text_replies),
                (format, false)
            );
            assert_eq!(MessageFormat::from_storage(format.as_str()), Some(format));
        }
        assert_eq!(MessageFormat::from_storage("html"), None);
    }

    #[test]
    fn sent_copy_defaults_and_overrides_survive_serialization() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert_eq!(settings.sent_copy_policy, SentCopyPolicy::Auto);
        assert!(!settings.sent_copy_policy.should_append(Provider::Microsoft));
        assert!(settings.sent_copy_policy.should_append(Provider::Generic));
        for policy in [
            SentCopyPolicy::Auto,
            SentCopyPolicy::Server,
            SentCopyPolicy::Client,
        ] {
            settings.sent_copy_policy = policy;
            let restored: AccountSettings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored.sent_copy_policy, policy);
            assert_eq!(SentCopyPolicy::from_storage(policy.as_str()), Some(policy));
        }
        assert!(SentCopyPolicy::Client.should_append(Provider::Microsoft));
        assert!(!SentCopyPolicy::Server.should_append(Provider::Generic));
    }

    /// Microsoft 365 files the copy of a shared mailbox's mail in the Sent
    /// Items of the user who signed in, so the app files the shared
    /// mailbox's own, unless the account says the server does.
    #[test]
    fn shared_mailboxes_file_their_own_sent_copies() {
        let mut config = AccountConfig {
            id: 2,
            email: "sales@contoso.test".into(),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Microsoft,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Imap,
            username: "sales@contoso.test".into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
            incoming_host: "outlook.office365.com".into(),
            incoming_port: 993,
            smtp_host: "smtp.office365.com".into(),
            smtp_port: 587,
            settings: serde_json::from_str(MINIMAL_SETTINGS).unwrap(),
        };
        assert!(!config.is_shared_mailbox());
        assert!(!config.appends_sent_copies());
        assert_eq!(config.smtp_oauth_username(), "sales@contoso.test");

        config.settings.connection.oauth_login_email = Some(" ".into());
        assert!(!config.is_shared_mailbox());
        config.settings.connection.oauth_login_email = Some("megan@contoso.test".into());
        assert_eq!(config.shared_mailbox_owner(), Some("megan@contoso.test"));
        assert_eq!(config.smtp_oauth_username(), "megan@contoso.test");
        assert!(config.appends_sent_copies());
        config.settings.sent_copy_policy = SentCopyPolicy::Server;
        assert!(!config.appends_sent_copies());
        config.settings.sent_copy_policy = SentCopyPolicy::Client;
        assert!(config.appends_sent_copies());
    }

    fn address(name: Option<&str>, email: &str) -> Address {
        Address {
            name: name.map(str::to_owned),
            email: email.to_owned(),
        }
    }

    /// A message from an identity starts with the account's copies, the
    /// identity's own and its provider's Bcc, each address once, and one in
    /// Cc gets no copy in Bcc too (#252).
    #[test]
    fn copies_join_the_account_the_identity_and_its_provider() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert!(settings.copies.is_empty() && settings.identity_copies.is_empty());
        // Always written, so Flectar Mail Sync carries an emptied list too.
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["copies"], serde_json::json!({"cc": [], "bcc": []}));
        assert_eq!(json["identityCopies"], serde_json::json!({}));

        settings.copies = AutomaticCopies {
            cc: vec![address(Some("Boss"), "boss@example.com")],
            bcc: vec![address(None, "archive@example.com")],
        };
        settings.identity_copies.insert(
            "sales@example.com".into(),
            AutomaticCopies {
                cc: vec![address(None, "team@example.com")],
                bcc: vec![address(None, "BOSS@example.com")],
            },
        );
        let identity = |email: &str, bcc: Vec<Address>| SenderIdentity {
            account_id: 1,
            email: email.into(),
            display_name: None,
            reply_to_email: None,
            is_primary: false,
            is_provider_default: false,
            verification_status: "accepted".into(),
            last_synced_at: 0,
            source: SenderIdentitySource::Provider,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc,
        };
        let sales = identity(
            "Sales@Example.com",
            vec![
                address(None, "ledger@example.com"),
                address(None, "team@example.com"),
            ],
        );
        assert_eq!(
            settings.copies_for(&sales),
            AutomaticCopies {
                cc: vec![
                    address(Some("Boss"), "boss@example.com"),
                    address(None, "team@example.com"),
                ],
                bcc: vec![
                    address(None, "archive@example.com"),
                    address(None, "ledger@example.com"),
                ],
            }
        );
        // Another identity gets the account's alone.
        assert_eq!(
            settings.copies_for(&identity("me@example.com", Vec::new())),
            settings.copies
        );
        let restored: AccountSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored, settings);
    }

    /// An account downloads messages ahead of time unless it's set otherwise,
    /// and the choice survives storage (#253).
    #[test]
    fn what_an_account_downloads_starts_at_messages_and_is_kept() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert_eq!(settings.download, DownloadPolicy::Messages);
        for download in [
            DownloadPolicy::Headers,
            DownloadPolicy::Messages,
            DownloadPolicy::Everything,
        ] {
            settings.download = download;
            let restored: AccountSettings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored.download, download);
            assert_eq!(
                DownloadPolicy::from_storage(download.as_str()),
                Some(download)
            );
        }
        assert_eq!(DownloadPolicy::from_storage("bodies"), None);
    }

    /// Every folder starts synced, and the unsynced ones are always written
    /// (#253).
    #[test]
    fn unsynced_folders_start_empty_and_are_always_written() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert!(settings.unsynced_folders.is_empty());
        assert!(
            serde_json::to_string(&settings)
                .unwrap()
                .contains(r#""unsyncedFolders":[]"#)
        );
        settings.unsynced_folders.insert("Archive".into());
        let restored: AccountSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.unsynced_folders, settings.unsynced_folders);
    }

    /// No folder starts hidden, and the hidden ones are always written, so
    /// Flectar Mail Sync carries showing the last one again (#253).
    #[test]
    fn hidden_folders_start_empty_and_are_always_written() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert!(settings.hidden_folders.is_empty());
        assert!(
            serde_json::to_string(&settings)
                .unwrap()
                .contains(r#""hiddenFolders":[]"#)
        );
        settings.hidden_folders.insert("Notes".into());
        let restored: AccountSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            restored.hidden_folders,
            std::collections::BTreeSet::from(["Notes".to_owned()])
        );
    }

    #[test]
    fn subscribed_folders_only_starts_off_and_survives_serialization() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert!(!settings.subscribed_folders_only);
        settings.subscribed_folders_only = true;
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains(r#""subscribedFoldersOnly":true"#));
        let restored: AccountSettings = serde_json::from_str(&json).unwrap();
        assert!(restored.subscribed_folders_only);
    }

    #[test]
    fn accounts_check_as_settings_say_with_push_until_changed() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert_eq!(settings.check_interval, CheckInterval::App);
        assert!(settings.push);
        for (interval, stored) in [
            (
                CheckInterval::Minutes(30),
                r#""checkInterval":{"minutes":30}"#,
            ),
            (CheckInterval::Manual, r#""checkInterval":"manual""#),
            (CheckInterval::App, r#""checkInterval":"app""#),
        ] {
            settings.check_interval = interval;
            settings.push = false;
            let json = serde_json::to_string(&settings).unwrap();
            assert!(json.contains(stored), "{json}");
            assert!(json.contains(r#""push":false"#), "{json}");
            let restored: AccountSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(restored.check_interval, interval);
            assert!(!restored.push);
        }
        for minutes in CheckInterval::MINUTES {
            assert!(CheckInterval::Minutes(minutes).is_offered());
        }
        assert!(!CheckInterval::Minutes(0).is_offered());
        assert!(!CheckInterval::Minutes(7).is_offered());
    }

    /// Also from a backup made before there was a choice.
    #[test]
    fn accounts_notify_until_turned_off() {
        let mut settings: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert!(settings.notifications);
        settings.notifications = false;
        let json = serde_json::to_string(&settings).unwrap();
        let restored: AccountSettings = serde_json::from_str(&json).unwrap();
        assert!(!restored.notifications);
    }

    #[test]
    fn new_and_partially_stored_settings_share_the_bounded_default() {
        let connection =
            MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Starttls);
        let created = AccountSettings::new(connection.clone());
        assert_eq!(created.mail_history, MailHistory::SixMonths);
        let stored: AccountSettings = serde_json::from_str(MINIMAL_SETTINGS).unwrap();
        assert_eq!(stored, created);
        assert_eq!(stored.connection.trusted_certificate_pem, "");
    }

    #[test]
    fn connection_security_is_never_inferred() {
        assert!(serde_json::from_str::<AccountSettings>("{}").is_err());
        assert!(
            serde_json::from_str::<AccountSettings>(
                r#"{"connection":{"incomingSecurity":"auto","smtpSecurity":"tls"}}"#
            )
            .is_err()
        );
        assert_eq!(ConnectionSecurity::parse("auto"), None);
        for security in [
            ConnectionSecurity::Tls,
            ConnectionSecurity::Starttls,
            ConnectionSecurity::None,
        ] {
            assert_eq!(ConnectionSecurity::parse(security.as_str()), Some(security));
        }
    }

    #[test]
    fn calendar_month_cutoffs_are_stable_at_month_ends() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 8, 31)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        assert_eq!(
            MailHistory::SixMonths.cutoff_date_at(at),
            Some(chrono::NaiveDate::from_ymd_opt(2026, 2, 28).unwrap())
        );
        assert_eq!(MailHistory::All.cutoff_ms_at(at), None);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: i64,
    pub email: String,
    /// The owner's name, as the account's provider gave it when the account
    /// signed in with it.
    pub display_name: Option<String>,
    /// The name the user gave the account, such as "Work". Lists of accounts
    /// show it instead of the address; people it writes to never see it.
    #[serde(default)]
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub provider: Provider,
    pub auth_kind: AuthKind,
    pub mail_protocol: MailProtocol,
    pub sync_state: String,
    pub sync_error: Option<String>,
    /// When sync asks the server again, in milliseconds since the epoch,
    /// while the account waits because the server asked it to (#251).
    #[serde(default)]
    pub sync_retry_at: Option<i64>,
    /// Whether the provider currently permits creating a root mailbox.
    #[serde(default = "default_true")]
    pub can_create_top_level_mailbox: bool,
    /// The days a POP3 server keeps downloaded mail before removing it on
    /// its own, as it announced at the last sign-in (RFC 2449 EXPIRE). Zero
    /// removes it when the session ends. `None` when it keeps mail or hasn't
    /// said.
    #[serde(default)]
    pub server_keeps_mail_days: Option<u32>,
    /// When the last check that brought the Inbox up to date started, in
    /// milliseconds since the epoch: the account last checked for new mail
    /// then. `None` before its first complete check.
    #[serde(default)]
    pub caught_up_at: Option<i64>,
    /// Whether it's a shared mailbox (see [`AccountConfig::is_shared_mailbox`]).
    #[serde(default)]
    pub shared: bool,
    /// Whether no folder of it lets the user add, remove or star mail, as in
    /// a mailbox shared only to be read.
    #[serde(default)]
    pub read_only: bool,
}

impl Account {
    /// What lists of accounts call it: the name the user gave it, else the
    /// provider's name for its owner, else its address.
    pub fn label(&self) -> &str {
        account_label(
            self.name.as_deref(),
            self.display_name.as_deref(),
            &self.email,
        )
    }
}

/// The name of an account in lists of accounts: `name`, else
/// `display_name`, else `email`, skipping blank names.
pub fn account_label<'a>(
    name: Option<&'a str>,
    display_name: Option<&'a str>,
    email: &'a str,
) -> &'a str {
    [name, display_name]
        .into_iter()
        .flatten()
        .find(|name| !name.trim().is_empty())
        .unwrap_or(email)
}

/// A name the user typed for an account, as stored: on one line, without
/// surrounding spaces. Blank means no name.
pub fn clean_account_name(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

/// Mail kept in folders that exist only on this device. It belongs to
/// an account of protocol [`MailProtocol::Local`], which account lists leave
/// out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalMail {
    pub account_id: i64,
    pub messages: u64,
    pub bytes: u64,
}

/// Full account row including server config; internal to the native application.
#[derive(Debug, Clone)]
pub struct AccountConfig {
    /// 0 while an account is being set up, before it's saved.
    pub id: i64,
    pub email: String,
    pub display_name: Option<String>,
    /// See [`Account::name`].
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub provider: Provider,
    pub auth_kind: AuthKind,
    pub mail_protocol: MailProtocol,
    pub username: String,
    /// HTTPS origin used to discover `/.well-known/jmap`.
    pub jmap_url: String,
    /// Selected JMAP Mail account id advertised by the Session resource.
    pub jmap_account_id: Option<String>,
    /// The address of an Exchange account's web services, empty for other
    /// protocols.
    pub ews_url: String,
    /// Incoming mail server (IMAP). Unused by API protocols.
    pub incoming_host: String,
    pub incoming_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub settings: AccountSettings,
}

impl AccountConfig {
    /// The username the SMTP server is signed in with.
    pub fn smtp_username(&self) -> &str {
        self.settings
            .connection
            .smtp_username
            .as_deref()
            .unwrap_or(&self.username)
    }

    /// Whether this is a shared mailbox, which opens with the sign-in of the
    /// account it was added from: a Microsoft 365 one with its Outlook
    /// account's, a JMAP one with the password of the account whose JMAP
    /// Session shares it.
    pub fn is_shared_mailbox(&self) -> bool {
        self.shared_mailbox_owner().is_some()
    }

    /// Graph /me must refer to the owner of the mailbox on this account.
    pub fn can_sync_outlook_contacts(&self) -> bool {
        self.provider == Provider::Microsoft
            && self.auth_kind == AuthKind::Oauth2
            && matches!(self.mail_protocol, MailProtocol::Graph | MailProtocol::Imap)
            && !self.is_shared_mailbox()
    }

    /// The signed-in user's Entra organization. A shared mailbox does
    /// not have a directory or a delegated consent of its own.
    pub fn can_search_company_directory(&self) -> bool {
        self.can_sync_outlook_contacts() && !self.personal_microsoft_account()
    }

    /// Whether this is a personal Microsoft account, such as an Outlook.com
    /// one, rather than a work or school one: by the tenant it last signed in
    /// from, or else by its address.
    pub fn personal_microsoft_account(&self) -> bool {
        self.provider == Provider::Microsoft
            && match self.settings.microsoft_tenant.as_deref() {
                Some(tenant) => tenant.eq_ignore_ascii_case(PERSONAL_MICROSOFT_TENANT),
                None => personal_microsoft_address(&self.email),
            }
    }

    /// Whether shared mailboxes can be added from this account: a work or
    /// school Microsoft 365 account that signs in with Microsoft, or a JMAP
    /// account, whose Session may list mail accounts shared with it.
    /// Personal Microsoft accounts have none.
    pub fn opens_shared_mailboxes(&self) -> bool {
        if self.is_shared_mailbox() {
            return false;
        }
        self.opens_jmap_shared_mailboxes()
            || self.provider == Provider::Microsoft
                && self.auth_kind == AuthKind::Oauth2
                && matches!(self.mail_protocol, MailProtocol::Imap | MailProtocol::Graph)
                && !self.personal_microsoft_account()
    }

    /// Whether this is a JMAP account, which signs in with a password.
    fn opens_jmap_shared_mailboxes(&self) -> bool {
        self.provider == Provider::Generic
            && self.auth_kind == AuthKind::Password
            && self.mail_protocol == MailProtocol::Jmap
    }

    /// Whether this is a JMAP shared mailbox: a mail account another JMAP
    /// account's Session shares with it, opened with that account's password.
    pub fn jmap_shared_mailbox(&self) -> bool {
        self.mail_protocol == MailProtocol::Jmap && self.is_shared_mailbox()
    }

    /// For a shared mailbox, the address of the account whose sign-in opens
    /// it.
    pub fn shared_mailbox_owner(&self) -> Option<&str> {
        self.settings
            .connection
            .oauth_login_email
            .as_deref()
            .map(str::trim)
            .filter(|owner| !owner.is_empty())
    }

    /// Whether this is the account that `shared`, a shared mailbox, was added
    /// from, whose sign-in opens it: the Outlook account of a Microsoft 365
    /// one, or the JMAP account of a JMAP one.
    pub fn opens_shared_mailbox(&self, shared: &AccountConfig) -> bool {
        shared.shared_mailbox_owner().is_some_and(|owner| {
            let same_kind = if shared.mail_protocol == MailProtocol::Jmap {
                self.opens_jmap_shared_mailboxes()
            } else {
                self.provider == Provider::Microsoft
                    && self.mail_protocol == shared.mail_protocol
                    && self.auth_kind == AuthKind::Oauth2
            };
            same_kind
                && !self.is_shared_mailbox()
                && crate::accounts::same_mailbox(&self.email, owner)
        })
    }

    /// The username of an OAuth sign-in to the SMTP server. Microsoft 365
    /// takes a shared mailbox's mail from the user who signed in, with the
    /// shared address as the sender, and refuses the shared address itself.
    pub fn smtp_oauth_username(&self) -> &str {
        self.shared_mailbox_owner().unwrap_or(&self.username)
    }

    /// Whether the app files a copy in the Sent folder after sending through
    /// SMTP, as [`SentCopyPolicy`] says. Microsoft 365 files its own copy in
    /// the Sent Items of the user who signed in, so a shared mailbox's Sent
    /// folder gets one only from the app.
    pub fn appends_sent_copies(&self) -> bool {
        match self.settings.sent_copy_policy {
            SentCopyPolicy::Auto if self.is_shared_mailbox() => true,
            policy => policy.should_append(self.provider),
        }
    }

    /// Whether the account sends mail. API accounts send through their API,
    /// but for the JMAP shared mailboxes the server doesn't let the user send
    /// from, and IMAP and POP3 accounts through an SMTP server unless they
    /// only receive (#252).
    pub fn sends_mail(&self) -> bool {
        match self.mail_protocol {
            MailProtocol::Imap | MailProtocol::Pop3 => !self.smtp_host.is_empty(),
            MailProtocol::Jmap => !self.settings.receives_only,
            MailProtocol::Gmail | MailProtocol::Exchange | MailProtocol::Graph => true,
            MailProtocol::Local => false,
        }
    }

    /// Whether an invitation in the account's mail can be answered without
    /// its calendar server: by mail, or in the user's own calendar alone when
    /// the account only receives mail (#252). An answer in the name of
    /// someone whose mailbox the user can't send from would reach no one.
    pub fn answers_alone(&self) -> bool {
        self.sends_mail() || !self.jmap_shared_mailbox()
    }

    /// Whether drafts written here are saved on the account's server too.
    /// Those of an account that protects its mail stay on this device until
    /// they are sent, so that none goes up in plain text.
    pub fn uploads_drafts(&self) -> bool {
        match self.mail_protocol {
            MailProtocol::Gmail | MailProtocol::Jmap => !self.settings.security.enabled(),
            MailProtocol::Imap
            | MailProtocol::Pop3
            | MailProtocol::Local
            | MailProtocol::Exchange
            | MailProtocol::Graph => false,
        }
    }

    /// Whose proxy settings the account's connections follow: its own once
    /// it's saved, the app's while it's being set up.
    pub fn proxy_owner(&self) -> crate::net::proxy::Owner {
        if self.id > 0 {
            crate::net::proxy::Owner::Account(self.id)
        } else {
            crate::net::proxy::Owner::App
        }
    }
}

/// Portable account connection metadata used by backup/restore. Credentials,
/// cached mail, and local database ids are intentionally not represented.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PortableAccountConfig {
    pub email: String,
    pub display_name: Option<String>,
    /// See [`Account::name`].
    #[serde(default)]
    pub name: Option<String>,
    pub provider: Provider,
    pub auth_kind: AuthKind,
    pub mail_protocol: MailProtocol,
    pub username: String,
    #[serde(default)]
    pub jmap_url: String,
    /// The shared account a JMAP shared mailbox opens in its owner's JMAP
    /// Session. Other accounts leave it out: they find their own account
    /// when they first connect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jmap_account_id: Option<String>,
    #[serde(default)]
    pub ews_url: String,
    pub incoming_host: String,
    pub incoming_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub settings: AccountSettings,
}

impl From<&AccountConfig> for PortableAccountConfig {
    fn from(config: &AccountConfig) -> Self {
        Self {
            email: config.email.clone(),
            display_name: config.display_name.clone(),
            name: config.name.clone(),
            provider: config.provider,
            auth_kind: config.auth_kind,
            mail_protocol: config.mail_protocol,
            username: config.username.clone(),
            jmap_url: config.jmap_url.clone(),
            jmap_account_id: config
                .jmap_shared_mailbox()
                .then(|| config.jmap_account_id.clone())
                .flatten(),
            ews_url: config.ews_url.clone(),
            incoming_host: config.incoming_host.clone(),
            incoming_port: config.incoming_port,
            smtp_host: config.smtp_host.clone(),
            smtp_port: config.smtp_port,
            settings: {
                let mut settings = config.settings.clone();
                settings.company_directory = false;
                settings.archive_refused = None;
                // A proxy belongs to the network a device is on, so an
                // account moving to another device leaves its own behind.
                settings.connection.proxy = crate::net::proxy::AccountProxy::App;
                settings
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

/// A provider-authorized address that may appear in an outgoing From header.
/// Provider discovery is deliberately separate from the authenticated account
/// identity: aliases must never replace the login/synchronization address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SenderIdentity {
    pub account_id: i64,
    pub email: String,
    pub display_name: Option<String>,
    pub reply_to_email: Option<String>,
    pub is_primary: bool,
    pub is_provider_default: bool,
    /// Gmail uses `accepted` / `pending`; provider-neutral primary identities
    /// are recorded as `accepted` as well.
    pub verification_status: String,
    pub last_synced_at: i64,
    pub source: SenderIdentitySource,
    /// Outcome of the most recent submission from this address.
    pub delivery_status: SenderDeliveryStatus,
    /// Server reply that rejected the most recent submission, if any.
    pub delivery_error: Option<String>,
    /// The Bcc the provider keeps for this identity, which RFC 8621 §6 asks
    /// clients to add to the mail they write from it (#252).
    #[serde(default)]
    pub bcc: Vec<Address>,
}

/// Addresses a message gets copies to unless its writer removes them: those
/// the Cc and Bcc of mail written from an account or sender identity start
/// with (#252).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutomaticCopies {
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default)]
    pub bcc: Vec<Address>,
}

impl AutomaticCopies {
    /// Addresses each list takes at most.
    pub const MAX_ADDRESSES: usize = 50;

    pub fn is_empty(&self) -> bool {
        self.cc.is_empty() && self.bcc.is_empty()
    }

    /// These and then `more`, each address once: an address in Cc gets no
    /// copy in Bcc too.
    pub fn and(mut self, more: &Self) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut keep = |address: &Address| seen.insert(address.email.trim().to_lowercase());
        let cc = self.cc.into_iter().chain(more.cc.iter().cloned());
        self.cc = cc.filter(|address| keep(address)).collect();
        let bcc = self.bcc.into_iter().chain(more.bcc.iter().cloned());
        self.bcc = bcc.filter(|address| keep(address)).collect();
        self
    }
}

/// Where a sender identity came from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum SenderIdentitySource {
    /// Mirrors the authenticated address or an authoritative provider
    /// endpoint (Gmail SendAs, JMAP Identity/get). Refreshes replace it.
    #[default]
    Provider,
    /// Declared by the user for a server that cannot list its permitted From
    /// addresses (plain SMTP, Microsoft). Refreshes keep it.
    Manual,
}

impl SenderIdentitySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Manual => "manual",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "manual" => Self::Manual,
            _ => Self::Provider,
        }
    }
}

/// What the last real submission taught us about an address. SMTP has no
/// standard query for permitted senders, so this is the only evidence for
/// manual identities.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum SenderDeliveryStatus {
    #[default]
    Unknown,
    Confirmed,
    Rejected,
}

impl SenderDeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "confirmed" => Self::Confirmed,
            "rejected" => Self::Rejected,
            _ => Self::Unknown,
        }
    }
}

impl SenderIdentity {
    pub fn is_verified(&self) -> bool {
        self.is_primary || self.verification_status == "accepted"
    }

    /// RFC 8621 §6: an identity whose local part is exactly `*` permits any
    /// address at its domain. It is an authorization, not a sendable address.
    pub fn is_wildcard(&self) -> bool {
        self.email
            .split_once('@')
            .is_some_and(|(local, _)| local == "*")
    }

    /// Whether the identity can be offered as a concrete From address.
    pub fn is_selectable(&self) -> bool {
        self.is_verified() && !self.is_wildcard()
    }

    /// Whether this identity authorizes `email` as a From address, either
    /// exactly or through a wildcard domain.
    pub fn authorizes(&self, email: &str) -> bool {
        let email = email.trim();
        if self.email.eq_ignore_ascii_case(email) {
            return !self.is_wildcard();
        }
        let (Some((local, domain)), Some((candidate_local, candidate_domain))) =
            (self.email.rsplit_once('@'), email.rsplit_once('@'))
        else {
            return false;
        };
        local == "*"
            && !candidate_local.is_empty()
            && candidate_local != "*"
            && domain.eq_ignore_ascii_case(candidate_domain)
    }

    pub fn address(&self) -> Address {
        Address {
            name: self.display_name.clone(),
            email: self.email.clone(),
        }
    }

    pub fn reply_to(&self) -> Option<Address> {
        self.reply_to_email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty() && !email.eq_ignore_ascii_case(&self.email))
            .map(|email| Address {
                name: None,
                email: email.to_owned(),
            })
    }
}

/// A contact matched by search suggestions, with its interaction affinity
/// (send_count*3 + recv_count) so the UI can show how well-known it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactSuggestion {
    pub name: Option<String>,
    pub email: String,
    pub interactions: i64,
}

/// One email address or phone number of a saved contact. `key` is the
/// property's position in the vCard revision the record was read from, so an
/// edit can replace exactly that property; values added in the editor have an
/// empty key.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContactValue {
    pub key: String,
    pub value: String,
    pub label: String,
    /// 1 is most preferred. 100 means no stated preference.
    pub preference: u8,
}

impl ContactValue {
    pub const NO_PREFERENCE: u8 = 100;
}

/// Where a saved contact stands relative to its address book.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ContactSync {
    /// Stored only on this device.
    #[default]
    Local,
    /// Stored only on this device because its address book was removed
    /// before local changes reached the server.
    Detached,
    Synced,
    /// Saved locally and waiting to upload.
    Pending,
    /// The server changed the contact while a local change was pending. Both
    /// versions are kept until the user chooses one.
    Conflict,
    /// The address book no longer exists on the server.
    Unavailable,
    /// The server rejected or could not provide this contact.
    Failed(String),
}

/// The parts of a contact's name, each as one text. Address books keep them
/// apart from the full name, `ContactRecord::name`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContactName {
    pub prefix: String,
    pub given: String,
    pub middle: String,
    pub surname: String,
    /// Only of a card that keeps it apart from the surname (RFC 9554
    /// section 2.2).
    pub second_surname: String,
    pub suffix: String,
}

impl ContactName {
    /// `changes` between names that differ in every part.
    pub const ALL_CHANGES: u8 = 0b1_1111;

    pub fn is_empty(&self) -> bool {
        self.parts().iter().all(|part| part.trim().is_empty())
    }

    /// The parts that differ, one bit for each that Outlook keeps: prefix,
    /// given, middle, surnames and suffix.
    pub fn changes(&self, other: &Self) -> u8 {
        [
            self.prefix != other.prefix,
            self.given != other.given,
            self.middle != other.middle,
            self.surname != other.surname || self.second_surname != other.second_surname,
            self.suffix != other.suffix,
        ]
        .into_iter()
        .enumerate()
        .map(|(bit, changed)| u8::from(changed) << bit)
        .sum()
    }

    pub fn trimmed(&self) -> Self {
        let [prefix, given, middle, surname, second_surname, suffix] =
            self.parts().map(|part| part.trim().to_owned());
        Self {
            prefix,
            given,
            middle,
            surname,
            second_surname,
            suffix,
        }
    }

    fn parts(&self) -> [&String; 6] {
        [
            &self.prefix,
            &self.given,
            &self.middle,
            &self.surname,
            &self.second_surname,
            &self.suffix,
        ]
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContactDetails {
    /// Changes whenever the stored contact changes. Saving or resolving a
    /// conflict from an older revision is rejected.
    pub revision: i64,
    pub emails: Vec<ContactValue>,
    pub phones: Vec<ContactValue>,
    /// None when they weren't read, as in lists. Saving then keeps the ones
    /// the contact has.
    #[serde(default)]
    pub name_parts: Option<ContactName>,
    /// Address book name and account, or None for a contact stored only on
    /// this device.
    pub source: Option<String>,
    pub read_only: bool,
    pub sync: ContactSync,
    pub photo_hash: Option<String>,
}

/// A complete address-book entry. Mail sync owns the interaction metadata;
/// the remaining fields can be edited directly from the contacts workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContactRecord {
    #[serde(default)]
    pub details: ContactDetails,
    /// Positive for saved contacts. A mail-derived suggestion uses the
    /// negated id of its mail history row, and 0 is a contact not yet saved.
    pub id: i64,
    pub name: String,
    /// Most preferred entry of `details.emails`, shown in lists. Saving reads
    /// the value lists, not this field.
    pub email: String,
    /// Most preferred entry of `details.phones`, shown in lists.
    pub phone: String,
    pub company: String,
    pub job_title: String,
    pub website: String,
    pub birthday: String,
    pub postal_address: String,
    pub notes: String,
    pub tags: String,
    pub is_favorite: bool,
    pub interactions: i64,
    pub last_interacted: Option<i64>,
    /// Accounts that discovered this contact through sent or received mail.
    #[serde(default)]
    pub account_ids: Vec<i64>,
    /// True for a saved address-book entry, whether managed locally or backed
    /// by CardDAV. False identifies a mail-derived suggestion.
    #[serde(default)]
    pub is_managed: bool,
}

impl ContactRecord {
    /// Derive `email` and `phone` from the value lists. Ties keep the order
    /// the values appear in.
    pub fn refresh_primary_values(&mut self) {
        let primary = |values: &[ContactValue]| {
            values
                .iter()
                .min_by_key(|value| value.preference)
                .map(|value| value.value.trim().to_owned())
                .unwrap_or_default()
        };
        self.email = primary(&self.details.emails).to_lowercase();
        self.phone = primary(&self.details.phones);
    }

    /// Whether an address or a number stands in for the name.
    pub fn has_stand_in_name(&self) -> bool {
        let details = &self.details;
        details
            .name_parts
            .as_ref()
            .is_none_or(ContactName::is_empty)
            && details
                .emails
                .iter()
                .chain(&details.phones)
                .map(|value| &value.value)
                .chain([&self.email, &self.phone])
                .any(|value| *value == self.name)
    }

    /// Leave the name empty when an address or a number stands in for one.
    pub fn clear_stand_in_name(&mut self) {
        if self.has_stand_in_name() {
            self.name.clear();
        }
    }
}

/// One bounded page for the contacts workspace. Counts are scalar metadata;
/// `records` never contains more than the requested page size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRecordCursor {
    pub is_favorite: bool,
    pub sort_name: String,
    pub email: String,
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRecordPage {
    pub records: Vec<ContactRecord>,
    pub next_cursor: Option<ContactRecordCursor>,
    /// Saved/manual and CardDAV-backed address-book entries.
    pub total_count: usize,
    pub favorite_count: usize,
    /// Mail-derived people that have not been promoted to the address book.
    pub suggestion_count: usize,
    pub account_counts: Vec<(i64, usize)>,
}

/// A CardDAV address-book collection discovered for one mail account.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AddressBook {
    pub id: i64,
    pub account_id: i64,
    pub url: String,
    pub display_name: Option<String>,
    pub read_only: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub last_synced_at: Option<i64>,
}

/// The provider behind an account’s address books.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CardDavKind {
    /// Any CardDAV server, with a username and an app password.
    Generic,
    /// Google Contacts, with the Gmail account's own OAuth tokens.
    Google,
    /// Personal Outlook contacts over Microsoft Graph.
    Microsoft,
}

impl CardDavKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Google => "google",
            Self::Microsoft => "microsoft",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "generic" => Some(Self::Generic),
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            _ => None,
        }
    }
}

/// Per-account CardDAV connection shown by account settings.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CardDavConnection {
    pub account_id: i64,
    pub kind: CardDavKind,
    pub base_url: String,
    pub username: String,
    pub enabled: bool,
    pub last_error: Option<String>,
}

/// The contacts a JMAP account's server offers (RFC 9610), as this device
/// syncs them.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JmapContacts {
    pub account_id: i64,
    /// Whether they sync on this device.
    pub enabled: bool,
    /// Why their last sync failed.
    pub last_error: Option<String>,
}

/// The address books of a JMAP account's contacts as its server has them
/// (RFC 9610 section 2), for the user to manage.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JmapAddressBooks {
    /// Whether the user may create address books there.
    pub may_create: bool,
    /// Whether the server has a default address book, which the user can
    /// choose. One that predates `isDefault` lists none.
    pub has_default: bool,
    /// By their `sortOrder`, then by name.
    pub books: Vec<JmapAddressBook>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JmapAddressBook {
    /// The server's id of it.
    pub id: String,
    pub name: String,
    /// Where new contacts go.
    pub is_default: bool,
    /// Its contacts show on this device. Those only in address books the
    /// user doesn't subscribe to stay on the server.
    pub is_subscribed: bool,
    /// The user may add, change and remove its contacts.
    pub may_write: bool,
    /// The user may delete it.
    pub may_delete: bool,
    /// Others have access to it (RFC 9670), such as whoever a shared mailbox
    /// belongs to.
    pub shared: bool,
}

/// A change to a JMAP account's address books on its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressBookChange {
    Create {
        name: String,
    },
    Rename {
        id: String,
        name: String,
    },
    /// Its contacts show on this device, or stay on the server.
    Subscribe {
        id: String,
        subscribed: bool,
    },
    /// New contacts go to it.
    MakeDefault {
        id: String,
    },
    /// Deletes it, with its contacts that are in no other address book.
    Delete {
        id: String,
    },
}

/// The calendars of a JMAP account as its server has them
/// (draft-ietf-jmap-calendars section 4), for the user to manage.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JmapCalendars {
    /// Whether the user may create calendars there.
    pub may_create: bool,
    /// Whether the server has a default calendar, which the user can
    /// choose.
    pub has_default: bool,
    /// By their `sortOrder`, then by name.
    pub calendars: Vec<JmapCalendar>,
    /// Those that others share with the user, whose mailboxes aren't open
    /// here, by their owners' names.
    pub others: Vec<SharedCalendars>,
}

/// The calendars that someone shares with the user of a JMAP account.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedCalendars {
    /// The account on the server that holds them. A calendar's id is one of
    /// that account's, and those of two accounts may be the same.
    pub remote_account_id: String,
    pub owner: CalendarOwner,
    /// As [`JmapCalendars::calendars`].
    pub calendars: Vec<JmapCalendar>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JmapCalendar {
    /// The server's id of it.
    pub id: String,
    pub name: String,
    /// The color it shows in on this device while it syncs here, else the
    /// server's, as `#rrggbb`. None while it has none.
    pub color: Option<String>,
    /// The calendar on this device, while it syncs here.
    pub calendar_id: Option<i64>,
    /// Where new events go on this device.
    pub is_default: bool,
    /// Its events sync to this device. Those only in calendars the user
    /// doesn't subscribe to stay on the server.
    pub is_subscribed: bool,
    /// The user may add and change its events.
    pub may_write: bool,
    /// The user may delete it.
    pub may_delete: bool,
    /// Others have access to it, such as whoever a shared mailbox belongs
    /// to, or whoever shares it with the user.
    pub shared: bool,
}

/// A change to a JMAP account's calendars on its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarChange {
    Create {
        name: String,
    },
    Rename {
        id: String,
        name: String,
    },
    /// The color it shows in, as `#rrggbb`.
    Recolor {
        id: String,
        color: String,
    },
    /// Its events sync to this device, or stay on the server.
    Subscribe {
        id: String,
        subscribed: bool,
    },
    /// New events go to it.
    MakeDefault {
        id: String,
    },
    /// Deletes it, with its events that are in no other calendar.
    Delete {
        id: String,
    },
}

impl CalendarChange {
    /// The calendar it changes, by its id on the server. None for a new one.
    pub fn calendar(&self) -> Option<&str> {
        match self {
            Self::Create { .. } => None,
            Self::Rename { id, .. }
            | Self::Recolor { id, .. }
            | Self::Subscribe { id, .. }
            | Self::MakeDefault { id }
            | Self::Delete { id } => Some(id),
        }
    }
}

/// Why a contacts file can't be imported at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContactFileProblem {
    /// Larger than [`crate::carddav::import::MAX_FILE_BYTES`].
    TooLarge,
    /// More cards than [`crate::carddav::import::MAX_CARDS`].
    TooManyContacts,
}

/// What importing a contacts file would do, or why it can't.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContactImportPreview {
    /// Contacts not saved yet.
    pub new: usize,
    /// Contacts already saved, with the same UID or an email address in
    /// common, or repeated in the file.
    pub duplicates: usize,
    /// Cards with nothing to call the contact by, or that are malformed.
    pub unreadable: usize,
    pub problem: Option<ContactFileProblem>,
}

/// What importing a calendar file would do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventImportPreview {
    /// Events the file has.
    pub events: usize,
    /// Events that can't be read (see `calendar::collection`).
    pub unreadable: usize,
    /// Events that can't go to an Outlook calendar and stay on this device.
    pub not_in_outlook: usize,
    /// The file is larger than [`crate::calendar_files::MAX_FILE_BYTES`].
    pub too_large: bool,
}

/// What an import of events did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventImport {
    /// The events that are new here.
    pub added: Vec<i64>,
    pub unreadable: usize,
}

/// What importing does with a contact that is already saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportedDuplicates {
    /// Keep the saved contact as it is.
    Skip,
    /// Add to the saved contact what it doesn't have yet: new addresses and
    /// numbers, and fields it leaves empty.
    Merge,
    /// Save the imported card as another contact.
    Add,
}

/// What importing a contacts file did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContactImportOutcome {
    pub added: usize,
    pub merged: usize,
    /// Duplicates left as they were, and saved contacts that can't change,
    /// such as those of a read-only address book.
    pub skipped: usize,
    pub unreadable: usize,
}

// Deliberately no `Debug`: it would print the CardDAV app password.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectCardDavArgs {
    pub account_id: i64,
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    Inbox,
    Starred,
    Snoozed,
    Sent,
    /// Drafts waiting to be sent at a time the user chose.
    Scheduled,
    Drafts,
    Done,
    Trash,
    Spam,
    All,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    pub id: i64,
    /// The `mid:` link to its newest message that isn't a draft
    /// ([`crate::mid_url`]), if that has a Message-ID.
    pub link: Option<String>,
    pub account_id: i64,
    /// `None` for local mail, which has no address.
    pub account_email: Option<String>,
    /// Verified addresses owned by this account, including send-as aliases.
    pub account_addresses: Vec<String>,
    pub subject: String,
    pub snippet: String,
    pub participants: Vec<Address>,
    /// Whom the newest message went to, or a draft is for. Empty once someone
    /// else has written in the conversation, whom `participants` names.
    pub sent_to: Vec<Address>,
    pub last_message_at: i64,
    pub message_count: i64,
    pub unread_count: i64,
    pub is_starred: bool,
    pub has_attachments: bool,
    pub has_replied: bool,
    /// A message of the conversation was sent with high importance.
    pub high_importance: bool,
    pub snoozed_until: Option<i64>,
    /// When the user asked to be reminded unless someone replies.
    pub reply_reminder_at: Option<i64>,
    /// That time came with no reply: the conversation waits for one.
    pub reply_reminder_due: bool,
    /// Ids of labels present on any message in the thread.
    pub labels: Vec<i64>,
    /// The one-time code the newest message asks its reader to enter.
    pub verification_code: Option<String>,
    /// The thread's first file, from its newest message that has one.
    /// Inline images are not files.
    pub first_attachment: Option<AttachmentMeta>,
    /// How many files the thread holds.
    pub attachment_total: i64,
    pub rights: RowRights,
    pub in_trash: InTrash,
    pub archivable: Archivable,
    /// Some of its mail is in Spam or from a blocked sender.
    pub unwanted: bool,
    /// How many of its messages each kind of list is about.
    #[serde(skip)]
    pub listed: ShownCounts,
}

impl ThreadSummary {
    /// How many messages the conversation has in a list about `mail`, or in
    /// all where none of them is of that.
    pub fn message_count_in(&self, mail: ShownMail) -> i64 {
        match self.listed.0[mail as usize] {
            0 => self.message_count,
            count => count,
        }
    }
}

/// Which messages of a conversation a list is about: in Trash and the folders
/// inside it those in Trash, in Spam alike, and everywhere else those in
/// neither.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShownMail {
    #[default]
    Kept,
    Trash,
    Spam,
}

/// How many messages are of each [`ShownMail`], in its order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShownCounts(pub [i64; 3]);

/// What the user may do with the mail of a list row, as the folders it is in
/// and those it would go to say (see [`MailRights`]). A conversation allows
/// what any of its messages does, and the others stay as they are then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowRights {
    pub archive: bool,
    pub spam: bool,
    pub trash: bool,
    /// Take it out of a folder it is in: move it to another, or delete it for
    /// good.
    pub remove: bool,
    pub mark_read: bool,
    /// Star it, and change the labels its server keeps.
    pub set_keywords: bool,
    /// Edit a draft, which a shared mailbox the user can't send from only
    /// shows.
    pub edit_drafts: bool,
    /// All of it, but for drafts in Trash, is drafts in Drafts. Nobody sent
    /// those, so they go neither to Archive nor to Spam, whatever the folders
    /// allow.
    #[serde(default)]
    pub unsent: bool,
}

impl RowRights {
    pub const ALL: Self = Self {
        archive: true,
        spam: true,
        trash: true,
        remove: true,
        mark_read: true,
        set_keywords: true,
        edit_drafts: true,
        unsent: false,
    };

    /// Those of drafts in Drafts. A folder is a label in Gmail, and a draft
    /// there has no other than Drafts (Gmail API, "Create and send drafts").
    pub fn for_drafts(self, uses_labels: bool) -> Self {
        Self {
            archive: false,
            spam: false,
            remove: self.remove && !uses_labels,
            unsent: true,
            ..self
        }
    }
}

impl Default for RowRights {
    fn default() -> Self {
        Self::ALL
    }
}

/// How much of a list row's mail is in Trash. A conversation can have some of
/// its messages there and the others elsewhere, and so can a JMAP message,
/// which can be in several folders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InTrash {
    #[default]
    None,
    Part,
    /// Moving it to Trash would change nothing.
    All,
}

/// What a list row has to archive. Mail in Trash, Spam, Sent or Archive is
/// nothing of that, nor is a Gmail message without the Inbox label, which is
/// archived already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Archivable {
    #[default]
    None,
    /// Mail in folders of the user's own, which are below none for Trash, Spam,
    /// Sent or Archive, or, for a row that is one message, a draft.
    Elsewhere,
    /// Mail in the Inbox.
    Inbox,
    /// It is kept on this device, where no archive is.
    Never,
}

/// The mail Archive takes from a conversation: that of the list it was chosen
/// in. The rest of the conversation stays where it is. A message chosen on
/// its own goes from the Inbox with any of these, and from Drafts unless it is
/// a draft.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArchiveFrom {
    #[default]
    Inbox,
    /// A folder of the user's own.
    Folder(i64),
    /// From a list of no folder, such as a search: its mail in the Inbox or,
    /// without any there, in folders of the user's own.
    Wherever,
}

/// Whether mail lists show conversations or each message on its own, like
/// JMAP's `Email/query` with and without `collapseThreads`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailGrouping {
    #[default]
    Conversations,
    Messages,
}

/// One message as a mail-list row, for lists that do not group messages into
/// conversations. Snooze and tab routing belong to the message's conversation.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSummary {
    pub id: i64,
    /// The `mid:` link to it ([`crate::mid_url`]). None for a draft, and for a
    /// message without a Message-ID.
    pub link: Option<String>,
    pub thread_id: i64,
    pub account_id: i64,
    /// `None` for local mail, which has no address.
    pub account_email: Option<String>,
    pub subject: String,
    pub snippet: String,
    pub from: Address,
    pub to: Vec<Address>,
    /// Whom a message the account sent went to, or a draft is for: its To,
    /// else its Cc, else its Bcc, without the account's own addresses. Empty
    /// for mail from someone else and for mail to oneself.
    pub sent_to: Vec<Address>,
    pub date: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub is_draft: bool,
    pub is_outgoing: bool,
    pub has_attachments: bool,
    /// A sent reply refers to this message.
    pub has_replied: bool,
    /// The message was sent with high importance.
    pub high_importance: bool,
    /// When the message's conversation is snoozed until.
    pub snoozed_until: Option<i64>,
    /// When the user asked to be reminded unless someone replies.
    pub reply_reminder_at: Option<i64>,
    /// That time came with no reply: the conversation waits for one.
    pub reply_reminder_due: bool,
    pub labels: Vec<i64>,
    pub verification_code: Option<String>,
    /// The message's first file. Inline images are not files.
    pub first_attachment: Option<AttachmentMeta>,
    pub attachment_total: i64,
    pub rights: RowRights,
    pub in_trash: InTrash,
    pub archivable: Archivable,
    /// Some of its mail is in Spam or from a blocked sender.
    pub unwanted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Label {
    pub id: i64,
    pub name: String,
    /// Hex swatch shown on chips, e.g. "#6b7280".
    pub color: String,
    /// IMAP keyword atom this label maps to on the server.
    pub keyword: String,
    pub position: i64,
    /// Owning account for a provider/account label. `None` means this is a
    /// local global label or an automatic category.
    #[serde(default)]
    pub owner_account_id: Option<i64>,
    /// System auto-category (Marketing/News/Social/Pitch): classified locally
    /// at sync time, never pushed to IMAP, not deletable.
    #[serde(default)]
    pub is_auto: bool,
    /// How a Gmail label shows in the sidebar, as Gmail's own label list
    /// shows it (#253). Every other label shows.
    #[serde(default)]
    pub list_visibility: LabelListVisibility,
}

/// A row kept at the top of the sidebar: a folder, or a Gmail label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Favorite {
    Folder(i64),
    Label(i64),
}

/// Gmail's "Show in label list" choice for a label, its `labelListVisibility`
/// (#253): a label that doesn't show sits under More, as in Gmail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelListVisibility {
    /// `labelShow`, which a label Gmail sends without a choice has too.
    #[default]
    Show,
    /// `labelShowIfUnread`: it shows while it has unread mail.
    ShowIfUnread,
    /// `labelHide`.
    Hide,
}

impl LabelListVisibility {
    /// The value Gmail's API names it by.
    pub const fn as_gmail(self) -> &'static str {
        match self {
            Self::Show => "labelShow",
            Self::ShowIfUnread => "labelShowIfUnread",
            Self::Hide => "labelHide",
        }
    }

    /// The choice Gmail's API names `value`, and a label shown for one it
    /// doesn't name.
    pub fn from_gmail(value: Option<&str>) -> Self {
        match value {
            Some("labelShowIfUnread") => Self::ShowIfUnread,
            Some("labelHide") => Self::Hide,
            _ => Self::Show,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentMeta {
    /// The `id` of the `attachments` row. A file that the composer attached
    /// to a draft has the negative `id` of its `draft_attachments` row.
    pub id: i64,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<i64>,
    pub is_inline: bool,
    /// The message's body shows it, through a `cid:` link or in the local
    /// copy of a sent message as a `data:` address, so it isn't listed with
    /// the files. A body loaded with its images drawn in says
    /// exactly; until the body is here, the part's headers do
    /// ([`crate::mime::is_file_part`]).
    pub in_body: bool,
    /// A winmail.dat or an Outlook message file not read yet (#257): once
    /// it's downloaded, what it holds shows in its place
    /// ([`crate::Core::get_attachment`]).
    pub holds_files: bool,
    /// A file of a message that is one of the files, listed with them: it
    /// goes where that message goes, so a forward carries it only inside
    /// that message (#257).
    pub inside_message: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageDetail {
    pub id: i64,
    /// As in [`MessageSummary`].
    pub link: Option<String>,
    pub thread_id: i64,
    pub account_id: i64,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    /// Where the author asks replies to go (RFC 5322 section 3.6.2), in
    /// place of `from`. Empty when the message names none, and for mail
    /// stored before Reply-To was kept, unless the original read for a reply
    /// names it.
    pub reply_to: Vec<Address>,
    pub subject: String,
    pub date: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub is_draft: bool,
    pub is_outgoing: bool,
    pub snippet: String,
    pub body_state: String,
    /// Why the body the reader asked for couldn't be downloaded, while it
    /// isn't stored (#1116).
    pub body_failure: Option<crate::sync::body_failures::BodyFailure>,
    pub text_body: Option<String>,
    pub html_body: Option<String>,
    /// Local-only note appended by an AI automation. It is displayed after the
    /// immutable received body and is never written back to the IMAP message.
    pub automation_note: Option<String>,
    pub attachments: Vec<AttachmentMeta>,
    pub list_unsubscribe: Option<String>,
    /// Raw List-Unsubscribe-Post header; "List-Unsubscribe=One-Click" marks the
    /// HTTPS URI in `list_unsubscribe` as an RFC 8058 one-click endpoint.
    pub list_unsubscribe_post: Option<String>,
    /// The address that takes mail for the mailing list the message came from.
    pub list_post: Option<String>,
    /// Transmitting party (Sender:, Return-Path or DKIM d=) when its domain
    /// doesn't align with `from` - mailing lists, ESPs, spoofed From:.
    /// Email address or bare domain; the UI shows it as "via <domain>".
    pub via: Option<String>,
    /// Strongest trusted sender-authentication result available to the UI.
    pub sender_verification: SenderVerification,
    /// Delivery state for a local draft that has been queued to send:
    /// `"queued"` while its send is still in flight, `"retrying"` once an
    /// attempt errored and another follows by itself (e.g. the account needs
    /// re-authentication), and `"failed"` when none does (e.g. SMTP rejected
    /// it). `None` for received mail and for drafts never sent. Lets the
    /// UI keep a failed send visible with an error instead of it silently
    /// reverting to a plain draft. `"uncertain"` when it may have gone out,
    /// the mail server never having confirmed it.
    pub send_state: Option<String>,
    /// The last delivery error when `send_state` is `"retrying"` or `"failed"`.
    pub send_error: Option<String>,
    /// It is in its account's spam folder, as a folder or a label.
    pub in_spam: bool,
    /// Its home folder is its account's drafts folder. A draft in Trash is not in
    /// it, though Gmail keeps the label on it.
    pub in_drafts: bool,
    /// Its account is a shared mailbox, whose mail blocking a sender leaves
    /// alone, as others use it too.
    pub in_shared_mailbox: bool,
    /// Its sender is blocked: their mail goes to Spam.
    pub sender_blocked: bool,
    /// The read receipt it asks for, when one may be sent and nothing has
    /// answered it yet.
    pub receipt_request: Option<ReceiptRequest>,
    /// For a message one sent, the read receipts that came back for it,
    /// earliest first.
    pub returned_receipts: Vec<ReturnedReceipt>,
    /// For a message one sent, the recipients that the server refused.
    pub refused_recipients: Vec<RefusedRecipient>,
    /// Its body shows messages it carries below its own text, such as a
    /// forward sent as an attachment or the messages of a digest (#455,
    /// #257). Their senders wrote those, not its own.
    pub shows_messages_inside: bool,
    /// What can be done about the encoding of its text (#883).
    pub text_repair: TextRepair,
}

/// What a message's menu offers for the encoding of its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TextRepair {
    /// Nothing: its text can't be read another way.
    #[default]
    None,
    /// To repair it.
    Offered,
    /// To take the repair back.
    Repaired,
}

/// A read receipt a received message asks for (RFC 8098), which this client
/// may send. Mail in Spam, drafts, sent and automated mail, and requests that
/// go back to the account's own addresses, ask for none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptRequest {
    /// Where the receipt would go.
    pub to: Vec<Address>,
    /// It may only go with the user's agreement: RFC 8098 section 2.1 wants
    /// it for this request, or the receiving server didn't authenticate the
    /// sender (section 6.1).
    pub needs_confirmation: bool,
}

/// What a read receipt that came back says happened to the message (RFC 8098
/// section 3.2.6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Disposition {
    /// Shown to someone reading the recipient's mailbox, which doesn't mean
    /// it was read or understood.
    Displayed,
    /// Deleted, seen or not.
    Deleted,
    /// Printed, faxed or forwarded without being shown.
    Dispatched,
    /// Handled by rules or a server without being shown.
    Processed,
}

impl Disposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Displayed => "displayed",
            Self::Deleted => "deleted",
            Self::Dispatched => "dispatched",
            Self::Processed => "processed",
        }
    }

    /// A disposition type, in any case. The types RFC 3798 also had,
    /// "denied" and "failed", say nothing happened to the message.
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Displayed,
            Self::Deleted,
            Self::Dispatched,
            Self::Processed,
        ]
        .into_iter()
        .find(|disposition| value.eq_ignore_ascii_case(disposition.as_str()))
    }
}

/// A read receipt that came back for a message one sent: whom it's from and
/// what it says happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnedReceipt {
    /// The recipient, named as the message addressed them where it did.
    pub recipient: Address,
    pub disposition: Disposition,
    /// When the receipt was written, in milliseconds since the Unix epoch.
    pub reported_at: i64,
}

/// A recipient that the mail server refused, though it took the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefusedRecipient {
    pub email: String,
    /// The server's words.
    pub reason: String,
}

/// A message that went out, or waits to, without some of its recipients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartlyRefused {
    pub message_id: i64,
    pub recipients: Vec<RefusedRecipient>,
}

/// The recipients that the server refused, in the fields of the message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefusedAsAddressed {
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
}

/// How a read receipt request is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptAnswer {
    /// Send it: the user agreed to this one, or Settings says to always
    /// send and the request needs no confirmation.
    Send { user_agreed: bool },
    /// Don't send one, and don't ask again.
    Decline,
}

/// Automatic replies an account's server sends while the user is away
/// (#239), such as Gmail's vacation responder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoReply {
    pub enabled: bool,
    pub subject: String,
    pub text: String,
    /// When replies start and end, in milliseconds since the epoch. Mail
    /// that arrives before or after gets none.
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    /// Only senders in the user's contacts get a reply.
    pub contacts_only: bool,
    /// Only senders of the account's own domain get a reply, which Google
    /// Workspace offers.
    pub domain_only: bool,
}

impl AutoReply {
    /// Whether replies go out at `now`, or will once their first day comes.
    pub fn on_at(&self, now: i64) -> bool {
        self.enabled && self.ends_at.is_none_or(|ends_at| ends_at > now)
    }
}

/// What saving automatic replies did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoReplySaved {
    /// The replies as the server keeps them now.
    Done(AutoReply),
    /// Nothing changed: the user must allow this first.
    Ask(AutoReplyQuestion),
}

/// What saving automatic replies would change on a server that runs Sieve
/// scripts, beyond the replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoReplyQuestion {
    /// The server runs the user's own filter script, named here. The replies
    /// would run first, then that script, unchanged.
    RunBefore(String),
    /// The app's script on the server was changed elsewhere since the app
    /// wrote it. Saving replaces those changes.
    ReplaceChanges,
}

/// Something an AI agent did through the local MCP server, without message
/// content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentActivity {
    pub id: i64,
    pub occurred_at: i64,
    /// The name the agent's app gave itself.
    pub agent: String,
    pub tool: String,
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    /// How many accounts, folders, messages, contacts or events it touched.
    pub items: i64,
    pub outcome: AgentOutcome,
    /// The user can still undo what it changed.
    pub undoable: bool,
    /// The user undid what it changed.
    pub undone: bool,
}

/// How an agent's request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentOutcome {
    Done,
    /// It asked for something outside its access.
    Refused,
    Failed,
}

impl AgentOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }

    pub(crate) fn from_column(value: &str) -> Self {
        match value {
            "done" => Self::Done,
            "refused" => Self::Refused,
            _ => Self::Failed,
        }
    }
}

/// A sender whose mail goes to Spam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedSender {
    /// Lowercase.
    pub address: String,
    pub blocked_at: i64,
}

/// A sender, for the confirmation shown before blocking them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockOffer {
    /// Lowercase.
    pub address: String,
    /// How many of their messages are in an inbox now, which blocking moves
    /// to Spam.
    pub inbox_count: usize,
}

/// What blocking a sender did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockResult {
    pub address: String,
    /// The moves of their inbox mail to Spam, for Undo.
    pub action_ids: Vec<i64>,
    /// How many messages moved.
    pub moved: usize,
}

/// A rule that sorts new mail as it arrives in an Inbox (#238). Rules are
/// tried top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailRule {
    /// 0 for a rule not saved yet.
    pub id: i64,
    /// The account whose mail it sorts, or None for every account's.
    pub account_id: Option<i64>,
    pub name: String,
    pub enabled: bool,
    /// Whether mail must meet every condition, or any one.
    pub match_all: bool,
    pub conditions: Vec<RuleCondition>,
    pub actions: Vec<RuleAction>,
    /// Whether later rules leave alone the mail this one matched. Filing
    /// mail away (move, archive, trash, junk) always ends the rules.
    pub stop: bool,
}

/// What one condition of a [`MailRule`] tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleCondition {
    pub field: RuleField,
    /// The header a [`RuleField::Header`] condition looks at, such as
    /// "X-Spam-Flag".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
    pub op: RuleOp,
    /// The text to look for, the pattern, or the size in KB.
    #[serde(default)]
    pub value: String,
    /// Whether the condition holds when the test fails, as in "doesn't
    /// contain".
    #[serde(default)]
    pub negate: bool,
}

/// The part of a message a [`RuleCondition`] tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleField {
    /// The sender's address or name.
    From,
    To,
    Cc,
    /// Any recipient in To or Cc.
    ToOrCc,
    Subject,
    /// The List-Id of mailing list mail.
    MailingList,
    /// The message's size in KB.
    Size,
    /// A header the condition names.
    Header,
    /// The message's text.
    Body,
    /// Whether files are attached.
    Attachments,
}

/// How a [`RuleCondition`] compares. Text is compared without regard to
/// case, an address by its email and by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleOp {
    Contains,
    Is,
    StartsWith,
    EndsWith,
    /// A regular expression, found anywhere in the text.
    Matches,
    /// The field is there at all, as mailing list mail has a List-Id and
    /// some mail has files attached.
    Exists,
    /// A size larger than the value.
    Over,
    /// A size smaller than the value.
    Under,
}

/// What a [`MailRule`] does with mail it matches. Mail is marked and
/// labeled first, then copied, then filed away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RuleAction {
    /// Into one of the rule's account's folders.
    Move {
        folder: i64,
    },
    /// Into one more folder, where a message can be in several (JMAP).
    Copy {
        folder: i64,
    },
    Label {
        label: i64,
    },
    MarkRead,
    Star,
    Archive,
    Trash,
    Junk,
    /// Under a tab of the Inbox: "important", "other", or "label:<id>" for
    /// an automatic category. The conversation stays there.
    ShowIn {
        tab: String,
    },
}

/// Where an account's rules run (#238), as last checked. The rules its
/// server runs work while the app is closed. The app tries every rule on
/// new mail while it's open, whatever the server ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRules {
    pub account_id: i64,
    pub state: ServerRulesState,
    /// The rules the server runs, in order.
    pub on_server: Vec<i64>,
    /// The account's other rules, which run in the app alone, and why.
    pub here: Vec<RuleHere>,
    /// Milliseconds since the epoch.
    pub checked_at: i64,
}

/// What an account's server does with its rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum ServerRulesState {
    /// The server can't run rules.
    Unavailable,
    /// The server runs the rules it can.
    Runs,
    /// The server runs rules another device put there, so this device's
    /// rules run in the app until the user replaces those.
    Others,
    /// The server runs the user's own filter script, named here. Rules run
    /// on the server once the user lets the app's script run before it.
    RunBefore(String),
    /// Flectar Mail's script on the server was changed elsewhere. Rules run
    /// there again once the user lets the app replace those changes.
    Edited,
    /// Gmail or Microsoft can run some of the rules once the user lets the
    /// app change the account's mail settings.
    Allow,
    /// The filters or inbox rules the app put on Gmail or Microsoft's server
    /// were changed there or by another device. Rules run there again once
    /// the user lets the app replace them.
    Changed,
    /// The user's own Gmail filters or Outlook rules move mail out of the
    /// Inbox and leave the app's rules to run on it too, though the app
    /// never sees that mail. Rules run there once the user lets them.
    Alongside,
    /// The server can't take the rules, for this reason.
    Failed(String),
}

/// A rule that runs in the app alone, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleHere {
    pub rule_id: i64,
    pub why: RuleHereWhy,
}

/// Why a rule runs in the app alone, though its server runs rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleHereWhy {
    /// It looks for a pattern.
    Pattern,
    /// It asks whether files are attached.
    Attachments,
    /// It compares text beyond ASCII, which the server compares with case.
    Case,
    /// It compares a whole name, or the start or end of one.
    Name,
    /// The server can't name one of its folders, or the folder is gone.
    Folder,
    /// One of its labels has a name the server can't keep.
    Label,
    /// The server lacks something the rule needs.
    Unsupported,
    /// A rule before it runs in the app, and server rules run first.
    After,
    /// It compares text, which the server doesn't compare as the app does.
    Text,
    /// It compares part of an address, or a name, where the server compares
    /// whole addresses only.
    Address,
    /// It combines conditions, which the server can't do as the app does.
    Combined,
    /// It compares sizes, which the server measures another way.
    Size,
    /// A rule before it files mail away or stops the rules, which the
    /// server can't do in order.
    Order,
}

/// The user's go-ahead for a [`ServerRulesState`] that waits for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerRulesAnswer {
    /// Run the app's script before the user's own one, named here.
    RunBefore(String),
    /// Replace the changes made to the app's script elsewhere.
    ReplaceChanges,
    /// Replace the rules another device put on the server.
    ReplaceOthers,
    /// Run the rules on Gmail or Microsoft's server beside the user's own
    /// filters there, which file some mail away.
    RunAlongside,
}

/// How the user can leave a mailing list, for the confirmation shown before
/// anything is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UnsubscribeOffer {
    /// The sender's signed RFC 8058 request to a web address on this host.
    OneClick { host: String },
    /// An RFC 2369 request by email, sent from `from` to `to`.
    Mailto {
        from: String,
        to: String,
        subject: String,
        body: String,
    },
    /// Only the list's own web page, for the browser.
    Website { url: String },
}

/// What actually happened when the user asked to unsubscribe - the UI's toast
/// must only claim "unsubscribed" for outcomes that really completed.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UnsubscribeOutcome {
    /// RFC 8058 one-click POST returned 2xx: the unsubscribe is done.
    OneClick,
    /// An unsubscribe request email was sent to the list's mailto: address.
    MailtoSent,
    /// No one-click endpoint (or the POST failed); the user must finish in the
    /// browser at this URL.
    #[serde(rename_all = "camelCase")]
    NeedsBrowser { url: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDetail {
    pub thread: ThreadSummary,
    pub messages: Vec<MessageDetail>,
}

/// Which end of a mail list's timeline comes first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ListOrder {
    #[default]
    NewestFirst,
    OldestFirst,
}

impl ListOrder {
    /// The other order, which pages toward a list's start.
    #[must_use]
    pub const fn reversed(self) -> Self {
        match self {
            Self::NewestFirst => Self::OldestFirst,
            Self::OldestFirst => Self::NewestFirst,
        }
    }
}

/// What a mail list's saved order and columns belong to. They go when its
/// account, folder or label does, so a later one that takes the same id
/// starts newest first and without columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListOwner {
    /// A list across accounts, such as a unified mailbox or an inbox half.
    Unified,
    Account(i64),
    Folder(i64),
    Label(i64),
}

/// Which messages of a conversation a mail list is of.
#[derive(Debug, Clone, Default)]
pub struct ListedMail {
    /// Those in these folders.
    pub folders: Vec<i64>,
    /// Drafts that wait for their time too, wherever they are, as in
    /// Scheduled.
    pub scheduled: bool,
    /// Its rows stand for nothing but them, as in Drafts.
    pub alone: bool,
}

/// What only the columns of a mail list show of a row. A conversation has the
/// recipients and the folder of the latest message the list is of, or else of
/// its latest, and the size of all the messages its row stands for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowDetails {
    pub to: Vec<Address>,
    pub folder_id: Option<i64>,
    /// In bytes, of the messages whose size the server told.
    pub size: Option<i64>,
    /// The recipients and the folder are of a message the list is of, which
    /// Gmail and JMAP can have there through another folder.
    pub listed: bool,
}

/// Stable keyset cursor for the thread timeline, in either order. Timestamps
/// alone are not unique, so the thread id is the deterministic tie-breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCursor {
    pub last_message_at: i64,
    pub thread_id: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPage {
    pub threads: Vec<ThreadSummary>,
    pub next_cursor: Option<ThreadCursor>,
}

/// Position in a chronological search. `last_match_at` is the newest matching
/// message in the thread, which can differ from the thread's last message.
/// Keep the relaxed-query choice so every page uses the same match semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCursor {
    pub last_match_at: i64,
    pub thread_id: i64,
    pub relaxed: bool,
}

#[derive(Debug, Clone)]
pub struct SearchPage {
    pub threads: Vec<ThreadSummary>,
    pub next_cursor: Option<SearchCursor>,
}

/// Where a server search of one account goes on from: Gmail's page token or
/// the link to Microsoft Graph's next page, how many results JMAP or this run
/// of Graph's gave already, or for IMAP each folder with the UID its next
/// results are below.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSearchCursor {
    pub page_token: Option<String>,
    pub position: u64,
    pub below: Vec<(i64, u32)>,
    /// The last day, as `2026-01-31`, of the mail this run of Graph's
    /// results is from. One run ends after 1,000 messages, and the next goes
    /// on with the mail before.
    #[serde(default)]
    pub sent_until: Option<String>,
    /// When the oldest message of this run was sent, in milliseconds since
    /// the epoch.
    #[serde(default)]
    pub oldest_sent: Option<i64>,
}

/// A page of what accounts' servers found for a search, past what this
/// device keeps: the conversations of the messages found, newest first. The
/// messages are kept here, their bodies fetched when opened.
#[derive(Debug, Clone, Default)]
pub struct ServerSearchPage {
    pub threads: Vec<ThreadSummary>,
    /// The messages themselves, newest first, for lists without
    /// conversations.
    pub messages: Vec<MessageSummary>,
    /// Where each account's search goes on from. An account that found all
    /// its server has isn't here.
    pub cursors: Vec<(i64, ServerSearchCursor)>,
    /// Accounts whose servers can't be searched: POP3, Exchange Server, and
    /// mail kept only on this device.
    pub unsearchable: Vec<i64>,
    /// Accounts whose search failed, with why.
    pub failed: Vec<(i64, String)>,
}

/// Stable keyset cursor for the message timeline, in either order; the
/// message id breaks ties between messages with the same date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageCursor {
    pub date: i64,
    pub message_id: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagePage {
    pub messages: Vec<MessageSummary>,
    pub next_cursor: Option<MessageCursor>,
}

/// Position in a chronological message search. Keep the relaxed-query choice
/// so every page uses the same match semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageSearchCursor {
    pub position: MessageCursor,
    pub relaxed: bool,
}

#[derive(Debug, Clone)]
pub struct MessageSearchPage {
    pub messages: Vec<MessageSummary>,
    pub next_cursor: Option<MessageSearchCursor>,
}

// Deliberately no `Debug`: it would print the account password.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddPasswordAccountArgs {
    pub email: String,
    pub display_name: Option<String>,
    pub username: String,
    pub password: String,
    pub mail_protocol: MailProtocol,
    #[serde(default)]
    pub jmap_url: String,
    /// The address of an Exchange account's web services.
    #[serde(default)]
    pub ews_url: String,
    pub incoming_host: String,
    pub incoming_port: u16,
    /// Empty, with port 0, for an account that only receives mail.
    pub smtp_host: String,
    pub smtp_port: u16,
    /// The SMTP server's own password, when it signs in with its own
    /// username (`connection.smtp_username`). Without one, an edit keeps the
    /// one saved, and the account's password stands in.
    #[serde(default)]
    pub smtp_password: Option<String>,
    pub connection: MailConnectionSettings,
}

/// An Exchange account that signs in through its organization's sign-in
/// page (#809).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddExchangeOAuthArgs {
    pub email: String,
    pub display_name: Option<String>,
    /// The address of its web services.
    pub ews_url: String,
    pub connection: MailConnectionSettings,
}

/// An Exchange account that signs in with the Kerberos sign-in the
/// computer holds (#809).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddExchangeDeviceArgs {
    pub email: String,
    pub display_name: Option<String>,
    /// The address of its web services.
    pub ews_url: String,
    pub connection: MailConnectionSettings,
    /// The principal it signs in as, such as `ana@CORP.EXAMPLE.COM`: the
    /// one the computer offered.
    pub principal: String,
}

/// What an account's mail export wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailExport {
    pub folders: usize,
    pub messages: usize,
    /// Messages left out because their original is missing from this device
    /// and the server no longer has it.
    pub missing: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    MarkRead,
    MarkUnread,
    Star,
    Unstar,
    Archive,
    Unarchive,
    Trash,
    DeletePermanently,
    Spam,
    NotSpam,
    Move,
    /// Files mail in one more folder of its account, where a message can be
    /// in several (JMAP).
    Copy,
    Snooze,
    Unsnooze,
    AddLabel,
    RemoveLabel,
    Send,
}

impl Settings {
    pub fn mail_grouping(&self) -> MailGrouping {
        if self.conversation_view {
            MailGrouping::Conversations
        } else {
            MailGrouping::Messages
        }
    }

    /// The colors messages show in, as Message appearance offers them.
    pub fn message_colors(&self) -> &'static str {
        if self.original_message_colors {
            "original"
        } else {
            self.message_appearance.as_str()
        }
    }

    /// Choose `colors`, or change nothing and say false if there are none of
    /// that name. "original" leaves the other choice as it was, for a version
    /// or a device that doesn't know "original".
    pub fn set_message_colors(&mut self, colors: &str) -> bool {
        self.original_message_colors = if colors == "original" {
            true
        } else if let Some(appearance) = MessageAppearance::parse(colors) {
            self.message_appearance = appearance;
            false
        } else {
            return false;
        };
        true
    }
}

impl ActionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ActionKind::MarkRead => "mark_read",
            ActionKind::MarkUnread => "mark_unread",
            ActionKind::Star => "star",
            ActionKind::Unstar => "unstar",
            ActionKind::Archive => "archive",
            ActionKind::Unarchive => "unarchive",
            ActionKind::Trash => "trash",
            ActionKind::DeletePermanently => "delete_permanently",
            ActionKind::Spam => "spam",
            ActionKind::NotSpam => "not_spam",
            ActionKind::Move => "move",
            ActionKind::Copy => "copy",
            ActionKind::Snooze => "snooze",
            ActionKind::Unsnooze => "unsnooze",
            ActionKind::AddLabel => "add_label",
            ActionKind::RemoveLabel => "remove_label",
            ActionKind::Send => "send",
        }
    }
    /// Whether it moves mail to another mailbox. A draft that waits to be
    /// sent stays where it is, as its send files it.
    pub fn moves_mail(&self) -> bool {
        matches!(
            self,
            ActionKind::Archive
                | ActionKind::Unarchive
                | ActionKind::Trash
                | ActionKind::Spam
                | ActionKind::NotSpam
                | ActionKind::Move
        )
    }
    /// Whether mail that waits to be sent stays out of it: a move, since the
    /// send files the draft, and a permanent deletion, since a send of mail
    /// that is gone would fail, or go out from another device.
    pub fn keeps_waiting_mail_out(&self) -> bool {
        self.moves_mail() || *self == ActionKind::DeletePermanently
    }
    /// What to say when folders don't allow it on their mail.
    pub fn not_allowed(&self) -> &'static str {
        match self {
            ActionKind::MarkRead | ActionKind::MarkUnread => {
                "the folder does not allow marking its mail as read or unread"
            }
            ActionKind::Star | ActionKind::Unstar => "the folder does not allow starring its mail",
            ActionKind::AddLabel | ActionKind::RemoveLabel => {
                "the folder does not allow labeling its mail"
            }
            ActionKind::Copy => "the folder does not allow adding mail to it",
            ActionKind::DeletePermanently => "the folder does not allow deleting its mail",
            ActionKind::Archive | ActionKind::Spam | ActionKind::Move => {
                "the folders do not allow this move, or it is a draft that stays in Drafts"
            }
            ActionKind::Unarchive | ActionKind::Trash | ActionKind::NotSpam => {
                "the folders do not allow this move"
            }
            ActionKind::Snooze | ActionKind::Unsnooze | ActionKind::Send => {
                "the folder does not allow this"
            }
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "mark_read" => ActionKind::MarkRead,
            "mark_unread" => ActionKind::MarkUnread,
            "star" => ActionKind::Star,
            "unstar" => ActionKind::Unstar,
            "archive" => ActionKind::Archive,
            "unarchive" => ActionKind::Unarchive,
            "trash" => ActionKind::Trash,
            "delete_permanently" => ActionKind::DeletePermanently,
            "spam" => ActionKind::Spam,
            "not_spam" => ActionKind::NotSpam,
            "move" => ActionKind::Move,
            "copy" => ActionKind::Copy,
            "snooze" => ActionKind::Snooze,
            "unsnooze" => ActionKind::Unsnooze,
            "add_label" => ActionKind::AddLabel,
            "remove_label" => ActionKind::RemoveLabel,
            "send" => ActionKind::Send,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionParams {
    pub wake_at: Option<i64>,
    pub target_folder_id: Option<i64>,
    /// The folder whose list a move or a copy was made from. Of a conversation
    /// it takes what that folder has. A JMAP message in several leaves this one
    /// when it moves, and without one the folder it is at home in.
    pub source_folder_id: Option<i64>,
    /// What an archive takes of each conversation.
    #[serde(default)]
    pub archive_from: ArchiveFrom,
    pub label_id: Option<i64>,
    /// The app does it by itself, as it marks a message read that was opened.
    #[serde(default)]
    pub automatic: bool,
}

/// A message to forward as an attachment, as the composer names it before its original is
/// fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedMessage {
    pub message_id: i64,
    pub account_id: i64,
    pub thread_id: Option<i64>,
    pub subject: String,
    /// When it's from, in milliseconds.
    pub date: i64,
}

/// What an action applies to: whole conversations, single messages, as a
/// mail list without conversations shows them, or what Drafts has of
/// conversations, given by their ids.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionTarget {
    Threads(Vec<i64>),
    Messages(Vec<i64>),
    Drafts(Vec<i64>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformActionArgs {
    pub kind: ActionKind,
    pub target: ActionTarget,
    #[serde(default)]
    pub params: Option<ActionParams>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub action_ids: Vec<i64>,
    /// The messages it left as they were, because a folder they are in, or
    /// were to go to, doesn't allow it.
    pub refused: Vec<i64>,
    /// The folder a move or a copy was made from has none of the conversation
    /// any more, so nothing was done.
    pub gone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftAttachmentIn {
    pub file_path: String,
    pub filename: String,
    /// The part's Content-Type when the name alone doesn't give it, such as
    /// a calendar invitation's `text/calendar; method=REQUEST`.
    #[serde(default)]
    pub mime_type: Option<String>,
}

/// What an open message keeps is read by later versions too, so a field added
/// here has its default where it was written without one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveDraftArgs {
    pub draft_id: Option<i64>,
    pub account_id: i64,
    /// Requested provider-authorized From identity. `None` resolves to the
    /// account's configured default sender (then the provider/primary default).
    #[serde(default)]
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body_text: String,
    /// Rich body; goes out as text/html alongside the body_text fallback.
    #[serde(default)]
    pub body_html: Option<String>,
    pub mode: String,
    pub in_reply_to_message_id: Option<i64>,
    /// The Message-ID a reply answers when that message is not stored here,
    /// as a mailto link's In-Reply-To names it. Kept only for a new draft
    /// without `in_reply_to_message_id`.
    #[serde(default)]
    pub in_reply_to_header: Option<String>,
    #[serde(default)]
    pub attachments: Vec<DraftAttachmentIn>,
    /// The message asks for a read receipt (Disposition-Notification-To,
    /// RFC 8098), sent to its From address.
    #[serde(default)]
    pub request_read_receipt: bool,
    /// How important the message says it is.
    #[serde(default)]
    pub importance: Importance,
}

/// What was typed as a recipient of a draft and is no address yet, such as a
/// name, in the order it was typed. A message goes out once there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UnfinishedRecipients {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
}

impl UnfinishedRecipients {
    pub fn is_empty(&self) -> bool {
        self.to.is_empty() && self.cc.is_empty() && self.bcc.is_empty()
    }
}

/// A file of the message a draft forwards that isn't here yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingFile {
    /// The forwarded message, and its Message-ID as saves record it.
    pub message_id: i64,
    pub header_id: Option<String>,
    /// The message's file, or with `None` the message itself, forwarded as
    /// an attachment.
    pub attachment_id: Option<i64>,
    pub filename: Option<String>,
    pub size: Option<i64>,
    /// It is no file but the message's text, which a reply or forward shows
    /// below what was written: the names of its files as known without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_beside: Option<Vec<String>>,
}

impl MissingFile {
    /// The text of message `message_id`, of which `files` are known.
    pub fn text_of(message_id: i64, files: Vec<String>) -> Self {
        Self {
            message_id,
            header_id: None,
            attachment_id: None,
            filename: None,
            size: None,
            text_beside: Some(files),
        }
    }

    /// Whether the text of a message is missing, and not a file.
    pub fn is_text(&self) -> bool {
        self.text_beside.is_some()
    }

    pub fn name(&self) -> String {
        if self.is_text() {
            return "the text of the original message".into();
        }
        self.filename.clone().unwrap_or_else(|| "attachment".into())
    }
}

/// How important a message's sender marked it, from its Importance or
/// X-Priority header, or what a draft asks for (#236).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Importance {
    Low,
    #[default]
    Normal,
    High,
}

impl Importance {
    /// As stored: -1, 0 or 1.
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::Low => -1,
            Self::Normal => 0,
            Self::High => 1,
        }
    }

    pub const fn from_i64(value: i64) -> Self {
        match value {
            ..=-1 => Self::Low,
            0 => Self::Normal,
            _ => Self::High,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueSendArgs {
    pub draft_id: i64,
    pub send_at: Option<i64>,
    /// Remind the user at this time unless someone replies by then.
    #[serde(default)]
    pub remind_at: Option<i64>,
}

/// A draft waiting to be sent at a time the user chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledSend {
    pub action_id: i64,
    pub draft_id: i64,
    /// The draft's conversation.
    pub thread_id: Option<i64>,
    pub account_id: i64,
    /// When it goes out, in ms since the epoch.
    pub send_at: i64,
    /// `pending`, `inflight`, `failed` and waiting for the user, or
    /// `uncertain`: it may have gone out, as the mail server never confirmed
    /// it, so it isn't sent again by itself.
    pub state: String,
    pub error: Option<String>,
}

/// A send that may have gone out, as the mail server never confirmed it. Its
/// message is still in Drafts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncertainSend {
    pub action_id: i64,
    pub draft_id: i64,
    pub subject: String,
}

/// What stopping a draft's scheduled send did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelledSend {
    /// No send waited.
    NotScheduled,
    /// The send is cancelled.
    Cancelled,
    /// The send is cancelled here, but another of the user's devices may
    /// still send it: it holds the send, may be sending it right now, or
    /// can't hear of the cancel yet.
    MayStillGoOut,
}

/// The drafts a move or permanent deletion leaves where they are because they
/// wait to be sent, of the mail it was asked to act on (see
/// `Core::kept_for_sending`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptForSending {
    /// Drafts that wait for a time the user chose. Cancel send stops them.
    pub scheduled: Vec<i64>,
    /// Drafts on their way out: being sent, in their undo-send window, or
    /// taken by their mail server.
    pub sending: Vec<i64>,
    /// Whether the move moves, or the deletion deletes, other mail in every
    /// conversation it keeps a draft of. Where it would act on nothing else,
    /// it is refused.
    pub moves_other_mail: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueSendResult {
    pub action_id: i64,
    pub draft_id: i64,
    pub dispatch_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub id: i64,
    pub name: String,
    pub shortcut: Option<String>,
    pub subject: Option<String>,
    pub body_text: String,
    pub usage_count: i64,
}

/// Which folders an IMAP account's roles such as Sent go to (#252).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountFolderRoles {
    /// One per role that can be chosen, as
    /// [`crate::db::repo::folders::CHOOSABLE_ROLES`] lists them.
    pub roles: Vec<FolderRoleChoice>,
    /// The folders a role can go to, by name, parents before their
    /// children.
    pub folders: Vec<FolderChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderRoleChoice {
    pub role: String,
    /// The folder the role goes to unless one is chosen: the one the
    /// server suggests, if any and if it isn't chosen for another role.
    pub suggested: Option<i64>,
    /// The folder chosen by hand, if any and if it's there.
    pub chosen: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderChoice {
    pub id: i64,
    /// The folder's name after its parents' names, outermost first, as
    /// "Archive" and "2026".
    pub names: Vec<String>,
}

/// One of an account's folders as Settings lists them, to choose which show
/// (#253). Parents come before the folders in them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountFolder {
    pub id: i64,
    /// The folder's name after its parents' names, outermost first, as
    /// "Archive" and "2026".
    pub names: Vec<String>,
    /// The Inbox and the folders with a role such as Sent always show.
    pub always_shown: bool,
    /// Hidden by the user.
    pub hidden: bool,
    /// Hidden with a folder it's in.
    pub inside_hidden: bool,
    /// IMAP accounts: whether this device syncs it in the background.
    pub synced: bool,
    /// The Inbox, Sent, Drafts and Scheduled always sync.
    pub always_synced: bool,
    /// A folder Flectar Mail syncs at all: one that holds mail, but not the
    /// All Mail folder that repeats every other one.
    pub syncable: bool,
}

/// What a folder lets the user do with its mail. One that someone shares over
/// JMAP may allow less than all of it (RFC 8621 section 2, `myRights`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailRights {
    /// Put mail in the folder.
    pub add: bool,
    /// Take mail out of it, or delete it there.
    pub remove: bool,
    /// Mark its mail read or unread.
    pub mark_read: bool,
    /// Star its mail and change its labels.
    pub set_keywords: bool,
}

impl MailRights {
    pub const ALL: Self = Self {
        add: true,
        remove: true,
        mark_read: true,
        set_keywords: true,
    };
}

impl Default for MailRights {
    fn default() -> Self {
        Self::ALL
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderInfo {
    pub id: i64,
    pub account_id: i64,
    /// Stable local id of the parent mailbox. `None` means a top-level mailbox
    /// or an older cached row whose hierarchy has not been rediscovered yet.
    pub parent_id: Option<i64>,
    /// The whole path in Unicode, suitable for display. [`Self::names`] has
    /// its parts. `path` remains the exact remote identifier used in SELECT
    /// and other protocol commands.
    pub display_name: String,
    pub is_jmap: bool,
    /// Full hierarchical folder name, joined with `delimiter`.
    pub path: String,
    /// IMAP hierarchy delimiter (e.g. "/" or "."), for nesting user folders.
    pub delimiter: Option<String>,
    pub role: Option<String>,
    /// False for IMAP hierarchy containers advertised with `\\Noselect` and
    /// other provider mailboxes intentionally excluded from message sync.
    pub selectable: bool,
    pub can_create_children: bool,
    pub can_rename: bool,
    pub can_delete: bool,
    pub mail_rights: MailRights,
}

impl FolderInfo {
    /// The folder's name after its parents' names, outermost first, as
    /// "Archive" and "2026". `display_name` is the whole path.
    pub fn names(&self) -> Vec<String> {
        // JMAP's names are joined here, whatever separator is stored.
        let delimiter = if self.is_jmap {
            " / "
        } else {
            self.delimiter.as_deref().unwrap_or_default()
        };
        if delimiter.is_empty() {
            return vec![self.display_name.clone()];
        }
        self.display_name
            .split(delimiter)
            .map(str::to_owned)
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncBackgroundProgress {
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub account_id: i64,
    pub state: String,
    pub foreground_phase: String,
    pub background: Option<SyncBackgroundProgress>,
}

/// Structured action parsed by AI from a natural-language palette query.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiIntent {
    /// "create_event" | "compose" | "search" | "go_to" | "none"
    pub kind: String,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub all_day: Option<bool>,
    pub to: Option<Vec<String>>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub query: Option<String>,
    pub view: Option<String>,
}

/// One chronological beat of a thread: who acted, and what they did.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    /// The person who acted ("Ana Moreau", or "You" for the account owner).
    #[serde(default)]
    pub actor: String,
    /// A terse, past-tense description of what they said or did.
    #[serde(default)]
    pub event: String,
}

/// A concrete dated item found in a thread that the user may choose to add to
/// their calendar. ISO-8601 strings preserve any timezone stated by the mail.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiCalendarSuggestion {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// A structured, sidebar-ready read of a whole thread: how it unfolded, what
/// matters, what the user must do next, and a ready-to-send draft reply.
/// (Distinct from [`ThreadSummary`], which is a thread-list *row*.)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiThreadSummary {
    /// Chronological beats, oldest first.
    #[serde(default)]
    pub timeline: Vec<TimelineEntry>,
    /// The essential facts and decisions, as short bullet lines.
    #[serde(default)]
    pub key_points: Vec<String>,
    /// The single next thing the user should do, or `None` if nothing is owed.
    #[serde(default)]
    pub next_action: Option<String>,
    /// A short draft reply the user could send, or `None` if no reply is needed.
    #[serde(default)]
    pub proposed_reply: Option<String>,
    /// A reliable, explicitly dated event/deadline the user may add after review.
    #[serde(default)]
    pub calendar_suggestion: Option<AiCalendarSuggestion>,
    /// The model saw a message try to instruct it, in its words (#241).
    #[serde(default)]
    pub warning: Option<String>,
    /// Older messages the summary leaves out, as the model's input ran out.
    #[serde(default)]
    pub omitted: usize,
    /// Links, addresses and phone numbers the summary has and the messages
    /// don't, which the reader should not trust.
    #[serde(default)]
    pub unverified: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageDay {
    pub date: String,
    pub total_tokens: i64,
    pub requests: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageStats {
    pub total_tokens: i64,
    pub total_requests: i64,
    pub today_tokens: i64,
    pub yesterday_tokens: i64,
    pub last_7_days_tokens: i64,
    pub last_30_days_tokens: i64,
    pub days: Vec<AiUsageDay>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailActivityDay {
    pub date: String,
    pub sent: i64,
    pub received: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailStats {
    pub total_sent: i64,
    pub total_received: i64,
    pub today_sent: i64,
    pub today_received: i64,
    pub last_7_days_sent: i64,
    pub last_7_days_received: i64,
    pub last_30_days_sent: i64,
    pub last_30_days_received: i64,
    pub days: Vec<EmailActivityDay>,
}

/// One account's sidebar badges: the unread conversations or messages of
/// each view the sidebar opens, counted as the mail list shows them. Drafts
/// counts every draft instead. Folders and labels without unread mail are
/// left out of their lists.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MailboxBadgeCounts {
    pub account_id: i64,
    /// Outside snoozed conversations, as the Inbox lists them.
    pub inbox: i64,
    pub starred: i64,
    pub drafts: i64,
    pub sent: i64,
    /// Archived mail that is not also in the inbox, as Archive lists it.
    pub archive: i64,
    pub spam: i64,
    pub trash: i64,
    /// What to subtract from the other rows when a collapsed account leaves
    /// out Spam and Trash. The rows themselves keep their regular badges.
    #[serde(skip)]
    pub spam_trash_overlap: SpamTrashOverlap,
    /// The inbox's split into Important and Other.
    pub important: i64,
    pub other: i64,
    /// Unread per folder id, ascending.
    pub folders: Vec<(i64, i64)>,
    /// Unread per label id, ascending: manual labels count their members,
    /// categories the inbox mail routed to them.
    pub labels: Vec<(i64, i64)>,
    /// The built-in mailboxes that hold mail, read or not.
    pub non_empty: NonEmptyMailboxes,
}

/// Items listed in these mailboxes but unread only in Spam or Trash, and all
/// of those listed in the folders inside Spam and Trash.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpamTrashOverlap {
    pub inbox: i64,
    pub sent: i64,
    pub archive: i64,
    pub folders: std::collections::HashMap<i64, i64>,
}

/// Which of an account's built-in mailboxes hold mail, read or not, as
/// their lists show it, for the sidebar's "If not empty" (#665). Drafts
/// holds mail while [`MailboxBadgeCounts::drafts`] counts some.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct NonEmptyMailboxes {
    pub starred: bool,
    pub snoozed: bool,
    pub scheduled: bool,
    pub archive: bool,
    pub spam: bool,
    pub trash: bool,
}

/// One deterministic action attached to an AI-matched automation. `value` is
/// a route key, label id, or local annotation text depending on `kind`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiAutomationAction {
    pub kind: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiAutomationRule {
    pub id: String,
    pub name: String,
    /// The user's original natural-language request. `instruction` is the
    /// planner's normalized match condition used at classification time.
    #[serde(default)]
    pub source_prompt: String,
    pub instruction: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub actions: Vec<AiAutomationAction>,
}

/// Safe, structured interpretation of a natural-language automation request.
/// The AI proposes this shape, then the core validates every action and target
/// against the local allow-list before returning it to the UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiAutomationPlan {
    pub supported: bool,
    pub name: String,
    pub instruction: String,
    pub actions: Vec<AiAutomationAction>,
    pub summary: String,
    pub issues: Vec<String>,
}

/// User-selected foundation colors for both OS color schemes. Strings keep
/// this persistence model independent from the UI toolkit and make exported
/// settings human-readable. The desktop shell validates them before use.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct CustomTheme {
    pub light_primary: String,
    pub light_page_background: String,
    pub light_surface: String,
    pub light_text: String,
    pub light_border: String,
    pub dark_primary: String,
    pub dark_page_background: String,
    pub dark_surface: String,
    pub dark_text: String,
    pub dark_border: String,
}

impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            light_primary: "#0969DA".into(),
            light_page_background: "#F2F2F0".into(),
            light_surface: "#FFFFFF".into(),
            light_text: "#202120".into(),
            light_border: "#D9D9D6".into(),
            dark_primary: "#0969DA".into(),
            dark_page_background: "#111213".into(),
            dark_surface: "#18191A".into(),
            dark_text: "#F3F3F2".into(),
            dark_border: "#3A3B3C".into(),
        }
    }
}

/// A search kept in the sidebar. Its mail stays where it is: the search only
/// shows it, as the search field would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearch {
    pub id: i64,
    pub name: String,
    /// What it searches for, as typed in the search field.
    pub query: String,
    /// The mail profile whose accounts it covers. Without one it covers the
    /// accounts the mail view shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// A local, user-owned grouping for connected mail accounts.
///
/// Profiles organize account provenance in Flectar Mail only. They never map
/// to a provider object and therefore cannot mutate remote mailboxes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailProfile {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub account_ids: Vec<i64>,
}

/// The reading surface follows the application unless explicitly overridden.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageAppearance {
    #[default]
    System,
    Light,
    Dark,
}

impl MessageAppearance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// Whether the interface reduces motion (#231): as the operating system asks,
/// or always, or never. `NoAnimations` goes further than reducing motion: fades
/// and color changes happen at once too, and a wheel step lands at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReduceMotion {
    #[default]
    System,
    On,
    Off,
    #[serde(rename = "none")]
    NoAnimations,
}

impl ReduceMotion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::On => "on",
            Self::Off => "off",
            Self::NoAnimations => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "none" => Some(Self::NoAnimations),
            _ => None,
        }
    }
}

/// What to do when a message asks for a read receipt (RFC 8098). The
/// standard wants none sent without the user's consent by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadReceiptPolicy {
    #[default]
    Never,
    /// Ask above the message.
    Ask,
    /// Send them, except where RFC 8098 wants the user asked first.
    Always,
}

impl ReadReceiptPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Ask => "ask",
            Self::Always => "always",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "never" => Some(Self::Never),
            "ask" => Some(Self::Ask),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// How round the interface's corners are. Every corner follows one base
/// size (ui/design-system.slint), which this picks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Corners {
    Square,
    Small,
    #[default]
    Default,
    Large,
    Larger,
}

impl Corners {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Square => "square",
            Self::Small => "small",
            Self::Default => "default",
            Self::Large => "large",
            Self::Larger => "larger",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "square" => Some(Self::Square),
            "small" => Some(Self::Small),
            "default" => Some(Self::Default),
            "large" => Some(Self::Large),
            "larger" => Some(Self::Larger),
            _ => None,
        }
    }
}

/// The look the interface is drawn in: Flectar Mail's own, or one that
/// follows the system the device runs (src/look.rs in the app). A system
/// offers only its own, so each device keeps its choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    #[default]
    Flectar,
    /// The colors of the theme Omarchy shows, with square corners and
    /// sidebar icons of one color.
    Omarchy,
}

impl Look {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flectar => "flectar",
            Self::Omarchy => "omarchy",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "flectar" => Some(Self::Flectar),
            "omarchy" => Some(Self::Omarchy),
            _ => None,
        }
    }
}

/// When the sidebar shows one of its built-in mailboxes (#665). Whatever
/// the choice, the mailbox that is open keeps its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarVisibility {
    Always,
    /// Only while it holds mail, as Proton Mail shows Snoozed and Scheduled.
    IfNotEmpty,
    /// Below the More row of its part of the sidebar, as Gmail and Proton
    /// Mail keep the mailboxes people hide, so it stays a click away.
    UnderMore,
    /// Not at all (#2039). Versions that don't know it show the mailbox as by
    /// default, and keep the choice.
    Never,
}

impl SidebarVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::IfNotEmpty => "ifNotEmpty",
            Self::UnderMore => "underMore",
            Self::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "always" => Some(Self::Always),
            "ifNotEmpty" => Some(Self::IfNotEmpty),
            "underMore" => Some(Self::UnderMore),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

/// The built-in mailboxes whose place in the sidebar people choose (#665),
/// in the sidebar's order. The Inbox always shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarView {
    Starred,
    Snoozed,
    Sent,
    Scheduled,
    Archive,
    Spam,
    Trash,
    Drafts,
}

impl SidebarView {
    pub const ALL: [Self; 8] = [
        Self::Starred,
        Self::Snoozed,
        Self::Sent,
        Self::Scheduled,
        Self::Archive,
        Self::Spam,
        Self::Trash,
        Self::Drafts,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Starred => "starred",
            Self::Snoozed => "snoozed",
            Self::Sent => "sent",
            Self::Scheduled => "scheduled",
            Self::Archive => "archive",
            Self::Spam => "spam",
            Self::Trash => "trash",
            Self::Drafts => "drafts",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.id() == id)
    }

    /// Snoozed and Scheduled show only while they hold mail, as in Proton
    /// Mail, since many people never snooze or schedule. The others show.
    pub const fn default_visibility(self) -> SidebarVisibility {
        match self {
            Self::Snoozed | Self::Scheduled => SidebarVisibility::IfNotEmpty,
            _ => SidebarVisibility::Always,
        }
    }

    /// Whether it can show only while it holds mail. Sent holds mail from the
    /// first days of an account, so that would be Always by another name.
    /// Archive stays empty for those who never archive (#2039).
    pub const fn offers_if_not_empty(self) -> bool {
        !matches!(self, Self::Sent)
    }

    /// Whether it can leave the sidebar whatever it holds. Starred is only a
    /// view: its mail is in its folders too. The mail of the others would be in
    /// a mailbox that nothing shows.
    pub const fn offers_never(self) -> bool {
        matches!(self, Self::Starred)
    }
}

/// Where the sidebar shows each built-in mailbox, by [`SidebarView::id`]
/// (#665). A mailbox missing here shows as its default says. Mailboxes and
/// choices this version doesn't know, in whatever shape, stay as they are
/// for the versions that do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SidebarViews(std::collections::BTreeMap<String, serde_json::Value>);

impl SidebarViews {
    pub fn get(&self, view: SidebarView) -> SidebarVisibility {
        self.0
            .get(view.id())
            .and_then(serde_json::Value::as_str)
            .and_then(SidebarVisibility::parse)
            .filter(|visibility| match visibility {
                SidebarVisibility::IfNotEmpty => view.offers_if_not_empty(),
                SidebarVisibility::Never => view.offers_never(),
                _ => true,
            })
            .unwrap_or(view.default_visibility())
    }

    /// Keeps the choice even where it is the default, so that a later
    /// default doesn't change what someone chose.
    pub fn set(&mut self, view: SidebarView, visibility: SidebarVisibility) {
        self.0
            .insert(view.id().to_owned(), visibility.as_str().into());
    }

    /// Whether the sidebar has its Categories section (#2067). It shows until
    /// someone hides it.
    pub fn shows_categories(&self) -> bool {
        self.0.get(CATEGORIES).and_then(serde_json::Value::as_str)
            != Some(SidebarVisibility::Never.as_str())
    }

    pub fn show_categories(&mut self, shows: bool) {
        let choice = if shows {
            SidebarVisibility::Always
        } else {
            SidebarVisibility::Never
        };
        self.0.insert(CATEGORIES.to_owned(), choice.as_str().into());
    }
}

/// The Categories section among [`SidebarViews`].
const CATEGORIES: &str = "categories";

/// The interface's text size (#231), as a step on the system's own text size.
/// Message zoom and the composer's text size stay separate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InterfaceTextSize {
    Smaller,
    #[default]
    Default,
    Large,
    Larger,
    Largest,
}

impl InterfaceTextSize {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smaller => "smaller",
            Self::Default => "default",
            Self::Large => "large",
            Self::Larger => "larger",
            Self::Largest => "largest",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "smaller" => Some(Self::Smaller),
            "default" => Some(Self::Default),
            "large" => Some(Self::Large),
            "larger" => Some(Self::Larger),
            "largest" => Some(Self::Largest),
            _ => None,
        }
    }

    /// How many times the system's text size the interface uses.
    pub fn factor(self) -> f32 {
        match self {
            Self::Smaller => 0.9,
            Self::Default => 1.0,
            Self::Large => 1.15,
            Self::Larger => 1.3,
            Self::Largest => 1.5,
        }
    }
}

/// Which buttons of the message toolbar show their names beside the icons,
/// where there is room (#1931).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolbarNames {
    #[default]
    Icons,
    /// Reply, Archive and Delete.
    Main,
    All,
}

impl ToolbarNames {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Icons => "icons",
            Self::Main => "main",
            Self::All => "all",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "icons" => Some(Self::Icons),
            "main" => Some(Self::Main),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Which invitations found in mail join the calendar before the user answers
/// them (#228). Answering one, or adding it from its card, always does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AddInvitations {
    /// Every invitation to the user.
    Everyone,
    /// Invitations from people the user has written to or keeps as a
    /// contact, when their mail server confirms who sent them. RFC 9671
    /// section 4 asks for calendar data from known senders only.
    #[default]
    Known,
    /// None: an invitation joins the calendar once the user answers it.
    Answered,
}

impl AddInvitations {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Everyone => "everyone",
            Self::Known => "known",
            Self::Answered => "answered",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "everyone" => Some(Self::Everyone),
            "known" => Some(Self::Known),
            "answered" => Some(Self::Answered),
            _ => None,
        }
    }
}

/// What a swipe across a message in a phone's mail list does (#256).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwipeAction {
    None,
    Archive,
    Trash,
    ToggleRead,
    ToggleStar,
    Move,
    Snooze,
    Spam,
}

impl SwipeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Archive => "archive",
            Self::Trash => "trash",
            Self::ToggleRead => "toggle_read",
            Self::ToggleStar => "toggle_star",
            Self::Move => "move",
            Self::Snooze => "snooze",
            Self::Spam => "spam",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "archive" => Some(Self::Archive),
            "trash" => Some(Self::Trash),
            "toggle_read" => Some(Self::ToggleRead),
            "toggle_star" => Some(Self::ToggleStar),
            "move" => Some(Self::Move),
            "snooze" => Some(Self::Snooze),
            "spam" => Some(Self::Spam),
            _ => None,
        }
    }
}

/// How times of day are written: with the clock the user's region prefers,
/// or always with a 12- or 24-hour clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeFormat {
    #[default]
    #[serde(rename = "automatic")]
    Automatic,
    #[serde(rename = "12h")]
    TwelveHour,
    #[serde(rename = "24h")]
    TwentyFourHour,
}

impl TimeFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::TwelveHour => "12h",
            Self::TwentyFourHour => "24h",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "automatic" => Some(Self::Automatic),
            "12h" => Some(Self::TwelveHour),
            "24h" => Some(Self::TwentyFourHour),
            _ => None,
        }
    }
}

/// The day weeks start on in the calendar and date pickers: the one the
/// user's region starts them on, or a day the user chose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirstWeekday {
    #[default]
    Automatic,
    Monday,
    Sunday,
    Saturday,
}

impl FirstWeekday {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Monday => "monday",
            Self::Sunday => "sunday",
            Self::Saturday => "saturday",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "automatic" => Some(Self::Automatic),
            "monday" => Some(Self::Monday),
            "sunday" => Some(Self::Sunday),
            "saturday" => Some(Self::Saturday),
            _ => None,
        }
    }
}

/// The application icon shown by the window, tray, Dock, and launcher.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppIcon {
    #[default]
    Orange,
    Graphite,
    Light,
    Blue,
    Green,
    Purple,
}

impl AppIcon {
    pub const ALL: [Self; 6] = [
        Self::Orange,
        Self::Graphite,
        Self::Light,
        Self::Blue,
        Self::Green,
        Self::Purple,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orange => "orange",
            Self::Graphite => "graphite",
            Self::Light => "light",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Purple => "purple",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.as_str() == value)
    }
}

/// Unknown values, including those written by newer versions, fall back to
/// the default icon instead of failing the whole settings blob.
impl<'de> Deserialize<'de> for AppIcon {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse(&value).unwrap_or_default())
    }
}

/// How tightly the mail list packs its rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ListDensity {
    #[default]
    Comfortable,
    Compact,
}

impl ListDensity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comfortable => "comfortable",
            Self::Compact => "compact",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Comfortable, Self::Compact]
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }
}

/// The most lines of a message's text the mail list shows.
pub const MAX_PREVIEW_LINES: u8 = 3;

/// How messages show when they open (#544). Each one can still switch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageView {
    /// As the sender formatted them.
    #[default]
    Original,
    /// In Reader mode, when they have HTML.
    Reader,
    /// As plain text: the text the sender wrote beside the HTML, or else the
    /// HTML's text.
    PlainText,
}

impl MessageView {
    pub const ALL: [Self; 3] = [Self::Original, Self::Reader, Self::PlainText];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Reader => "reader",
            Self::PlainText => "plainText",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }
}

/// Where a message's files show in the reader (#1593).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttachmentsPlace {
    /// After the message's text.
    #[default]
    Below,
    /// Before it, seen without scrolling a long message.
    Above,
}

impl AttachmentsPlace {
    pub const ALL: [Self; 2] = [Self::Below, Self::Above];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Below => "below",
            Self::Above => "above",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }
}

/// Whether plain-text mail shows in a fixed-width font unless the user says
/// otherwise: on the desktop, where it keeps text laid out in columns as it
/// was written, and not on phones, whose narrow screens fit fewer columns.
pub fn default_plain_text_fixed_width() -> bool {
    cfg!(desktop)
}

/// What the reader shows once the open message has left the list: deleted,
/// archived, moved, marked as spam or snoozed (#1272).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AfterRemoval {
    /// The message below it.
    #[default]
    Next,
    /// The message above it.
    Previous,
    /// The nearest unread message, below or above it.
    NextUnread,
    /// No message, and on a phone the list.
    List,
}

impl AfterRemoval {
    pub const ALL: [Self; 4] = [Self::Next, Self::Previous, Self::NextUnread, Self::List];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Previous => "previous",
            Self::NextUnread => "nextUnread",
            Self::List => "list",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }
}

/// When an unread message the user opens counts as read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkRead {
    /// As it opens.
    #[default]
    Immediately,
    /// Once it has stayed open for two seconds.
    AfterTwoSeconds,
    /// Once it has stayed open for five seconds.
    AfterFiveSeconds,
    /// Only when the user marks it.
    Never,
}

impl MarkRead {
    pub const ALL: [Self; 4] = [
        Self::Immediately,
        Self::AfterTwoSeconds,
        Self::AfterFiveSeconds,
        Self::Never,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Immediately => "immediately",
            Self::AfterTwoSeconds => "afterTwoSeconds",
            Self::AfterFiveSeconds => "afterFiveSeconds",
            Self::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }

    /// How long an opened message stays open before it counts as read, or
    /// `None` when opening never marks it.
    pub fn delay(self) -> Option<std::time::Duration> {
        match self {
            Self::Immediately => Some(std::time::Duration::ZERO),
            Self::AfterTwoSeconds => Some(std::time::Duration::from_secs(2)),
            Self::AfterFiveSeconds => Some(std::time::Duration::from_secs(5)),
            Self::Never => None,
        }
    }
}

/// Desktop choices local to this device. The operating system keeps the
/// separate choice of whether to start the app at sign-in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StoredBackgroundSettings")]
pub struct BackgroundSettings {
    pub show_tray_icon: bool,
    pub keep_running_on_close: bool,
    pub start_in_background: bool,
    pub hide_dock_icon: bool,
}

/// Older versions implied an icon whenever they hid the window. Resolve
/// those defaults once on read, then save the independent choices.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredBackgroundSettings {
    show_tray_icon: Option<bool>,
    keep_running_on_close: Option<bool>,
    start_in_background: Option<bool>,
    hide_dock_icon: Option<bool>,
    close_to_tray: Option<bool>,
    start_minimized: Option<bool>,
    hide_tray_icon: Option<bool>,
}

impl StoredBackgroundSettings {
    fn apply_to(self, mut current: BackgroundSettings) -> BackgroundSettings {
        if let Some(hide) = self.hide_dock_icon {
            current.hide_dock_icon = hide;
        }
        if self.keep_running_on_close.is_none()
            && self.start_in_background.is_none()
            && (self.close_to_tray.is_some() || self.start_minimized.is_some())
        {
            let close = self.close_to_tray.unwrap_or_default();
            let start = self.start_minimized.unwrap_or(close);
            let hidden = close && self.hide_tray_icon.unwrap_or_default();
            current.show_tray_icon =
                !hidden && (self.show_tray_icon.unwrap_or_default() || close || start);
            current.start_in_background = start;
            if let Some(close) = self.close_to_tray {
                current.keep_running_on_close = close;
            }
            return current;
        }
        if let Some(show) = self.show_tray_icon {
            current.show_tray_icon = show;
        }
        if let Some(close) = self.keep_running_on_close {
            current.keep_running_on_close = close;
        }
        if let Some(start) = self.start_in_background {
            current.start_in_background = start;
        }
        current
    }
}

impl From<StoredBackgroundSettings> for BackgroundSettings {
    fn from(saved: StoredBackgroundSettings) -> Self {
        saved.apply_to(Self::default())
    }
}

impl BackgroundSettings {
    /// Apply only the choices present in a backup or the early startup read.
    pub fn restore(&mut self, preferences: &serde_json::Value) {
        if let Ok(saved) = StoredBackgroundSettings::deserialize(preferences) {
            *self = saved.apply_to(*self);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    #[serde(default)]
    pub message_appearance: MessageAppearance,
    /// Messages show in their sender's colors, whatever `message_appearance`
    /// says. A field of its own, as a version that doesn't know the choice
    /// couldn't read the settings with a new value in `message_appearance`.
    /// The two sync apart, so where one device chose this and another a color
    /// scheme before they met, this wins until someone chooses again.
    #[serde(default)]
    pub original_message_colors: bool,
    /// Whether the interface reduces motion.
    #[serde(default)]
    pub reduce_motion: ReduceMotion,
    /// The interface's text size.
    #[serde(default)]
    pub interface_text_size: InterfaceTextSize,
    /// The zoom that messages are written at, in percent. Each device keeps
    /// its own.
    #[serde(default = "default_compose_zoom")]
    pub compose_zoom: u16,
    /// Which of the message toolbar's buttons show their names (#1931).
    #[serde(default)]
    pub toolbar_names: ToolbarNames,
    /// How round the interface's corners are.
    #[serde(default)]
    pub corners: Corners,
    /// The look the interface is drawn in. Each device keeps its own.
    #[serde(default)]
    pub look: Look,
    /// On a metered connection, such as a phone's mobile data, accounts
    /// check for mail but download messages only when they're opened
    /// (#253). Each device keeps its own.
    #[serde(default)]
    pub pause_downloads_when_metered: bool,
    /// What to do when a message asks for a read receipt.
    #[serde(default)]
    pub read_receipts: ReadReceiptPolicy,
    /// For how many days mail stays in Trash before Flectar Mail deletes
    /// it for good, counted from when it went there. 0 keeps it.
    #[serde(default)]
    pub empty_trash_after_days: u32,
    /// The same for Junk.
    #[serde(default)]
    pub empty_junk_after_days: u32,
    /// Named application palette: "default" | "teal" | "green" | "purple" | "custom".
    #[serde(default = "default_theme_preset")]
    pub theme_preset: String,
    #[serde(default)]
    pub custom_theme: CustomTheme,
    /// Show sender identity images in the mail list and reading pane.
    /// Existing settings blobs predate this option, so avatars remain visible
    /// unless the user explicitly turns them off.
    #[serde(default = "default_true")]
    pub show_avatars: bool,
    /// Group the mail list into collapsible local-date sections.
    #[serde(default = "default_true")]
    pub group_mail_by_date: bool,
    /// How tightly the mail list packs its rows.
    #[serde(default)]
    pub list_density: ListDensity,
    /// How many lines of each message's text the mail list shows, up to
    /// `MAX_PREVIEW_LINES`.
    #[serde(default = "default_preview_lines")]
    pub preview_lines: u8,
    /// What a swipe across a message to the left and to the right does.
    #[serde(default = "default_swipe_left")]
    pub swipe_left_action: SwipeAction,
    #[serde(default = "default_swipe_right")]
    pub swipe_right_action: SwipeAction,
    /// Show browser-style tabs: the strip in the desktop top bar, and the tab
    /// switcher in compact layouts. Saved tabs are kept while they are hidden.
    #[serde(default = "default_true")]
    pub show_tabs: bool,
    /// Group replies with the messages they answer into conversations. Off
    /// lists, opens and acts on every message on its own.
    #[serde(default = "default_true")]
    pub conversation_view: bool,
    /// Messages opened in a conversation stay open when another one opens.
    /// Off shows one message at a time (#435).
    #[serde(default)]
    pub keep_messages_open: bool,
    /// Workspace presentation: "default" keeps lists and details side by
    /// side, while "minimal" navigates between those shared surfaces.
    /// `mailLayout` was the short-lived original key before Contacts shared
    /// the preference; accept it so development builds upgrade cleanly.
    #[serde(default = "default_workspace_layout", alias = "mailLayout")]
    pub workspace_layout: String,
    /// Shared logical-pixel width of the mail, contacts, and files list pane.
    /// The established layout width remains the default and hard minimum.
    #[serde(default = "default_workspace_list_pane_width")]
    pub workspace_list_pane_width: i64,
    /// How wide that pane was before the mail list became a table and needed
    /// more room, which it gives back. `None` once somebody drags it.
    #[serde(default)]
    pub list_pane_width_before_table: Option<i64>,
    /// The width somebody dragged the sidebar of Mail, Calendar, Contacts and
    /// Files to on a computer. `None` is the look's own width.
    #[serde(default)]
    pub workspace_sidebar_width: Option<i64>,
    /// Desktop window frame: "system" keeps the platform title bar, while
    /// "integrated" draws the title bar and window controls in the app.
    #[serde(default = "default_window_frame")]
    pub window_frame: String,
    /// The app's windows stay out of screen sharing, recordings and
    /// screenshots, where the system can do that (#1577). Each device keeps
    /// its own.
    #[serde(default)]
    pub hide_from_screen_sharing: bool,
    /// Render mailbox and folder icons with a single neutral color instead of
    /// the default semantic palette.
    #[serde(default)]
    pub monochrome_sidebar_icons: bool,
    /// Where the sidebar shows each built-in mailbox (#665).
    #[serde(default)]
    pub sidebar_views: SidebarViews,
    #[serde(default)]
    pub app_icon: AppIcon,
    /// UI language: "system" follows the OS locale, otherwise a code like "en".
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub time_format: TimeFormat,
    #[serde(default)]
    pub first_weekday: FirstWeekday,
    pub undo_send_seconds: i64,
    /// The font and size new messages start in: "default", which names none, "serif" or
    /// "monospace", and "small", "normal", "large" or "huge".
    #[serde(default = "default_compose_font")]
    pub compose_font: String,
    #[serde(default = "default_compose_text_size")]
    pub compose_text_size: String,
    /// On the desktop, new messages, replies, forwards and drafts open in a
    /// window of their own instead of over the mail (#254).
    #[serde(default)]
    pub compose_in_window: bool,
    /// Marks such as `**bold**` turn into formatting while a message is written.
    #[serde(default)]
    pub compose_markdown: bool,
    /// On the desktop, a field under the open message takes a reply to it.
    #[serde(default)]
    pub reply_under_message: bool,
    /// Replies and forwards have a button that also archives the conversation (#1862).
    #[serde(default)]
    pub send_and_archive: bool,
    /// The original a new reply quotes starts open below it, as a forward's
    /// does (#2128).
    #[serde(default)]
    pub show_quote_in_replies: bool,
    /// The account new messages start from on this device (#571), or none
    /// for the account the mail view shows. Replies and forwards answer
    /// from the address the message reached either way. Account ids differ
    /// between devices, so this never syncs.
    #[serde(default)]
    pub new_mail_account: Option<i64>,
    /// How many days a link to a file sent by link works, or 0 for as long as the file is
    /// kept. A server that limits links shortens it.
    #[serde(default = "default_link_expiry_days")]
    pub link_expiry_days: u32,
    /// A file sent by link asks for a password, which the sender passes on another way.
    #[serde(default)]
    pub link_password: bool,
    #[serde(default)]
    pub load_remote_images: bool,
    /// Exceptions to blocking remote images, shared by all accounts.
    #[serde(default)]
    pub remote_image_senders: crate::remote_images::RemoteImageRules,
    /// When an unread message the user opens counts as read.
    #[serde(default)]
    pub mark_read: MarkRead,
    /// What the reader shows once the open message has left the list.
    #[serde(default)]
    pub after_removal: AfterRemoval,
    /// How messages show when they open.
    #[serde(default)]
    pub message_view: MessageView,
    /// Where a message's files show in the reader.
    #[serde(default)]
    pub attachments_place: AttachmentsPlace,
    /// Plain-text mail shows in a fixed-width font. Each device keeps its own.
    #[serde(default = "default_plain_text_fixed_width")]
    pub plain_text_fixed_width: bool,
    /// Directory desktop save dialogs open in. An empty value follows the
    /// platform default. The path is deliberately not validated when stored:
    /// a saved location can be unavailable later, such as an unmounted network
    /// share, so downloads fall back to the platform default at save time
    /// rather than failing.
    #[serde(default)]
    pub download_directory: String,
    /// The AI server the app's AI features and translation by a model use
    /// (#241). Its key is in the system's credential store.
    #[serde(default)]
    pub ai: AiSettings,
    /// OAuth app registrations supplied by the user. These intentionally
    /// override the FLECTAR_*_DESKTOP_CLIENT_ID values bundled by a release.
    #[serde(default)]
    pub google_client_id: String,
    #[serde(default)]
    pub google_client_secret: String,
    #[serde(default)]
    pub ms_client_id: String,
    /// Only for Web-type Entra registrations; public (desktop) clients must
    /// leave this empty or Microsoft rejects the token request.
    #[serde(default)]
    pub ms_client_secret: String,
    /// Semantic-search embedding backend: "local" | "off". Local runs a small
    /// model on-device; off disables vector indexing (keyword search only).
    #[serde(default = "default_embedding_backend")]
    pub embedding_backend: String,
    /// Registry key of the local embedding model (see `embed::registry`).
    #[serde(default = "default_embedding_model")]
    pub embedding_model: String,
    /// When true, AI drafts are written in the user's learned voice.
    #[serde(default)]
    pub voice_drafting: bool,
    /// Distilled style profile learned from the user's sent mail (plain text).
    #[serde(default)]
    pub voice_profile: String,
    /// When the voice profile was last learned (ms epoch; 0 = never).
    #[serde(default)]
    pub voice_learned_at: i64,
    /// Remind of events before they start, on this device.
    #[serde(default = "default_true")]
    pub event_reminders: bool,
    /// How many minutes before they start the events kept here remind of
    /// them when they have no reminders of their own: the ones made here
    /// and the invitations answered from mail. 0 reminds as one starts.
    /// All-day events get none, as in other calendars.
    #[serde(default = "default_event_reminder_minutes")]
    pub default_reminders: Vec<i64>,
    /// How many minutes a snoozed reminder waits to show again.
    #[serde(default = "default_reminder_snooze_minutes")]
    pub reminder_snooze_minutes: i64,
    /// The sound reminders play: empty for the system's reminder sound, or
    /// "none".
    #[serde(default)]
    pub reminder_sound: String,
    /// Which invitations found in mail join the calendar before an answer.
    #[serde(default)]
    pub add_invitations: AddInvitations,
    /// Desktop notification on new mail.
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    /// Foreground provider refresh cadence in minutes. Push-capable providers
    /// may still deliver mail sooner; this controls the periodic backstop.
    #[serde(default = "default_sync_interval_minutes")]
    pub sync_interval_minutes: i64,
    /// Play a sound on new mail and when sending.
    #[serde(default = "default_true")]
    pub sound_enabled: bool,
    #[serde(flatten)]
    pub background: BackgroundSettings,
    /// After selecting a thread with `x`, move the cursor to the next row. Off
    /// makes `x` toggle in place (Gmail-style), leaving the cursor put.
    #[serde(default = "default_true")]
    pub select_advance: bool,
    /// Automatic Marketing/News/Social/Pitch categorization at sync time.
    #[serde(default = "default_true")]
    pub auto_labels_enabled: bool,
    /// When true, mail that no routing rule catches is sorted into a category by
    /// the AI classifier (using `ai_category_prompt`) instead of the built-in
    /// heuristic. Off, or with no API key, falls back to the heuristic.
    #[serde(default)]
    pub ai_categorize: bool,
    /// Natural-language description of the categories, fed to the AI classifier.
    /// Empty uses a built-in default prompt.
    #[serde(default)]
    pub ai_category_prompt: String,
    /// Compound workflows matched by the AI. The model only returns rule ids;
    /// every mailbox mutation comes from this explicit, user-owned allow-list.
    #[serde(default)]
    pub ai_automation_rules: Vec<AiAutomationRule>,
    /// Group the thread list under date headers (Today / Yesterday / …).
    #[serde(default = "default_true")]
    pub group_by_date: bool,
    /// When true, compose "To" autocomplete suggests contacts from every account;
    /// off (default) scopes suggestions to the account you're sending from.
    #[serde(default)]
    pub contact_suggest_all_accounts: bool,
    /// Learn addresses from messages the user sends so they can be offered as
    /// compose suggestions. These remain local suggestions until explicitly
    /// promoted to the address book.
    #[serde(default = "default_true")]
    pub collect_outgoing_contacts: bool,
    /// Learn human senders from received mail. Off by default because inboxes
    /// contain newsletters, receipts, and unsolicited mail that should not
    /// silently become part of the user's people data.
    #[serde(default)]
    pub collect_incoming_contacts: bool,
    /// Include locally learned people alongside saved contacts in compose and
    /// contact-aware search suggestions.
    #[serde(default = "default_true")]
    pub suggest_learned_contacts: bool,
    /// Underline misspelled words in messages being written.
    #[serde(default = "default_true")]
    pub spelling_enabled: bool,
    /// The languages spelling is checked in, as dictionary names such as "en_US". `None`
    /// follows the system's languages; an empty list checks none.
    #[serde(default)]
    pub spelling_languages: Option<Vec<String>>,
    /// Show on the app icon how many unread messages in the Inboxes the
    /// new-mail notifications cover (see `notification_scope`): the Dock,
    /// the taskbar, a Linux dock or a phone's home screen.
    #[serde(default = "default_true")]
    pub unread_badge_enabled: bool,
    /// Show, copy and open links in mail without the query parameters
    /// senders add to track clicks (`message_links::without_tracking`).
    #[serde(default = "default_true")]
    pub remove_link_tracking: bool,
    /// Act on mail with keys that type a character, such as A to archive.
    /// People who press them by accident turn them off, as WCAG 2.1.4 asks
    /// of shortcuts that are a single character.
    #[serde(default = "default_true")]
    pub single_key_shortcuts: bool,
    /// The keys people gave actions in Settings > Keyboard shortcuts, by
    /// operating system ("linux", "macos", "windows", "android", "ios",
    /// "ohos") and then by action. Each key is the parts `slint::Keys`
    /// builds from, such as `["Control", "Shift", "r"]`. An action missing
    /// here has its default keys; one with an empty list has none. Keys
    /// differ between systems, so each device reads and changes only its
    /// own system's entry, and sync carries all of them.
    #[serde(default)]
    pub keyboard_shortcuts:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<Vec<String>>>>,
    /// Ask GitHub once a day whether a newer release is out. Only builds made
    /// for direct download ask; app stores and package managers update the
    /// app themselves.
    #[serde(default = "default_true")]
    pub check_for_updates: bool,
    /// The address this device gave flectar.com for news about Flectar Mail
    /// ([`crate::product_news`]), or empty.
    #[serde(default)]
    pub news_address: String,
    /// Which incoming mail raises a desktop notification: "important" (mail that
    /// lands in the Important tab, the default and historical behavior), "all"
    /// (every incoming inbox message), or "tabs" (only the tabs named in
    /// `notification_tabs`). The master `notifications_enabled` toggle gates all
    /// three.
    #[serde(default = "default_notification_scope")]
    pub notification_scope: String,
    /// Route keys whose mail notifies when `notification_scope` is "tabs":
    /// "important", "other", "split:<id>", or "label:<id>" (the same keys stored
    /// in `threads.routed_tab`).
    #[serde(default)]
    pub notification_tabs: Vec<String>,
    /// On the desktop, a click on a new-mail notification opens the
    /// conversation in a window of its own instead of bringing the main
    /// window up. Off by default, which keeps the main window's behavior.
    #[serde(default)]
    pub notification_open_in_window: bool,
    /// Rich signatures. An account may own several; the composer picks one by
    /// mode via `signature_defaults` (or a manual override).
    #[serde(default)]
    pub signature_list: Vec<Signature>,
    /// Which signature each account defaults to, keyed by stringified account id.
    #[serde(default)]
    pub signature_defaults: std::collections::HashMap<String, SignatureDefaults>,
    /// Per-account theme override ("snow" | "carbon" | "system"), keyed by
    /// stringified account id. Missing = follow the global `theme`.
    #[serde(default)]
    pub account_themes: std::collections::HashMap<String, String>,
    /// Show which account each mail-list row belongs to with a color marker.
    #[serde(default)]
    pub show_account_badges: bool,
    /// Leave Spam and Trash out of a collapsed account's unread count. Open
    /// accounts still show each folder's own count.
    #[serde(default)]
    pub exclude_spam_trash_from_account_unread: bool,
    /// Flectar Mail Sync carries passwords and sign-ins between the user's
    /// devices too, end-to-end encrypted, so accounts arrive signed in.
    #[serde(default = "default_true")]
    pub sync_sign_ins: bool,
    /// Per-account marker color (hex), keyed by stringified account id.
    /// Missing = the UI derives a stable hue from the address.
    #[serde(default)]
    pub account_colors: std::collections::HashMap<String, String>,
    /// Optional local groups such as Personal and Work. An account may belong
    /// to at most one profile; provider state is never affected.
    #[serde(default)]
    pub mail_profiles: Vec<MailProfile>,
    /// Searches kept in the sidebar, in its order.
    #[serde(default)]
    pub saved_searches: Vec<SavedSearch>,
    /// The folders of mail kept on this device that are at the top of the
    /// sidebar, as an account's settings have its own. They stay on this
    /// device, as that mail does.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub device_favorite_folders: std::collections::BTreeMap<String, i64>,
    /// The profile whose accounts the mail view shows. `None` shows every
    /// account. Never names a deleted or empty profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_mail_profile: Option<String>,
    /// What AI agents on this computer may do with mail through the local
    /// MCP server. Off until the user turns it on.
    #[serde(default)]
    pub agent_access: AgentAccess,
    /// Translating messages (#240). Off until the user picks a service.
    #[serde(default)]
    pub translation: TranslationSettings,
    /// The proxy the app's connections go through (#250).
    #[serde(default)]
    pub proxy: crate::net::proxy::ProxySettings,
}

/// The AI server (#241): any server with the OpenAI chat API, on this
/// device, such as Ollama or LM Studio, or hosted. Nothing is preset, and AI
/// features stay off while the address or the model is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSettings {
    /// The server's address, such as http://localhost:11434/v1.
    pub url: String,
    /// The model it runs, as the server names it.
    pub model: String,
    /// The user's own instructions, run on selected text or a draft.
    pub prompts: Vec<AiPrompt>,
}

/// An instruction the user saved, such as "Make it shorter".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiPrompt {
    pub name: String,
    pub instruction: String,
}

impl AiSettings {
    /// A server and a model are set, so AI features can run. Never in a build
    /// without them, whatever the saved or imported settings say.
    pub fn ready(&self) -> bool {
        crate::ai::offered() && !self.url.trim().is_empty() && !self.model.trim().is_empty()
    }
}

/// What the AI server answered about selected text (#241).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAnswer {
    pub text: String,
    /// Links, addresses and phone numbers the answer has and the selected
    /// text doesn't.
    pub unverified: Vec<String>,
}

/// How messages are translated (#240). The services' keys are in the
/// system's credential store, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TranslationSettings {
    /// "deepl", "microsoft", "google", "libretranslate" or "model", the AI server in
    /// `Settings::ai`, or "" while none is set up.
    pub service: String,
    /// The language messages are translated into, as a language tag such as
    /// "de" or "pt-BR". "" follows the app's language.
    pub target: String,
    /// Offer to translate a message in a language the user doesn't read.
    pub offer: bool,
    /// Languages translated as soon as a message opens, and languages never
    /// offered, as primary language subtags. A language is on one list at
    /// most.
    pub always: Vec<String>,
    pub never: Vec<String>,
    /// The LibreTranslate server's address.
    pub libretranslate_url: String,
    /// The Azure resource region for Microsoft Translator, or "" for a global
    /// resource.
    pub microsoft_region: String,
    /// The language a message being written was last translated into.
    pub compose_target: String,
}

impl Default for TranslationSettings {
    fn default() -> Self {
        TranslationSettings {
            service: String::new(),
            target: String::new(),
            offer: true,
            always: Vec::new(),
            never: Vec::new(),
            libretranslate_url: String::new(),
            microsoft_region: String::new(),
            compose_target: String::new(),
        }
    }
}

/// What AI agents may see and do through `flectar-mail mcp`, the same for
/// every agent. Reading is the only right that comes with access itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentAccess {
    pub enabled: bool,
    /// Accounts agents can't see.
    pub hidden_accounts: Vec<i64>,
    /// Folders agents can't see.
    pub hidden_folders: Vec<i64>,
    /// Spam and Trash folders agents can see. They're hidden otherwise, since
    /// junk mail is where hostile instructions are most likely to be.
    pub shown_folders: Vec<i64>,
    /// Write drafts for the user to review and send. Agents never send them.
    pub can_write_drafts: bool,
    /// Attach files from the user's computer to the drafts that agents
    /// write. Settings saved before this switch existed read it as off.
    pub can_attach_files: bool,
    /// Save the attachments of messages as new files on this computer.
    pub can_save_attachments: bool,
    /// Mark messages read or unread, flagged or not.
    pub can_mark: bool,
    /// Move messages between folders, to the archive or to the trash.
    pub can_move: bool,
    /// Add and remove labels.
    pub can_label: bool,
    /// Send drafts, each one approved in the app first.
    pub can_send: bool,
    /// Write rules and changes to rules, each one saved by the user in the
    /// app first. Settings saved before this switch existed read it as off.
    pub can_write_rules: bool,
}

impl AgentAccess {
    /// Whether agents can see the account `account_id`.
    pub fn shows_account(&self, account_id: i64) -> bool {
        self.enabled && !self.hidden_accounts.contains(&account_id)
    }

    /// Whether agents can see `folder`.
    pub fn shows_folder(&self, folder: &FolderInfo) -> bool {
        if !self.shows_account(folder.account_id) || self.hidden_folders.contains(&folder.id) {
            return false;
        }
        let hidden_by_role = matches!(folder.role.as_deref(), Some(roles::SPAM | roles::TRASH));
        !hidden_by_role || self.shown_folders.contains(&folder.id)
    }
}

/// A named, rich-HTML signature belonging to one account.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signature {
    pub id: String,
    pub account_id: i64,
    pub name: String,
    /// Rich body (sanitized HTML; same markup the composer emits).
    pub html: String,
}

/// Per-account default signature choice, Gmail-style: one for new mail, one for
/// replies/forwards. `None` means "no signature".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureDefaults {
    #[serde(default)]
    pub new_id: Option<String>,
    #[serde(default)]
    pub reply_id: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Fifteen minutes, as in most calendars.
fn default_event_reminder_minutes() -> Vec<i64> {
    vec![15]
}

fn default_reminder_snooze_minutes() -> i64 {
    5
}

fn default_sync_interval_minutes() -> i64 {
    5
}

fn default_embedding_backend() -> String {
    "local".into()
}
fn default_embedding_model() -> String {
    crate::embed::DEFAULT_MODEL.into()
}
fn default_language() -> String {
    "system".into()
}
fn default_notification_scope() -> String {
    "important".into()
}
fn default_workspace_layout() -> String {
    "default".into()
}
pub const MIN_WORKSPACE_LIST_PANE_WIDTH: i64 = 390;
pub const MAX_WORKSPACE_LIST_PANE_WIDTH: i64 = 8192;
/// The narrowest a look lets it be, and the widest (ui/components/sidebar-pane.slint).
pub const MIN_WORKSPACE_SIDEBAR_WIDTH: i64 = 200;
pub const MAX_WORKSPACE_SIDEBAR_WIDTH: i64 = 560;

fn default_workspace_list_pane_width() -> i64 {
    MIN_WORKSPACE_LIST_PANE_WIDTH
}

pub fn normalized_workspace_list_pane_width(width: i64) -> i64 {
    width.clamp(MIN_WORKSPACE_LIST_PANE_WIDTH, MAX_WORKSPACE_LIST_PANE_WIDTH)
}

pub fn normalized_workspace_sidebar_width(width: i64) -> i64 {
    width.clamp(MIN_WORKSPACE_SIDEBAR_WIDTH, MAX_WORKSPACE_SIDEBAR_WIDTH)
}

/// New installs draw the window frame themselves; a saved choice is kept.
fn default_window_frame() -> String {
    "integrated".into()
}
fn default_compose_font() -> String {
    "default".into()
}
fn default_compose_text_size() -> String {
    "normal".into()
}

/// Links to files sent by link work for 30 days, as Mail Drop's do.
fn default_link_expiry_days() -> u32 {
    30
}

/// Unknown values, including those written by newer versions, fall back to
/// the platform frame so a window can never start without any controls.
pub fn normalized_window_frame(frame: &str) -> &'static str {
    match frame {
        "integrated" => "integrated",
        _ => "system",
    }
}

/// Presentation preferences read before the main window is first shown.
#[derive(Debug, Default, Clone)]
pub struct StartupPresentation {
    pub workspace_list_pane_width: Option<i64>,
    pub workspace_sidebar_width: Option<i64>,
    pub window_frame: Option<String>,
    /// `None` when saved settings couldn't be read, or there are none yet in
    /// a store that exists.
    pub hide_from_screen_sharing: Option<bool>,
    /// Resolved before the tray or the main window is shown.
    pub background: BackgroundSettings,
    pub app_icon: AppIcon,
    /// Whether the first mail list, and the cached one shown before it,
    /// group conversations.
    pub grouping: MailGrouping,
    /// Where the first sidebar, and the cached one shown before it, shows
    /// each built-in mailbox (#665).
    pub sidebar_views: SidebarViews,
    /// All the saved settings, when they read as a whole, so the first frame
    /// already shows the chosen look (#793). Normal startup loads them again.
    pub settings: Option<Settings>,
}
fn default_theme_preset() -> String {
    "default".into()
}

/// The least and the most a message being written is zoomed to, in percent.
pub const MIN_COMPOSE_ZOOM: u16 = 100;
pub const MAX_COMPOSE_ZOOM: u16 = 200;

fn default_compose_zoom() -> u16 {
    MIN_COMPOSE_ZOOM
}

fn default_preview_lines() -> u8 {
    1
}

fn default_swipe_left() -> SwipeAction {
    SwipeAction::Archive
}

fn default_swipe_right() -> SwipeAction {
    SwipeAction::ToggleRead
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: "system".into(),
            message_appearance: MessageAppearance::default(),
            original_message_colors: false,
            reduce_motion: ReduceMotion::default(),
            interface_text_size: InterfaceTextSize::default(),
            compose_zoom: default_compose_zoom(),
            toolbar_names: ToolbarNames::default(),
            corners: Corners::default(),
            look: Look::default(),
            pause_downloads_when_metered: false,
            read_receipts: ReadReceiptPolicy::default(),
            empty_trash_after_days: 0,
            empty_junk_after_days: 0,
            theme_preset: default_theme_preset(),
            custom_theme: CustomTheme::default(),
            show_avatars: true,
            group_mail_by_date: true,
            list_density: ListDensity::Comfortable,
            preview_lines: default_preview_lines(),
            swipe_left_action: default_swipe_left(),
            swipe_right_action: default_swipe_right(),
            show_tabs: true,
            conversation_view: true,
            keep_messages_open: false,
            workspace_layout: default_workspace_layout(),
            workspace_list_pane_width: default_workspace_list_pane_width(),
            list_pane_width_before_table: None,
            workspace_sidebar_width: None,
            window_frame: default_window_frame(),
            hide_from_screen_sharing: false,
            monochrome_sidebar_icons: false,
            sidebar_views: SidebarViews::default(),
            app_icon: AppIcon::default(),
            language: "system".into(),
            time_format: TimeFormat::default(),
            first_weekday: FirstWeekday::default(),
            undo_send_seconds: 10,
            compose_font: default_compose_font(),
            compose_text_size: default_compose_text_size(),
            compose_in_window: false,
            compose_markdown: false,
            reply_under_message: false,
            send_and_archive: false,
            show_quote_in_replies: false,
            new_mail_account: None,
            link_expiry_days: default_link_expiry_days(),
            link_password: false,
            load_remote_images: false,
            remote_image_senders: Default::default(),
            mark_read: MarkRead::Immediately,
            after_removal: AfterRemoval::Next,
            message_view: MessageView::Original,
            attachments_place: AttachmentsPlace::Below,
            plain_text_fixed_width: default_plain_text_fixed_width(),
            download_directory: String::new(),
            google_client_id: String::new(),
            google_client_secret: String::new(),
            ms_client_id: String::new(),
            ms_client_secret: String::new(),
            embedding_backend: default_embedding_backend(),
            embedding_model: default_embedding_model(),
            voice_drafting: false,
            voice_profile: String::new(),
            voice_learned_at: 0,
            event_reminders: true,
            default_reminders: default_event_reminder_minutes(),
            reminder_snooze_minutes: default_reminder_snooze_minutes(),
            reminder_sound: String::new(),
            add_invitations: AddInvitations::default(),
            notifications_enabled: true,
            sync_interval_minutes: default_sync_interval_minutes(),
            sound_enabled: true,
            background: BackgroundSettings::default(),
            select_advance: true,
            auto_labels_enabled: true,
            ai_categorize: false,
            ai_category_prompt: String::new(),
            ai_automation_rules: Vec::new(),
            group_by_date: true,
            contact_suggest_all_accounts: false,
            collect_outgoing_contacts: true,
            collect_incoming_contacts: false,
            suggest_learned_contacts: true,
            spelling_enabled: true,
            spelling_languages: None,
            unread_badge_enabled: true,
            remove_link_tracking: true,
            single_key_shortcuts: true,
            keyboard_shortcuts: std::collections::BTreeMap::new(),
            check_for_updates: true,
            news_address: String::new(),
            notification_scope: default_notification_scope(),
            notification_tabs: Vec::new(),
            notification_open_in_window: false,
            signature_list: Vec::new(),
            signature_defaults: std::collections::HashMap::new(),
            account_themes: std::collections::HashMap::new(),
            show_account_badges: false,
            exclude_spam_trash_from_account_unread: false,
            sync_sign_ins: true,
            account_colors: std::collections::HashMap::new(),
            mail_profiles: Vec::new(),
            saved_searches: Vec::new(),
            device_favorite_folders: std::collections::BTreeMap::new(),
            active_mail_profile: None,
            agent_access: AgentAccess::default(),
            translation: TranslationSettings::default(),
            ai: AiSettings::default(),
            proxy: crate::net::proxy::ProxySettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingStatus {
    /// Whether the local embedding backend is enabled.
    pub enabled: bool,
    /// Active model registry key.
    pub model: String,
    /// Messages with a cached body (embedding candidates).
    pub total: i64,
    /// Messages embedded for the active model.
    pub embedded: i64,
    /// Messages queued for embedding.
    pub pending: i64,
    /// Whether the model is loaded and the index is serving.
    pub ready: bool,
}

/// One retrieved source behind a RAG answer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskCitation {
    pub message_id: i64,
    pub thread_id: i64,
    pub subject: String,
    pub from: String,
    pub date: i64,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskResult {
    pub answer: String,
    pub citations: Vec<AskCitation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiStatus {
    /// A server and a model are set.
    pub configured: bool,
    pub url: String,
    pub model: String,
    /// A key for the server is saved.
    pub key_saved: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    pub id: i64,
    pub account_id: i64,
    pub message_id: Option<i64>,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub description: Option<String>,
    pub attendees: Vec<EventAttendee>,
    pub join_url: Option<String>,
    /// The event's web page (its URL property), when it has one.
    pub url: Option<String>,
    /// Our response to the invite: ACCEPTED | TENTATIVE | DECLINED.
    pub rsvp_status: Option<String>,
    /// Created in Flectar Mail, rather than received from a calendar server
    /// or an incoming invitation. This records origin, not editing rights.
    pub is_local: bool,
    /// The user's event on a writable calendar, regardless of which client
    /// created it. Set by [`crate::Core::list_events`].
    #[serde(default)]
    pub editable: bool,
    /// An event the user may delete, including one made in another client.
    /// Removing a cancelled invitation is a separate action.
    #[serde(default)]
    pub deletable: bool,
    /// CalDAV collection this event syncs with; None = local-only.
    pub calendar_id: Option<i64>,
    /// Raw RRULE when the event repeats (UI badges "repeats").
    pub rrule: Option<String>,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub all_day: bool,
    pub status: Option<String>,
    pub method: Option<String>,
    /// The user is among its guests and doesn't organize it, so it is theirs
    /// to answer. Set by [`crate::Core::list_events`].
    #[serde(default)]
    pub invited: bool,
    /// An invitation the user may answer: in a shared mailbox, for its owner,
    /// one that its server lets them answer and tells the organizer of, or
    /// that they can answer by mail. In a calendar of an `owner`, for them,
    /// one that its server does both for. Set by
    /// [`crate::Core::list_events`].
    #[serde(default)]
    pub answerable: bool,
    /// An event that someone else cancelled, which the user may take out of
    /// its calendar. Set by [`crate::Core::list_events`].
    #[serde(default)]
    pub removable: bool,
    /// Someone else's private event, of which their server shows its time
    /// alone (draft-ietf-calext-jscalendarbis, `privacy`). Set by
    /// [`crate::Core::list_events`].
    #[serde(default)]
    pub private: bool,
    /// Whose calendar it is in, by name, when someone shares that with the
    /// user on a JMAP server (see [`Calendar::owner`]): what it says of an
    /// invitation, an answer or an organizer is of them. Set by
    /// [`crate::Core::list_events`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// For one occurrence of a repeating event, as the calendar lists it: the
    /// start the series gives it, which names it (its RECURRENCE-ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<i64>,
}

/// Whether the guests of a meeting hear that it is deleted (see
/// [`crate::Core::cancellation_notice`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CancellationNotice {
    /// It has no guests but the user.
    #[default]
    NoGuests,
    /// Its calendar server tells them.
    Told,
    /// Nobody tells them.
    NotTold,
    /// Only the server knows, or some of them hear of it.
    MayBeTold,
}

/// How a calendar connection reaches its server. An account holds at most
/// one Google, Microsoft or JMAP connection, which signs in as the account
/// does, and any number of CalDAV connections with their own username and
/// app password (for example a shared mailbox's calendar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CalendarConnectionKind {
    /// Google Calendar over CalDAV, enumerated with the Calendar API.
    Google,
    /// Any CalDAV server.
    Generic,
    /// Outlook and Microsoft 365 over Microsoft Graph.
    Microsoft,
    /// A JMAP account's server, which offers its calendars
    /// (draft-ietf-jmap-calendars). It comes and goes with that offer.
    Jmap,
    /// An Exchange account's mailbox, whose calendars sync over Exchange Web
    /// Services as its mail does (#809). It comes and goes with the account.
    Exchange,
    /// A calendar published on the web as a file (#258), of this device
    /// (account 0) rather than of an account. It is only read.
    Subscription,
}

impl CalendarConnectionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Generic => "generic",
            Self::Microsoft => "microsoft",
            Self::Jmap => "jmap",
            Self::Exchange => "exchange",
            Self::Subscription => "subscription",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "google" => Some(Self::Google),
            "generic" => Some(Self::Generic),
            "microsoft" => Some(Self::Microsoft),
            "jmap" => Some(Self::Jmap),
            "exchange" => Some(Self::Exchange),
            "subscription" => Some(Self::Subscription),
            _ => None,
        }
    }
}

/// Who a calendar belongs to that someone else shares with an account.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CalendarOwner {
    /// What their server calls them, a person or a team.
    pub name: String,
    /// The address their server sends and answers invitations from, if it
    /// does for them.
    pub address: Option<String>,
}

/// A calendar collection synced through one connection.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Calendar {
    pub id: i64,
    pub account_id: i64,
    pub connection_id: i64,
    /// The owning connection's kind.
    pub kind: CalendarConnectionKind,
    pub url: String,
    pub display_name: Option<String>,
    pub color: Option<String>,
    /// The user chose the color here, and the calendar's server doesn't have
    /// it.
    pub color_here: bool,
    pub read_only: bool,
    /// The user may change its events and not take any out, as its CalDAV
    /// server says (see [`crate::caldav::discovery::Rights`]).
    pub keeps_events: bool,
    /// Another's calendar, shared with the user, as its CalDAV server says
    /// (see [`crate::caldav::discovery::Rights`]) or as the user's role at
    /// Google does, or on a JMAP server one of a shared mailbox or of an
    /// `owner`. The user's own meetings there are their guests' copies.
    pub shared_in: bool,
    /// Whose it is, on a JMAP server where someone shares it with the user
    /// whose mailbox isn't open here.
    pub owner: Option<CalendarOwner>,
    /// The user may write only events without guests there: in another's
    /// calendar on a JMAP server that lets them write their own events alone
    /// (`mayWriteOwn` without `mayWriteAll`, draft-ietf-jmap-calendars
    /// section 4), as every meeting in it is its owner's.
    pub plain_events_only: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub last_synced_at: Option<i64>,
}

/// A calendar server connected to an account, shown in account settings.
/// Events created in its calendars use the account's address as organizer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarConnection {
    pub id: i64,
    pub account_id: i64,
    pub kind: CalendarConnectionKind,
    pub base_url: String,
    pub username: String,
    pub enabled: bool,
    pub last_error: Option<String>,
    /// Display names of the connection's calendars, in sidebar order.
    pub calendars: Vec<String>,
    /// A CalDAV server syncing the calendars that the account's JMAP server
    /// offers, which the user can switch to (see
    /// [`crate::Core::use_jmap_calendars`]).
    pub switches_to_jmap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventAttendee {
    pub email: String,
    pub name: Option<String>,
    /// NEEDS-ACTION | ACCEPTED | TENTATIVE | DECLINED
    pub partstat: Option<String>,
    /// When the attendee wrote their newest answer to the user's invitation
    /// (its DTSTAMP), so an older answer read later doesn't replace it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<i64>,
    /// How they are invited, when not as a required guest: OPT-PARTICIPANT,
    /// NON-PARTICIPANT or CHAIR (RFC 5545 ROLE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// What they are, when not a person: GROUP, RESOURCE, ROOM or UNKNOWN
    /// (RFC 5545 CUTYPE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutype: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEventArgs {
    pub account_id: i64,
    /// Target calendar collection; None = account's default (or local-only).
    #[serde(default)]
    pub calendar_id: Option<i64>,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub join_url: Option<String>,
    pub starts_at: i64,
    pub ends_at: i64,
    #[serde(default)]
    pub all_day: bool,
    /// Each is invited once: by the server of the event's calendar when it
    /// invites guests itself (a CalDAV server that schedules, or Exchange),
    /// else by mail (ICS METHOD:REQUEST).
    #[serde(default)]
    pub attendees: Vec<Address>,
    /// A link the event keeps (RFC 5545 URL): a web address, or the `mid:`
    /// address of the message it was made from (see [`crate::mid_url`]).
    #[serde(default)]
    pub url: Option<String>,
}

/// What an event made from a message starts with (#260), for the user to
/// change before saving it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventFromMessage {
    /// The message's account, whose calendar the event goes to first.
    pub account_id: i64,
    /// Its subject without reply and forward markers or tags.
    pub title: String,
    /// Its sender and recipients to invite, without the user's own
    /// addresses. Never its Bcc, and nobody for mail a mailing list or a
    /// program sent, which goes to many or comes from no one to invite.
    pub people: Vec<Address>,
    /// What its sender wrote, without quotes and the signature, cut short
    /// at a line once it's long.
    pub notes: String,
    /// When it was sent, in ms since the epoch: the day words in it such as
    /// "tomorrow" count from.
    pub sent_at: i64,
    /// Its `mid:` address (RFC 2392), which the event keeps to lead back to
    /// it. None for a message without a Message-ID.
    pub link: Option<String>,
}

/// What an email template made from a message starts with (#1668), for the
/// user to change before saving it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateFromMessage {
    /// Its subject without reply and forward markers or tags.
    pub subject: String,
    /// What its sender wrote, without quotes and the signature.
    pub body: String,
    /// The message has formatting, pictures or files, which a template, being
    /// text, can't keep.
    pub leaves_out: bool,
}

/// The stored message a `mid:` link names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedMessage {
    pub account_id: i64,
    pub thread_id: i64,
    pub message_id: i64,
}

/// What a message's calendar does with its event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InvitationKind {
    /// An invitation, or an update of one.
    Request,
    /// The organizer cancelled the event, or some of its occurrences.
    Cancel,
    /// An attendee's answer to an event the user organizes.
    Reply,
    /// An attendee proposes a change.
    Counter,
    /// The organizer turns down a proposed change.
    DeclineCounter,
    /// An event to add, with nothing to answer.
    Publish,
    /// An attendee asks for the invitation again.
    Refresh,
}

/// A message's calendar as the card above the message shows it (#228): the
/// message's own version of the event, set against the user's calendar now.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvitationCard {
    pub kind: InvitationKind,
    pub title: Option<String>,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub all_day: bool,
    /// The event repeats.
    pub repeats: bool,
    /// The message is about one occurrence of an event that repeats.
    pub occurrence: bool,
    /// That occurrence's RECURRENCE-ID, which answers it alone.
    pub recurrence_id: Option<i64>,
    pub location: Option<String>,
    pub join_url: Option<String>,
    pub organizer: Option<Address>,
    /// The guests and their answers, as the message lists them.
    pub attendees: Vec<EventAttendee>,
    /// The event in the user's calendar, while it is there.
    pub event_id: Option<i64>,
    /// The user's answer, as their calendar has it.
    pub my_answer: Option<String>,
    /// The user's address the invitation names. None when they aren't on
    /// its guest list, such as for a forwarded invitation.
    pub invited_as: Option<String>,
    /// The user organizes the event.
    pub organized: bool,
    /// Whose invitation it is, in a shared mailbox: its owner's, by the name
    /// the guest list has for them, or else by the mailbox's address. They
    /// are then who is invited, organizes the event or answered it here.
    pub owner: Option<Address>,
    /// The user may answer it (see [`CalendarEvent::answerable`]).
    pub answerable: bool,
    /// The user may take the event out of the calendar that has it, once it
    /// is cancelled.
    pub removable: bool,
    /// The calendar has a newer version of the event than this message.
    pub out_of_date: bool,
    /// The message would change or cancel an event the calendar has, From
    /// its organizer, but that From wasn't confirmed (the message has no
    /// sender verification). The calendar keeps its version until the user
    /// trusts the message (`Core::trust_invitation`).
    pub unconfirmed: bool,
    /// The event is cancelled.
    pub cancelled: bool,
    /// For an answer: who answered, and how.
    pub answer: Option<EventAttendee>,
    /// The message is in Spam or Trash, or from a blocked sender. Its card
    /// shows, but nothing is answered from it until it is moved out.
    pub kept_out: bool,
    /// The titles of the other events at the same time of whoever is
    /// invited: the user, or the owner of a shared mailbox on a JMAP server.
    /// Empty for one that its owner keeps private.
    pub conflicts: Vec<String>,
    /// How many other events the message's calendar holds, such as the other
    /// tickets of an order. Adding the event adds them too.
    pub more_events: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RsvpEventArgs {
    pub event_id: i64,
    /// accepted | tentative | declined
    pub response: String,
    /// A note to the organizer, sent with the answer.
    #[serde(default)]
    pub comment: Option<String>,
    /// Tell the organizer. Off records the answer quietly, where the
    /// calendar server lets that be chosen.
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Answer one occurrence of a repeating event, the one with this
    /// RECURRENCE-ID (ms since the epoch, UTC), instead of the whole event.
    #[serde(default)]
    pub occurrence: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateEventArgs {
    pub event_id: i64,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub join_url: Option<String>,
    pub starts_at: i64,
    /// Its end, or None for an event that has none, which takes no time
    /// (RFC 5545 §3.6.1).
    #[serde(default)]
    pub ends_at: Option<i64>,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub attendees: Vec<Address>,
    /// Tell the meeting's guests of the change by mail, those no calendar
    /// server tells (see [`crate::Core::update_event`]).
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Edit one occurrence of a repeating event, the one with this
    /// RECURRENCE-ID (ms since the epoch, UTC), with the fields above as
    /// that occurrence is to read.
    #[serde(default)]
    pub occurrence: Option<i64>,
    /// With `occurrence`, edit every event of the series as that one was
    /// edited: the series moves as far as it did and takes the fields that
    /// changed, and events changed on their own keep their own changes.
    #[serde(default)]
    pub series: bool,
}

// Deliberately no `Debug`: it would print the CalDAV app password.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectCaldavArgs {
    pub account_id: i64,
    /// The CalDAV connection to change; None adds a new one.
    #[serde(default)]
    pub connection_id: Option<i64>,
    /// A server address, or one calendar's own address.
    pub url: String,
    #[serde(default)]
    pub username: String,
    /// Required for a new connection; an empty one keeps the saved password.
    #[serde(default)]
    pub password: Option<String>,
}

/// Standard folder roles.
pub mod roles {
    pub const INBOX: &str = "inbox";
    pub const ARCHIVE: &str = "archive";
    pub const SENT: &str = "sent";
    pub const DRAFTS: &str = "drafts";
    pub const TRASH: &str = "trash";
    pub const SPAM: &str = "spam";
    pub const ALL: &str = "all";
    pub const SNOOZED: &str = "snoozed";
    /// Where a JMAP server keeps a message it holds to send later.
    pub const SCHEDULED: &str = "scheduled";

    /// The names of the folder that is the archive of an account whose server
    /// marks none, the one to make first.
    pub const ARCHIVE_NAMES: [&str; 2] = ["Archive", "Archives"];

    pub fn names_archive(name: &str) -> bool {
        ARCHIVE_NAMES
            .iter()
            .any(|archive| name.eq_ignore_ascii_case(archive))
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_listed_by_their_name_then_their_owner_then_their_address() {
        assert_eq!(
            account_label(Some("Shop"), Some("Ada Lovelace"), "ada@example.com"),
            "Shop"
        );
        assert_eq!(
            account_label(None, Some("Ada Lovelace"), "ada@example.com"),
            "Ada Lovelace"
        );
        assert_eq!(
            account_label(Some("  "), Some(""), "ada@example.com"),
            "ada@example.com"
        );
        assert_eq!(
            account_label(None, None, "ada@example.com"),
            "ada@example.com"
        );
    }

    #[test]
    fn typed_account_names_are_kept_on_one_line() {
        assert_eq!(clean_account_name("  Office  ").as_deref(), Some("Office"));
        assert_eq!(
            clean_account_name("Corner\n shop\t2").as_deref(),
            Some("Corner shop 2")
        );
        assert_eq!(clean_account_name(" \n "), None);
        assert_eq!(clean_account_name(""), None);
    }

    #[test]
    fn action_kind_string_roundtrip() {
        let kinds = [
            ActionKind::MarkRead,
            ActionKind::MarkUnread,
            ActionKind::Star,
            ActionKind::Unstar,
            ActionKind::Archive,
            ActionKind::Unarchive,
            ActionKind::Trash,
            ActionKind::DeletePermanently,
            ActionKind::Spam,
            ActionKind::NotSpam,
            ActionKind::Move,
            ActionKind::Copy,
            ActionKind::Snooze,
            ActionKind::Unsnooze,
            ActionKind::AddLabel,
            ActionKind::RemoveLabel,
        ];
        for k in kinds {
            assert_eq!(ActionKind::parse(k.as_str()), Some(k), "roundtrip {k:?}");
        }
        assert_eq!(ActionKind::parse("bogus"), None);
    }

    #[test]
    fn provider_string_roundtrip() {
        for p in [Provider::Generic, Provider::Gmail, Provider::Microsoft] {
            assert_eq!(Provider::parse(p.as_str()), Some(p));
        }
        assert_eq!(Provider::parse("imap"), None);
    }

    #[test]
    fn mail_protocol_roundtrip_rejects_unknown_values() {
        for protocol in [
            MailProtocol::Gmail,
            MailProtocol::Imap,
            MailProtocol::Jmap,
            MailProtocol::Pop3,
            MailProtocol::Local,
            MailProtocol::Exchange,
            MailProtocol::Graph,
        ] {
            assert_eq!(MailProtocol::parse(protocol.as_str()), Some(protocol));
        }
        assert_eq!(MailProtocol::parse("future"), None);
        assert_eq!(MailProtocol::parse("JMAP"), None);
    }

    #[test]
    fn auth_kind_roundtrip_rejects_unknown_values() {
        for kind in [AuthKind::Password, AuthKind::Oauth2, AuthKind::Device] {
            assert_eq!(AuthKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(AuthKind::parse("token"), None);
    }

    #[test]
    fn mark_read_choices_keep_their_names_and_waits() {
        use std::time::Duration;
        for choice in MarkRead::ALL {
            assert_eq!(MarkRead::parse(choice.as_str()), Some(choice));
            assert_eq!(serde_json::to_value(choice).unwrap(), choice.as_str());
        }
        for choice in AfterRemoval::ALL {
            assert_eq!(AfterRemoval::parse(choice.as_str()), Some(choice));
            assert_eq!(serde_json::to_value(choice).unwrap(), choice.as_str());
        }
        for choice in MessageView::ALL {
            assert_eq!(MessageView::parse(choice.as_str()), Some(choice));
            assert_eq!(serde_json::to_value(choice).unwrap(), choice.as_str());
        }
        for choice in AttachmentsPlace::ALL {
            assert_eq!(AttachmentsPlace::parse(choice.as_str()), Some(choice));
            assert_eq!(serde_json::to_value(choice).unwrap(), choice.as_str());
        }
        assert_eq!(MarkRead::parse("sometimes"), None);
        assert_eq!(MarkRead::Immediately.delay(), Some(Duration::ZERO));
        assert_eq!(
            MarkRead::AfterTwoSeconds.delay(),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            MarkRead::AfterFiveSeconds.delay(),
            Some(Duration::from_secs(5))
        );
        assert_eq!(MarkRead::Never.delay(), None);
    }

    #[test]
    fn ai_runs_with_a_server_and_a_model_in_a_build_that_has_it() {
        let ai = AiSettings {
            url: "http://localhost:1/v1".into(),
            model: "small".into(),
            ..Default::default()
        };
        assert_eq!(ai.ready(), crate::ai::offered());
    }

    /// A version that doesn't know "original" skips its field, and shows
    /// messages as they were before it was chosen.
    #[test]
    fn original_message_colors_leave_the_settings_readable_for_older_versions() {
        let mut settings = Settings::default();
        assert_eq!(settings.message_colors(), "system");
        for before in ["system", "light", "dark"] {
            assert!(settings.set_message_colors(before));
            assert!(settings.set_message_colors("original"));
            let stored = serde_json::to_value(&settings).unwrap();
            assert_eq!(stored["messageAppearance"], before);
            let back: Settings = serde_json::from_value(stored).unwrap();
            assert_eq!(back.message_colors(), "original");
        }
        assert!(!settings.set_message_colors("sepia"));
        assert_eq!(settings.message_colors(), "original", "nothing changed");
        assert!(settings.set_message_colors("light"));
        assert_eq!(settings.message_colors(), "light");
    }

    #[test]
    fn settings_serde_defaults_for_new_fields() {
        let s: Settings = serde_json::from_str(
            r#"{"theme":"snow","undoSendSeconds":5,"loadRemoteImages":false}"#,
        )
        .unwrap();
        assert!(s.notifications_enabled);
        assert!(s.auto_labels_enabled);
        assert!(s.signature_list.is_empty());
        assert!(s.remote_image_senders.is_empty());
        // Nothing is preset for AI: no server, no model.
        assert_eq!(s.ai, AiSettings::default());
        assert!(!s.ai.ready());
        assert!(s.show_avatars);
        assert_eq!(s.message_appearance, MessageAppearance::System);
        assert_eq!(s.reduce_motion, ReduceMotion::System);
        for motion in [
            ReduceMotion::System,
            ReduceMotion::On,
            ReduceMotion::Off,
            ReduceMotion::NoAnimations,
        ] {
            assert_eq!(ReduceMotion::parse(motion.as_str()), Some(motion));
        }
        assert_eq!(s.toolbar_names, ToolbarNames::Icons);
        for names in [ToolbarNames::Icons, ToolbarNames::Main, ToolbarNames::All] {
            assert_eq!(ToolbarNames::parse(names.as_str()), Some(names));
        }
        assert_eq!(s.interface_text_size, InterfaceTextSize::Default);
        assert_eq!(InterfaceTextSize::Default.factor(), 1.0);
        assert_eq!(s.compose_zoom, 100);
        for size in [
            InterfaceTextSize::Smaller,
            InterfaceTextSize::Default,
            InterfaceTextSize::Large,
            InterfaceTextSize::Larger,
            InterfaceTextSize::Largest,
        ] {
            assert_eq!(InterfaceTextSize::parse(size.as_str()), Some(size));
        }
        assert_eq!(s.corners, Corners::Default);
        for corners in [
            Corners::Square,
            Corners::Small,
            Corners::Default,
            Corners::Large,
            Corners::Larger,
        ] {
            assert_eq!(Corners::parse(corners.as_str()), Some(corners));
        }
        // Settings saved before looks existed show Flectar Mail's own.
        assert_eq!(s.look, Look::Flectar);
        for look in [Look::Flectar, Look::Omarchy] {
            assert_eq!(Look::parse(look.as_str()), Some(look));
            assert_eq!(serde_json::to_value(look).unwrap(), look.as_str());
        }
        // Settings saved before the choice existed take the safe default.
        assert_eq!(s.add_invitations, AddInvitations::Known);
        for adding in [
            AddInvitations::Everyone,
            AddInvitations::Known,
            AddInvitations::Answered,
        ] {
            assert_eq!(AddInvitations::parse(adding.as_str()), Some(adding));
        }
        assert_eq!(s.app_icon, AppIcon::Orange);
        assert!(s.group_mail_by_date);
        // Rows stay as they were before the list could be made denser.
        assert_eq!(s.list_density, ListDensity::Comfortable);
        assert_eq!(s.preview_lines, 1);
        for density in [ListDensity::Comfortable, ListDensity::Compact] {
            assert_eq!(ListDensity::parse(density.as_str()), Some(density));
        }
        assert_eq!(ListDensity::parse("cozy"), None);
        assert_eq!(s.swipe_left_action, SwipeAction::Archive);
        assert_eq!(s.swipe_right_action, SwipeAction::ToggleRead);
        for action in [
            SwipeAction::None,
            SwipeAction::Archive,
            SwipeAction::Trash,
            SwipeAction::ToggleRead,
            SwipeAction::ToggleStar,
            SwipeAction::Move,
            SwipeAction::Snooze,
            SwipeAction::Spam,
        ] {
            assert_eq!(SwipeAction::parse(action.as_str()), Some(action));
            assert_eq!(serde_json::to_value(action).unwrap(), action.as_str());
        }
        assert_eq!(SwipeAction::parse("reply"), None);
        assert!(s.show_tabs);
        assert!(s.conversation_view);
        // Messages are written over the mail until Settings says otherwise.
        assert!(!s.compose_in_window);
        assert!(!s.compose_markdown);
        assert!(!s.reply_under_message);
        assert!(!s.send_and_archive);
        assert!(!s.show_quote_in_replies);
        // New mail starts from the account the mail view shows.
        assert_eq!(s.new_mail_account, None);
        // One message is open at a time until Settings says otherwise.
        assert!(!s.keep_messages_open);
        // A notification opens the main window until Settings says otherwise.
        assert!(!s.notification_open_in_window);
        // New installs draw their own frame; a saved choice stays.
        assert_eq!(s.window_frame, "integrated");
        let saved: Settings = serde_json::from_str(
            r#"{"theme":"system","undoSendSeconds":10,"windowFrame":"system"}"#,
        )
        .unwrap();
        assert_eq!(saved.window_frame, "system");
        assert_eq!(s.workspace_layout, "default");
        assert_eq!(s.workspace_list_pane_width, MIN_WORKSPACE_LIST_PANE_WIDTH);
        assert_eq!(s.workspace_sidebar_width, None);
        assert_eq!(s.time_format, TimeFormat::Automatic);
        // Spelling is checked in the system's languages until the user picks theirs.
        assert!(s.spelling_enabled);
        assert_eq!(s.spelling_languages, None);
        let chosen: Settings = serde_json::from_str(
            r#"{"theme":"system","undoSendSeconds":10,"spellingLanguages":[]}"#,
        )
        .unwrap();
        assert_eq!(chosen.spelling_languages, Some(Vec::new()));
    }

    #[test]
    fn only_starred_can_leave_the_sidebar_for_good() {
        for view in SidebarView::ALL {
            let mut views = SidebarViews::default();
            views.set(view, SidebarVisibility::Never);
            assert_eq!(
                serde_json::to_value(&views).unwrap(),
                serde_json::json!({ view.id(): "never" })
            );
            let shown = if view == SidebarView::Starred {
                SidebarVisibility::Never
            } else {
                view.default_visibility()
            };
            assert_eq!(views.get(view), shown, "{view:?}");
        }
    }

    #[test]
    fn sidebar_views_default_and_keep_what_this_version_does_not_know() {
        use SidebarView as View;
        use SidebarVisibility as Shown;

        // Settings saved before the choice existed: Snoozed and Scheduled
        // show while they hold mail, the others always.
        let saved: Settings =
            serde_json::from_str(r#"{"theme":"system","undoSendSeconds":10}"#).unwrap();
        for view in View::ALL {
            assert_eq!(saved.sidebar_views.get(view), view.default_visibility());
            assert_eq!(View::parse(view.id()), Some(view));
        }
        assert_eq!(saved.sidebar_views.get(View::Snoozed), Shown::IfNotEmpty);
        assert_eq!(saved.sidebar_views.get(View::Spam), Shown::Always);
        for shown in [
            Shown::Always,
            Shown::IfNotEmpty,
            Shown::UnderMore,
            Shown::Never,
        ] {
            assert_eq!(Shown::parse(shown.as_str()), Some(shown));
        }

        let mut settings: Settings = serde_json::from_str(
            r#"{"theme":"system","undoSendSeconds":10,"sidebarViews":{
                "spam":"underMore","trash":"pinned","reminders":"underMore",
                "sent":"ifNotEmpty","snoozed":"always","archive":"ifNotEmpty",
                "drafts":{"shown":"underMore","order":2}}}"#,
        )
        .unwrap();
        let views = &settings.sidebar_views;
        assert_eq!(views.get(View::Spam), Shown::UnderMore);
        assert_eq!(views.get(View::Snoozed), Shown::Always);
        assert_eq!(views.get(View::Archive), Shown::IfNotEmpty);
        // Choices from a later version, and one Sent doesn't offer, show
        // the default.
        assert_eq!(views.get(View::Trash), Shown::Always);
        assert_eq!(views.get(View::Drafts), Shown::Always);
        assert_eq!(views.get(View::Sent), Shown::Always);

        // A choice is kept even when it is the default, and what this
        // version doesn't know goes back out as it came.
        settings
            .sidebar_views
            .set(View::Scheduled, Shown::IfNotEmpty);
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            json["sidebarViews"],
            serde_json::json!({
                "archive": "ifNotEmpty",
                "drafts": { "order": 2, "shown": "underMore" },
                "reminders": "underMore",
                "scheduled": "ifNotEmpty",
                "sent": "ifNotEmpty",
                "snoozed": "always",
                "spam": "underMore",
                "trash": "pinned",
            })
        );
    }

    #[test]
    fn the_categories_section_shows_until_it_is_hidden() {
        let read = |json: &str| serde_json::from_str::<SidebarViews>(json).unwrap();
        for shown in [
            "{}",
            r#"{"categories":"always"}"#,
            // From a later version.
            r#"{"categories":"pinned"}"#,
            r#"{"categories":{"shown":false}}"#,
        ] {
            assert!(read(shown).shows_categories(), "{shown}");
        }

        let mut views = read(r#"{"spam":"underMore"}"#);
        views.show_categories(false);
        assert!(!views.shows_categories());
        assert_eq!(
            serde_json::to_value(&views).unwrap(),
            serde_json::json!({ "categories": "never", "spam": "underMore" })
        );
        views.show_categories(true);
        assert!(views.shows_categories());
        assert_eq!(views.get(SidebarView::Spam), SidebarVisibility::UnderMore);
    }

    #[test]
    fn time_formats_round_trip_through_their_stored_names() {
        for format in [
            TimeFormat::Automatic,
            TimeFormat::TwelveHour,
            TimeFormat::TwentyFourHour,
        ] {
            assert_eq!(TimeFormat::parse(format.as_str()), Some(format));
            let settings = Settings {
                time_format: format,
                ..Settings::default()
            };
            let serialized = serde_json::to_value(&settings).unwrap();
            assert_eq!(serialized["timeFormat"], format.as_str());
            let restored: Settings = serde_json::from_value(serialized).unwrap();
            assert_eq!(restored.time_format, format);
        }
        assert_eq!(TimeFormat::parse("system"), None);
    }

    #[test]
    fn app_icon_round_trips_and_tolerates_unknown_values() {
        for icon in AppIcon::ALL {
            assert_eq!(AppIcon::parse(icon.as_str()), Some(icon));
            let json = serde_json::to_string(&icon).unwrap();
            assert_eq!(json, format!("\"{}\"", icon.as_str()));
            assert_eq!(serde_json::from_str::<AppIcon>(&json).unwrap(), icon);
        }
        assert_eq!(AppIcon::parse("Graphite"), None);
        let settings: Settings = serde_json::from_str(
            r#"{"theme":"system","undoSendSeconds":10,"appIcon":"from-a-newer-version"}"#,
        )
        .unwrap();
        assert_eq!(settings.app_icon, AppIcon::Orange);
    }

    #[test]
    fn workspace_layout_accepts_legacy_mail_layout_key() {
        let settings: Settings = serde_json::from_str(
            r#"{"theme":"system","undoSendSeconds":10,"mailLayout":"minimal"}"#,
        )
        .unwrap();
        assert_eq!(settings.workspace_layout, "minimal");

        let serialized = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(serialized["workspaceLayout"], "default");
        assert_eq!(serialized["groupMailByDate"], true);
        assert_eq!(serialized["showTabs"], true);
        assert_eq!(serialized["conversationView"], true);
        assert_eq!(serialized["keepMessagesOpen"], false);
        assert_eq!(
            serialized["workspaceListPaneWidth"],
            MIN_WORKSPACE_LIST_PANE_WIDTH
        );
        assert!(serialized.get("mailLayout").is_none());
    }

    #[test]
    fn leaving_spam_and_trash_out_of_account_unread_counts_round_trips() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"theme":"system","undoSendSeconds":10}"#).unwrap();
        assert!(!settings.exclude_spam_trash_from_account_unread);
        settings.exclude_spam_trash_from_account_unread = true;
        let serialized = serde_json::to_value(&settings).unwrap();
        assert_eq!(serialized["excludeSpamTrashFromAccountUnread"], true);
        let parsed: Settings = serde_json::from_value(serialized).unwrap();
        assert!(parsed.exclude_spam_trash_from_account_unread);
    }

    #[test]
    fn workspace_list_pane_width_is_bounded() {
        assert_eq!(
            normalized_workspace_list_pane_width(120),
            MIN_WORKSPACE_LIST_PANE_WIDTH
        );
        assert_eq!(normalized_workspace_list_pane_width(640), 640);
        assert_eq!(
            normalized_workspace_list_pane_width(i64::MAX),
            MAX_WORKSPACE_LIST_PANE_WIDTH
        );
    }

    #[test]
    fn workspace_sidebar_width_is_bounded() {
        assert_eq!(
            normalized_workspace_sidebar_width(120),
            MIN_WORKSPACE_SIDEBAR_WIDTH
        );
        assert_eq!(normalized_workspace_sidebar_width(300), 300);
        assert_eq!(
            normalized_workspace_sidebar_width(i64::MAX),
            MAX_WORKSPACE_SIDEBAR_WIDTH
        );
    }

    #[test]
    fn background_choices_round_trip_independently() {
        assert_eq!(
            Settings::default().background,
            BackgroundSettings::default()
        );
        for show_tray_icon in [false, true] {
            for keep_running_on_close in [false, true] {
                for start_in_background in [false, true] {
                    for hide_dock_icon in [false, true] {
                        let background = BackgroundSettings {
                            show_tray_icon,
                            keep_running_on_close,
                            start_in_background,
                            hide_dock_icon,
                        };
                        let value = serde_json::to_value(Settings {
                            background,
                            ..Settings::default()
                        })
                        .unwrap();
                        assert_eq!(value["showTrayIcon"], show_tray_icon);
                        assert_eq!(value["keepRunningOnClose"], keep_running_on_close);
                        assert_eq!(value["startInBackground"], start_in_background);
                        assert_eq!(value["hideDockIcon"], hide_dock_icon);
                        for old in ["closeToTray", "startMinimized", "hideTrayIcon"] {
                            assert!(value.get(old).is_none());
                        }
                        let saved: Settings = serde_json::from_value(value).unwrap();
                        assert_eq!(saved.background, background);
                    }
                }
            }
        }
    }

    #[test]
    fn older_settings_keep_the_icon_and_sign_in_behavior_the_user_saw() {
        let read = |older: serde_json::Value| {
            let mut value = serde_json::to_value(Settings::default()).unwrap();
            let fields = value.as_object_mut().unwrap();
            fields.remove("keepRunningOnClose");
            fields.remove("startInBackground");
            fields.extend(older.as_object().unwrap().clone());
            let saved: Settings = serde_json::from_value(value).unwrap();
            let choices = saved.background;
            (
                choices.show_tray_icon,
                choices.keep_running_on_close,
                choices.start_in_background,
            )
        };
        use serde_json::json;
        assert_eq!(read(json!({})), (false, false, false));
        assert_eq!(read(json!({"showTrayIcon": true})), (true, false, false));
        assert_eq!(read(json!({"closeToTray": true})), (true, true, true));
        assert_eq!(
            read(json!({"closeToTray": true, "startMinimized": false})),
            (true, true, false)
        );
        assert_eq!(read(json!({"startMinimized": true})), (true, false, true));
        assert_eq!(
            read(json!({"closeToTray": true, "hideTrayIcon": true})),
            (false, true, true)
        );
    }

    /// Settings saved before agents could save attachments keep them off.
    #[test]
    fn saving_attachments_is_off_until_the_user_turns_it_on() {
        assert!(!AgentAccess::default().can_save_attachments);
        let saved: AgentAccess =
            serde_json::from_str(r#"{"enabled":true,"canWriteDrafts":true}"#).unwrap();
        assert!(saved.enabled && saved.can_write_drafts);
        assert!(!saved.can_save_attachments);
        let on = AgentAccess {
            can_save_attachments: true,
            ..AgentAccess::default()
        };
        let text = serde_json::to_string(&on).unwrap();
        assert!(text.contains(r#""canSaveAttachments":true"#), "{text}");
    }
}
