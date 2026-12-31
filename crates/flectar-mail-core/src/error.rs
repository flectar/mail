use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// SQLite called a store's file damaged: its structure is broken, or it
    /// is no database. No retry gets past it, and every statement of the
    /// store that runs into the damage ends with this.
    #[error("the {store} database on this device is damaged: {}", crate::db::sqlite_words(.source))]
    StoreDamaged {
        store: crate::db::StoreKind,
        source: rusqlite::Error,
    },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("network error: {0}")]
    Network(String),
    /// A response body exceeded the size the caller accepts. Classified like
    /// other network errors, but distinguishable so a caller can request less.
    #[error("network error: {context} exceeded the {max_bytes}-byte response limit")]
    ResponseTooLarge {
        context: &'static str,
        max_bytes: usize,
    },
    #[error("imap error: {0}")]
    Imap(String),
    /// The server answered the command with a tagged NO or BAD, as in
    /// `NO [NONEXISTENT] Unknown Mailbox`. Only the command failed: the
    /// connection stays in step and serves the next one (RFC 9051 7.1).
    #[error("imap error: {0}")]
    ImapRefused(String),
    /// A selective FETCH response could not be parsed. Its session must be
    /// discarded; explicit opens may retry using the complete message.
    #[error("imap response parse error: {0}")]
    ImapParse(String),
    #[error("jmap error: {0}")]
    Jmap(String),
    /// The server doesn't let this account make the change, or can't take it
    /// as it is (RFC 8620 section 5.3, such as `forbidden` and `overQuota`).
    /// Asking again mostly gets the same answer, though Stalwart also gives
    /// it to a change that meets another one.
    #[error("jmap error: {0}")]
    JmapRefused(String),
    #[error("pop3 error: {0}")]
    Pop3(String),
    /// Exchange Web Services turned a request down or answered in a way
    /// the app can't use.
    #[error("exchange error: {0}")]
    Exchange(String),
    /// Exchange turned down a change to one item or folder, as for an item
    /// over the size the server takes: only that change failed, and asking
    /// again gets the same answer.
    #[error("exchange error: {0}")]
    ExchangeRefused(String),
    /// Only an explicit rejection of AUTH, before MAIL FROM, is eligible.
    #[error("smtp error: {detail}")]
    SmtpAuthPolicy { detail: String, refresh: bool },
    #[error("Microsoft needs permission to {0}")]
    NeedsSendPermission(crate::SendPermission),
    #[error("send status uncertain: {0}")]
    SendUncertain(String),
    /// The server holds the draft to send it, as another app asked. Nothing
    /// went out, and trying again gets no further until that is called off.
    #[error("Another app has scheduled this message. Cancel it there to send it from here.")]
    ScheduledElsewhere,
    /// The send ended and nothing went out, as the server has another version
    /// of the draft. Trying again gets no further. It holds the whole sentence.
    #[error("{0}")]
    NotSent(&'static str),
    #[error("smtp error: {0}")]
    Smtp(String),
    /// The server took the message and refused everyone it goes to, for this
    /// reason. Nothing went out, and it doesn't try again by itself.
    #[error("smtp error: {0}")]
    RecipientsRefused(String),
    #[error("tls error: {0}")]
    Tls(String),
    /// A server's certificate passed every check but the name: it is issued
    /// for other names, and the account holds no exception that accepts it
    /// for this server. Its owner may accept it (#891).
    #[error("tls error: {0}")]
    CertificateNameMismatch(Box<crate::net::tls::CertificateMismatch>),
    /// A server and the app agreed on no key exchange, or the server offers
    /// only DHE, which the app uses only for servers the user allows (#721).
    #[error("tls error: {0}")]
    KeyExchange(Box<crate::net::tls::KeyExchangeMismatch>),
    #[error("auth failed: {0}")]
    Auth(String),
    /// Google's mail server took the account's password for the right one and
    /// asks for an app password instead. Only setting up an account tells the
    /// two apart, with what the server said.
    #[error("auth failed: {answer}")]
    AppPasswordNeeded {
        answer: String,
        /// The SMTP password has to change, not the account's own.
        for_smtp: bool,
    },
    #[error("account needs re-authentication")]
    NeedsReauth,
    #[error("secure credential storage is unavailable: {0}")]
    CredentialStoreUnavailable(String),
    #[error("keyring error: {0}")]
    Keyring(String),
    #[error("mime error: {0}")]
    Mime(String),
    #[error("caldav error: {0}")]
    CalDav(String),
    #[error("carddav error: {0}")]
    CardDav(String),
    /// The address of a calendar subscription leads to something else, such
    /// as a web page.
    #[error("the address doesn't lead to a calendar")]
    NotACalendar,
    /// The file of a calendar subscription, or what it leaves here, is larger
    /// than the app takes.
    #[error("the calendar is too large")]
    CalendarTooLarge,
    /// The file of a calendar subscription ends in the middle.
    #[error("the calendar breaks off")]
    CalendarBreaksOff,
    /// The server of a calendar subscription answered, but not with a
    /// calendar.
    #[error("the calendar's server sent no calendar: {detail}")]
    CalendarNotSent {
        /// How long it asked to be left alone, if it did.
        retry_after: Option<std::time::Duration>,
        detail: String,
    },
    /// An address that may only lead to the public internet leads into a
    /// local network.
    #[error("the address isn't on the public internet")]
    NotPublic,
    /// The server of a calendar subscription takes no https, or its
    /// certificate isn't one this device trusts.
    #[error("the calendar can't be reached over a secure connection")]
    NoSecureConnection,
    /// This device subscribes to the calendar at that address already.
    #[error("this device subscribes to the calendar already")]
    AlreadySubscribed,
    /// The credential store has no address for a calendar subscription, as
    /// after the data of another device was put here.
    #[error("the address of the calendar isn't on this device")]
    NoStoredAddress,
    #[error("not found: {0}")]
    NotFound(String),
    /// The account with this address has no folder that archived mail goes to.
    #[error("not found: no archive folder")]
    NoArchive(String),
    /// The folders the mail is in, or was to go to, don't allow the action
    /// (see [`crate::repo::rights`]). Nothing changed.
    #[error("{}", .0.not_allowed())]
    NotAllowed(crate::models::ActionKind),
    /// The server still has mail in the folder that was moved out of it here,
    /// and would delete it with the folder. Nothing was sent.
    #[error("Mail is still being moved out of this folder. Try again later.")]
    MailIsLeaving,
    #[error("offline")]
    Offline,
    /// No connection to the server came about, through a proxy or without
    /// one, so it saw nothing of the request. Reads like the error inside.
    #[error("{0}")]
    NotConnected(Box<CoreError>),
    /// The server asked to slow down or wait: a rate limit or quota for now,
    /// too many open connections, or a delay between sign-ins. Sync waits
    /// before it asks again, as long as the server said if it said.
    #[error("{service} asked to wait: {detail}")]
    RateLimited {
        /// Who asked, such as the server's host name or "Gmail".
        service: String,
        kind: LimitKind,
        /// The wait the server named, if it named one.
        retry_after: Option<std::time::Duration>,
        /// The server's own words.
        detail: String,
    },
    #[error("AI is not configured")]
    AiNotConfigured,
    #[error("{0}")]
    Translation(crate::translate::TranslationError),
    #[error("{0}")]
    Other(String),
}

/// Why a send that checks first ended: the draft isn't on the server any more
/// as this device knew it.
pub(crate) const CHANGED_ELSEWHERE: &str = "This message was changed or deleted on another device \
     or in another app, so it wasn't sent. Look at it again before you send it.";

/// Why a send ended that would have put another version of the draft aside.
pub(crate) const VERSION_NOT_KEPT: &str = "Gmail has another version of this draft and didn't \
     keep it as a draft of its own, so nothing was sent. Copy what you need from the version in \
     Gmail, delete it there, and send this one again.";

/// Why a send of another device's draft waits.
pub(crate) const NEWER_VERSION: &str =
    "the draft changed after it was scheduled; it waits for its new version";

/// What a send ends with when an older text of the draft went out already.
pub(crate) const SENT_ALREADY: &str =
    "a copy of this message went out already; check Sent before you send it again";

impl CoreError {
    /// Stable, language-agnostic token identifying the error variant. A UI may
    /// map this to localized copy; the human-readable display string remains a
    /// fallback.
    pub fn code(&self) -> &'static str {
        match self {
            CoreError::Db(_) => "db",
            CoreError::StoreDamaged { .. } => "store_damaged",
            CoreError::Io(_) => "io",
            CoreError::Network(_) | CoreError::ResponseTooLarge { .. } => "network",
            CoreError::Imap(_) | CoreError::ImapRefused(_) | CoreError::ImapParse(_) => "imap",
            CoreError::Jmap(_) | CoreError::JmapRefused(_) => "jmap",
            CoreError::Pop3(_) => "pop3",
            CoreError::Exchange(_) | CoreError::ExchangeRefused(_) => "exchange",
            CoreError::NeedsSendPermission(_) => "needs_send_permission",
            CoreError::SendUncertain(_) => "send_uncertain",
            CoreError::ScheduledElsewhere => "scheduled_elsewhere",
            CoreError::NotSent(_) => "not_sent",
            CoreError::Smtp(_)
            | CoreError::RecipientsRefused(_)
            | CoreError::SmtpAuthPolicy { .. } => "smtp",
            CoreError::Tls(_)
            | CoreError::CertificateNameMismatch(_)
            | CoreError::KeyExchange(_) => "tls",
            CoreError::Auth(_) | CoreError::AppPasswordNeeded { .. } => "auth",
            CoreError::NeedsReauth => "needs_reauth",
            CoreError::CredentialStoreUnavailable(_) => "credential_store_unavailable",
            CoreError::Keyring(_) => "keyring",
            CoreError::Mime(_) => "mime",
            CoreError::CalDav(_) => "caldav",
            CoreError::CardDav(_) => "carddav",
            CoreError::NotACalendar => "not_a_calendar",
            CoreError::CalendarTooLarge => "calendar_too_large",
            CoreError::CalendarBreaksOff => "calendar_breaks_off",
            CoreError::CalendarNotSent { .. } => "calendar_not_sent",
            CoreError::NotPublic => "not_public",
            CoreError::NoSecureConnection => "no_secure_connection",
            CoreError::AlreadySubscribed => "already_subscribed",
            CoreError::NoStoredAddress => "no_stored_address",
            CoreError::NotFound(_) | CoreError::NoArchive(_) => "not_found",
            CoreError::NotAllowed(_) => "not_allowed",
            CoreError::MailIsLeaving => "mail_is_leaving",
            CoreError::Offline => "offline",
            CoreError::NotConnected(error) => error.code(),
            CoreError::RateLimited { .. } => "rate_limited",
            CoreError::AiNotConfigured => "ai_not_configured",
            CoreError::Translation(_) => "translation",
            CoreError::Other(_) => "other",
        }
    }

    /// The store this error calls damaged, if it is SQLite's word of that.
    pub fn damaged_store(&self) -> Option<crate::db::StoreKind> {
        match self {
            CoreError::StoreDamaged { store, .. } => Some(*store),
            _ => None,
        }
    }

    /// Whether the server was never reached. A connection that opened and then
    /// failed, or a server that turned the app down, is another matter.
    pub(crate) fn never_connected(&self) -> bool {
        matches!(self, CoreError::NotConnected(_) | CoreError::Offline)
    }

    /// Serialize the stable code and fallback message for a UI-facing result.
    pub fn to_client_json(&self) -> String {
        serde_json::json!({ "code": self.code(), "message": self.to_string() }).to_string()
    }
}

/// What a server's request to wait was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    /// Too many requests, or too much data, for now: a rate limit or a
    /// quota that refills.
    Requests,
    /// Too many connections open at once.
    Connections,
    /// Signed in too recently: POP3's LOGIN-DELAY (RFC 2449).
    LoginDelay,
    /// Something else holds the mailbox for now, as with RFC 5530's INUSE
    /// and POP3's IN-USE.
    Busy,
}

impl LimitKind {
    /// Whether a mail server's words ask to slow down, and about what.
    /// Servers say it in their own words: Gmail's "Too many simultaneous
    /// connections" and "Account exceeded command or bandwidth limits",
    /// Dovecot's "Maximum number of connections from user+IP exceeded",
    /// Yahoo's "Rate limit hit" and Exchange Online's "Request is throttled".
    pub(crate) fn in_text(text: &str) -> Option<Self> {
        let text = text.to_ascii_lowercase();
        let says = |words: &[&str]| words.iter().any(|word| text.contains(word));
        if says(&[
            "too many simultaneous connections",
            "too many connections",
            "maximum number of connections",
        ]) {
            Some(Self::Connections)
        } else if says(&[
            "rate limit",
            "throttled",
            "exceeded command or bandwidth",
            "bandwidth limit",
            "too many requests",
        ]) {
            Some(Self::Requests)
        } else {
            None
        }
    }
}

impl From<anyhow::Error> for CoreError {
    fn from(e: anyhow::Error) -> Self {
        CoreError::Other(e.to_string())
    }
}

impl From<serde_json::Error> for CoreError {
    fn from(e: serde_json::Error) -> Self {
        CoreError::Other(format!("json: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, CoreError>;
