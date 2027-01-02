//! What a log may say of an error or of a server's answer.
//!
//! People send their log with a report, and such a text can hold anything: an
//! address, a subject, a file's name, a token in a link. So nothing of it is
//! copied. [`known`] names the kind of error, then the phrases of this file
//! that occur in the text, and numbers in a few fixed places. Every word it
//! returns is one of the program's own.

use std::io;

/// How each [`CoreError`](crate::error::CoreError) begins, and its code.
const KINDS: &[(&str, &str)] = &[
    ("database error: ", "db"),
    ("io error: ", "io"),
    ("network error: ", "network"),
    ("imap error: ", "imap"),
    ("imap response parse error: ", "imap"),
    ("jmap error: ", "jmap"),
    ("pop3 error: ", "pop3"),
    ("exchange error: ", "exchange"),
    ("Microsoft needs permission to ", "needs_send_permission"),
    ("send status uncertain: ", "send_uncertain"),
    (
        "Another app has scheduled this message. Cancel it there to send it from here.",
        "scheduled_elsewhere",
    ),
    (crate::error::CHANGED_ELSEWHERE, "not_sent"),
    (crate::error::VERSION_NOT_KEPT, "not_sent"),
    ("smtp error: ", "smtp"),
    ("tls error: ", "tls"),
    ("auth failed: ", "auth"),
    ("account needs re-authentication", "needs_reauth"),
    (
        "secure credential storage is unavailable: ",
        "credential_store_unavailable",
    ),
    ("keyring error: ", "keyring"),
    ("mime error: ", "mime"),
    ("caldav error: ", "caldav"),
    ("carddav error: ", "carddav"),
    ("the address doesn't lead to a calendar", "not_a_calendar"),
    ("the calendar is too large", "calendar_too_large"),
    ("the calendar breaks off", "calendar_breaks_off"),
    (
        "the calendar's server sent no calendar: ",
        "calendar_not_sent",
    ),
    ("the address isn't on the public internet", "not_public"),
    (
        "the calendar can't be reached over a secure connection",
        "no_secure_connection",
    ),
    (
        "this device subscribes to the calendar already",
        "already_subscribed",
    ),
    (
        "the address of the calendar isn't on this device",
        "no_stored_address",
    ),
    ("not found: ", "not_found"),
    ("the folder does not allow ", "not_allowed"),
    ("the folders do not allow ", "not_allowed"),
    (
        "Mail is still being moved out of this folder. Try again later.",
        "mail_is_leaving",
    ),
    ("offline", "offline"),
    ("AI is not configured", "ai_not_configured"),
    ("no translation service is set up", "translation"),
    ("the translation ", "translation"),
    ("translation failed: ", "translation"),
    ("the message is too long to translate", "translation"),
    ("the message is already in that language", "translation"),
];

/// Kinds that begin with a name, such as the server's, and say this after it.
const KINDS_AFTER_A_NAME: &[(&str, &str)] = &[
    (" database on this device is damaged", "store_damaged"),
    (" asked to wait: ", "rate_limited"),
];

/// The SMTP commands that `smtp` names before a refusal, as in "AUTH LOGIN:
/// permanent error (502)".
const SMTP_COMMANDS: &[&str] = &[
    "EHLO",
    "STARTTLS",
    "AUTH PLAIN",
    "AUTH LOGIN",
    "AUTH XOAUTH2",
    "AUTH",
    "MAIL FROM",
    "RCPT TO",
    "DATA",
];

/// The steps before encryption, which `smtp` takes itself and names after
/// "SMTP" at the start of its error, as in "SMTP STARTTLS failed: 502".
const SMTP_STEPS: &[&str] = &["greeting", "EHLO", "STARTTLS"];

/// What follows such a step.
const AFTER_A_STEP: &[&str] = &[
    ": ",
    " failed: ",
    " returned an invalid response",
    " response was too large",
    " was not valid UTF-8",
];

/// Stands between the server's name and its reply when that isn't the one to
/// go on with.
const ANSWERED_DATA: &str = " answered DATA with ";

/// What errors and servers say that helps to tell what went wrong, compared
/// without regard to case. None of them names anyone or anything of a user's.
const PHRASES: &[&str] = &[
    // Connections, in the words of the systems, of tokio, hyper and reqwest,
    // and of the core.
    "timed out",
    "did not answer in time",
    "deadline has elapsed",
    "connection refused",
    "actively refused",
    "refused the connection",
    "connection reset",
    "forcibly closed",
    "connection aborted",
    "connection closed",
    "closed the connection",
    "connection closed before message completed",
    "closed before the IMAP greeting",
    "didn't answer as an IMAP server does",
    "connection lost",
    "broken pipe",
    "not connected",
    "early eof",
    "unexpected end of file",
    "end of file before message length reached",
    "network is unreachable",
    "network unreachable",
    "host unreachable",
    "no route to host",
    "address not available",
    "dns error",
    "failed to lookup address information",
    "name or service not known",
    "temporary failure in name resolution",
    "nodename nor servname provided",
    "no such host is known",
    "tcp connect error",
    "client error (Connect)",
    "client error (SendRequest)",
    "error sending request",
    "error following redirect",
    "error decoding response body",
    "request or response body error",
    "builder error",
    "proxy",
    "response limit",
    // TLS, in the words of rustls and tokio-rustls.
    "tls handshake eof",
    "invalid peer certificate",
    "certificate expired",
    "certificate not valid yet",
    "certificate revoked",
    "certificate not valid for name",
    "UnknownIssuer",
    "unknown issuer",
    "NotValidForName",
    "BadSignature",
    "self-signed",
    "self signed",
    "received fatal alert",
    "HandshakeFailure",
    "handshake failure",
    "ProtocolVersion",
    "peer is incompatible",
    "received corrupt message",
    "close_notify",
    "STARTTLS",
    // TLS, in the core's own words. An error about any older server says "offers
    // only older encryption" as well, so the last phrase goes on to the reason.
    "certificate is issued for",
    "certificate changed since you trusted it",
    "offers only older encryption (DHE key exchange)",
    "with parameters Flectar Mail can't check",
    "now uses parameters Flectar Mail can't check",
    // Sign-in, in the core's own words.
    "JMAP rejected the password",
    "only over an encrypted connection",
    "sign-in without encryption",
    // Sign-in, in the words of mail servers.
    "invalid credentials",
    "invalid login",
    "bad credentials",
    "username and password not accepted",
    "application-specific password required",
    "authentication failed",
    "authentication failure",
    "authentication unsuccessful",
    "authentication required",
    "login failed",
    "login failure",
    "logon failure",
    "lookup failed",
    "refused the sign-in",
    "refused the password",
    "too many login",
    "basic authentication is disabled",
    "SmtpClientAuthentication is disabled",
    "BasicAuthBlocked",
    "AUTHENTICATE PLAIN",
    "XOAUTH2",
    "IMAP access is disabled",
    "IMAP is disabled",
    "sign-in was refused",
    "sign-in cancelled",
    "sign-in was cancelled",
    "didn't let this app reach",
    "date or time is wrong",
    "came back without an answer",
    "the sign-in page returned an error",
    "came back to an unexpected address",
    // Limits and refusals.
    "too many simultaneous connections",
    "too many connections",
    "maximum number of connections",
    "rate limit",
    "throttled",
    "bandwidth limit",
    "too many requests",
    "quota exceeded",
    "over quota",
    "mailbox full",
    "message too large",
    "message size exceeds",
    "relay access denied",
    "relaying denied",
    "sender address rejected",
    "recipient address rejected",
    "user unknown",
    "mailbox unavailable",
    "spam",
    "temporary error",
    "transient error",
    "permanent error",
    "service unavailable",
    "internal server error",
    "internal error",
    "server error",
    "try again later",
    "permission denied",
    "access denied",
    "operation not permitted",
    "not supported",
    "unknown command",
    "command unknown",
    "syntax error",
    "unknown mailbox",
    "mailbox doesn't exist",
    "mailbox does not exist",
    // OAuth 2.0 (RFC 6749 and RFC 6750) and OpenID Connect.
    "invalid_request",
    "invalid_client",
    "invalid_grant",
    "unauthorized_client",
    "unsupported_grant_type",
    "unsupported_response_type",
    "invalid_scope",
    "access_denied",
    "server_error",
    "temporarily_unavailable",
    "invalid_token",
    "insufficient_scope",
    "interaction_required",
    "login_required",
    "consent_required",
    "account_selection_required",
    "admin_policy_enforced",
    "org_internal",
    "redirect_uri_mismatch",
    "expired or revoked",
    // JMAP (RFC 8620 and RFC 8621).
    "unknownCapability",
    "notRequest",
    "serverUnavailable",
    "serverFail",
    "serverPartialFail",
    "unknownMethod",
    "invalidArguments",
    "invalidResultReference",
    "forbidden",
    "accountNotFound",
    "accountNotSupportedByMethod",
    "accountReadOnly",
    "requestTooLarge",
    "cannotCalculateChanges",
    "stateMismatch",
    "overQuota",
    "rateLimit",
    "notFound",
    "invalidPatch",
    "invalidProperties",
    "tooManyRecipients",
    "invalidRecipients",
    "forbiddenFrom",
    "forbiddenToSend",
    // Exchange Web Services and Microsoft Graph.
    "ErrorAccessDenied",
    "ErrorConnectionFailed",
    "ErrorExceededConnectionCount",
    "ErrorExceededMessageLimit",
    "ErrorFolderNotFound",
    "ErrorInternalServerError",
    "ErrorInvalidSyncStateData",
    "ErrorItemNotFound",
    "ErrorMailboxMoveInProgress",
    "ErrorMailboxStoreUnavailable",
    "ErrorMessageSizeExceeded",
    "ErrorNonExistentMailbox",
    "ErrorQuotaExceeded",
    "ErrorSchemaValidation",
    "ErrorSendAsDenied",
    "ErrorServerBusy",
    "ErrorTimeoutExpired",
    "ApplicationThrottled",
    "InvalidAuthenticationToken",
    "MailboxNotEnabledForRESTAPI",
    // Google's APIs.
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "dailyLimitExceeded",
    "quotaExceeded",
    "insufficientPermissions",
    "failedPrecondition",
    "accessNotConfigured",
    "authError",
    "backendError",
    "ACCESS_TOKEN_SCOPE_INSUFFICIENT",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "SERVICE_DISABLED",
    "UNAUTHENTICATED",
    // SQLite.
    "database is locked",
    "database table is locked",
    "database schema is locked",
    "database disk image is malformed",
    "file is not a database",
    "disk I/O error",
    "database or disk is full",
    "unable to open database file",
    "attempt to write a readonly database",
    "UNIQUE constraint failed",
    "FOREIGN KEY constraint failed",
    "CHECK constraint failed",
    "NOT NULL constraint failed",
    "constraint failed",
    "no such table",
    "no such column",
    "Query returned no rows",
    // Files and memory.
    "no such file or directory",
    "entity not found",
    "entity already exists",
    "cannot find the file",
    "cannot find the path",
    "being used by another process",
    "no space left on device",
    "not enough space on the disk",
    "read-only file system",
    "too many open files",
    "is a directory",
    "not a directory",
    "directory not empty",
    "cross-device link",
    "out of memory",
    "cannot allocate memory",
    // Keyrings.
    "no matching entry found",
    "no storage access",
    "platform secure storage failure",
    "object is locked",
    "prompt was dismissed",
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NoReply",
    "org.freedesktop.Secret.Error.IsLocked",
    "org.freedesktop.Secret.Error.NoSuchObject",
    // Restoring a backup.
    "larger than the 1 MB safety limit",
    "invalid JSON",
    "not a Flectar Mail account backup",
    "backup version is not supported",
    "backups containing credentials",
    "backup has no accounts list",
    "backup contains more than 100 accounts",
    "invalid account data",
    "invalid account email address",
    "an account field is too long",
    // Keys of OpenPGP.
    "Install GnuPG",
    "GnuPG could not complete the operation",
    "GnuPG could not show its window for the passphrase",
    "GnuPG's question was cancelled or timed out",
    "GnuPG has no folder for its keys",
    "Flatpak can't reach your GnuPG keys",
    "passphrase or PIN is wrong",
    "GnuPG timed out",
    "Key files must be smaller",
    "File exceeds the size limit",
    "Public key not found",
    // Showing a message.
    "exceeds rendering limits",
    "could not be laid out",
    // Reading what a server sent.
    "invalid utf-8",
    "expected value",
    "missing field",
    "unknown variant",
    "invalid type",
    "EOF while parsing",
    "trailing characters",
];

/// Advice at the end of the core's own errors. It names what to check, which
/// isn't what went wrong.
const ADVICE: &[&str] = &[
    "Check SSL/TLS versus STARTTLS for this port",
    "Choose STARTTLS or SSL/TLS",
];

/// The response codes of IMAP (RFC 9051 section 7.1, RFC 5530) and POP3
/// (RFC 2449, RFC 3206), which stand in brackets.
const RESPONSE_CODES: &[&str] = &[
    "ALERT",
    "ALREADYEXISTS",
    "AUTH",
    "AUTHENTICATIONFAILED",
    "AUTHORIZATIONFAILED",
    "BADCHARSET",
    "CANNOT",
    "CAPABILITY",
    "CLIENTBUG",
    "CLOSED",
    "CONTACTADMIN",
    "CORRUPTION",
    "EXPIRED",
    "EXPUNGEISSUED",
    "HASCHILDREN",
    "IN-USE",
    "INUSE",
    "LIMIT",
    "LOGIN-DELAY",
    "NONEXISTENT",
    "NOPERM",
    "NOTSAVED",
    "OVERQUOTA",
    "PARSE",
    "PRIVACYREQUIRED",
    "READ-ONLY",
    "SERVERBUG",
    "SYS/PERM",
    "SYS/TEMP",
    "THROTTLED",
    "TRYCREATE",
    "UIDNOTSTICKY",
    "UNAVAILABLE",
    "UNKNOWN-CTE",
    "WEBALERT",
];

/// More of a text than this isn't looked at, such as a server's whole page.
const MOST_BYTES: usize = 4096;
/// More phrases than this say nothing new.
const MOST_WORDS: usize = 8;

/// What the log says of `text`, an error or a server's answer: the kind of
/// error it is, then what this file knows of it, or "other" where it knows
/// nothing. Never a word that isn't in the program.
pub fn known(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut rest = &text[..text.floor_char_boundary(MOST_BYTES)];
    // An error inside another says its kind, too.
    'kinds: loop {
        for (start, kind) in KINDS {
            if let Some(after) = rest.strip_prefix(start) {
                push(&mut words, (*kind).to_owned());
                rest = after;
                continue 'kinds;
            }
        }
        break;
    }
    if words.is_empty()
        && let Some((said, kind)) = KINDS_AFTER_A_NAME
            .iter()
            .find(|(said, _)| rest.contains(said))
    {
        push(&mut words, (*kind).to_owned());
        rest = rest.split_once(said).map_or("", |(_, after)| after);
    }

    let mut found = phrases(rest);
    found.extend(numbers(rest));
    found.extend(smtp_command(rest));
    found.sort_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
    let mut reached = 0;
    let said_kind = !words.is_empty();
    let mut said_more = false;
    for (_, end, word) in found {
        // "connection closed" says no more than the longer phrase around it.
        if end <= reached {
            continue;
        }
        reached = end;
        if ADVICE.contains(&word.as_str()) {
            continue;
        }
        said_more = true;
        if words.len() < MOST_WORDS {
            push(&mut words, word);
        }
    }
    if !said_more && (!said_kind || !rest.trim().is_empty()) {
        words.push("other".to_owned());
    }
    words.join(", ")
}

/// Whether `value` looks like a word of the app's own, such as an action's
/// kind or a table's name. The log writes the fields that hold those.
pub fn is_identifier(value: &str) -> bool {
    value.len() <= 40
        && value.starts_with(|first: char| first.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn push(words: &mut Vec<String>, word: String) {
    if !words.contains(&word) {
        words.push(word);
    }
}

/// Where something of this file starts and ends in a text, and what to say.
type Found = (usize, usize, String);

fn phrases(text: &str) -> Vec<Found> {
    // Only ASCII changes case, so places in one are places in the other.
    let lower = text.to_ascii_lowercase();
    let part_of_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let stands_alone = |start: usize, end: usize| {
        let bytes = text.as_bytes();
        (start == 0 || !part_of_word(bytes[start - 1]))
            && bytes.get(end).is_none_or(|&byte| !part_of_word(byte))
    };
    let mut found: Vec<Found> = PHRASES
        .iter()
        .chain(ADVICE)
        .filter_map(|phrase| {
            lower
                .match_indices(&phrase.to_ascii_lowercase())
                .map(|(start, matched)| (start, start + matched.len()))
                .find(|&(start, end)| stands_alone(start, end))
                .map(|(start, end)| (start, end, (*phrase).to_owned()))
        })
        .collect();
    for code in RESPONSE_CODES {
        for (start, _) in text.match_indices('[') {
            let after = &text[start + 1..];
            if let Some(after) = after.strip_prefix(code)
                && after.starts_with([']', ' '])
            {
                found.push((start, start + 1 + code.len(), (*code).to_owned()));
                break;
            }
        }
    }
    found
}

/// The step or the command of SMTP that failed. A command stands right before
/// the kind of error ([`SMTP_COMMANDS`]), a step at the start of the text
/// ([`SMTP_STEPS`]), where no server's words can be.
fn smtp_command(text: &str) -> Option<Found> {
    if let Some(own) = text.strip_prefix("SMTP ") {
        let step = SMTP_STEPS.iter().find(|step| {
            own.strip_prefix(**step)
                .is_some_and(|after| AFTER_A_STEP.iter().any(|next| after.starts_with(next)))
        })?;
        let start = text.len() - own.len();
        return Some((start, start + step.len(), (*step).to_owned()));
    }
    if let Some((server, _)) = text.split_once(ANSWERED_DATA)
        && !server.contains(' ')
    {
        let start = server.len() + " answered ".len();
        return Some((start, start + "DATA".len(), "DATA".to_owned()));
    }
    let end = [
        ": permanent error (",
        ": transient error (",
        ": response error",
        ": network error",
        ": internal client error",
    ]
    .iter()
    .filter_map(|after| text.find(after))
    .min()?;
    let command = SMTP_COMMANDS.iter().find(|command| {
        text[..end]
            .strip_suffix(**command)
            .is_some_and(|before| before.ends_with([' ', '(']))
    })?;
    Some((end - command.len(), end, (*command).to_owned()))
}

/// Whether the number after `before` is the server's reply in an error of
/// `smtp`. Its own words stand before those of the server, which could hold
/// any number.
fn is_smtp_reply(before: &str, after: &str) -> bool {
    before.ends_with("error (") && after.starts_with(')')
        || before
            .strip_prefix("SMTP ")
            .and_then(|own| own.strip_suffix(" failed: "))
            .is_some_and(|step| SMTP_STEPS.contains(&step))
        || before
            .strip_suffix(ANSWERED_DATA)
            .is_some_and(|server| !server.contains(' '))
}

/// The numbers that say what went wrong: a system's error, an HTTP status, an
/// SMTP reply and its enhanced code (RFC 3463), and an error of Microsoft's
/// sign-in. Any other number stays out.
fn numbers(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        let (before, digits, after) = (&text[..start], &text[start..at], &text[at..]);
        if before.ends_with("os error ")
            && let Ok(code) = digits.parse::<i32>()
        {
            let kind = io::Error::from_raw_os_error(code).kind();
            // Rust says so of a number it has no kind for.
            let kind = format!("{kind:?}");
            let kind = if kind == "Uncategorized" {
                String::new()
            } else {
                format!(" {kind}")
            };
            found.push((start, at, format!("os error {code}{kind}")));
        } else if before.ends_with("AADSTS") && (5..=7).contains(&digits.len()) {
            found.push((start, at, format!("AADSTS{digits}")));
        } else if digits.len() == 3
            && let Ok(status) = digits
                .parse::<u16>()
                .map_err(drop)
                .and_then(|code| reqwest::StatusCode::from_u16(code).map_err(drop))
        {
            let is_http = ["HTTP ", "status ", "status: ", "status code "]
                .iter()
                .any(|word| before.ends_with(word))
                || status.canonical_reason().is_some_and(|reason| {
                    after
                        .strip_prefix(' ')
                        .is_some_and(|after| after.starts_with(reason))
                });
            if is_smtp_reply(before, after) {
                found.push((start, at, format!("reply {digits}")));
            } else if is_http {
                found.push((start, at, format!("HTTP {digits}")));
            }
        } else if let Some((end, code)) = enhanced_code(text, start) {
            found.push((start, end, code));
            at = end;
        }
    }
    found
}

/// The enhanced mail system status code at `start`, such as 5.7.8, if it comes
/// right after an SMTP reply of its class, as in "(535): 5.7.8", "550 5.7.60"
/// and "550-5.7.1". Anywhere else it could be a date, an amount or a number
/// that names someone.
fn enhanced_code(text: &str, start: usize) -> Option<(usize, String)> {
    let class = *text.as_bytes().get(start)?;
    let before = &text[..start];
    let reply = ["): ", " ", "-"]
        .iter()
        .find_map(|between| before.strip_suffix(between))?
        .as_bytes();
    let [rest @ .., first, second, third] = reply else {
        return None;
    };
    if *first != class
        || !second.is_ascii_digit()
        || !third.is_ascii_digit()
        || rest
            .last()
            .is_some_and(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return None;
    }
    let code: &str = text[start..]
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .trim_end_matches('.');
    let parts: Vec<&str> = code.split('.').collect();
    // RFC 3463 has eight subjects, from 0 to 7.
    let fits = matches!(parts[..], ["2" | "4" | "5", subject, detail]
        if matches!(subject.as_bytes(), [b'0'..=b'7']) && (1..=3).contains(&detail.len()));
    let end = start + code.len();
    let goes_on = text[end..].starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_');
    (fits && !goes_on).then(|| (end, code.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CoreError;
    use crate::net::tls::{
        CertificateMismatch, KeyExchangeFailure, KeyExchangeMismatch, PathAnchor,
        PresentedCertificate,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn errors_say_their_kind_and_what_is_known() {
        let cases = [
            (
                "imap error: NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)",
                "imap, AUTHENTICATIONFAILED, invalid credentials",
            ),
            (
                "smtp error: smtp.example.com:465: permanent error (535): 5.7.8 Username and Password not accepted for ana@example.com",
                "smtp, permanent error, reply 535, 5.7.8, username and password not accepted",
            ),
            (
                "smtp error: smtp.example.com:465: AUTH LOGIN: permanent error (502): Unimplemented",
                "smtp, AUTH LOGIN, permanent error, reply 502",
            ),
            (
                "auth failed: smtp.example.com rejected the username ana or its password (AUTH PLAIN: permanent error (535): 5.7.8 no)",
                "auth, AUTH PLAIN, permanent error, reply 535, 5.7.8",
            ),
            (
                "smtp error: SMTP EHLO failed: 502 smtp.example.com has no EHLO",
                "smtp, EHLO, reply 502",
            ),
            (
                "smtp error: smtp.example.com:465: permanent error (554): EHLO: no",
                "smtp, permanent error, reply 554",
            ),
            (
                "smtp error: SMTP greeting failed: 554 5.7.1 SMTP EHLO failed: 123 for ana",
                "smtp, greeting, reply 554, 5.7.1",
            ),
            (
                "smtp error: SMTP STARTTLS failed: 502 Bad Gateway",
                "smtp, STARTTLS, reply 502",
            ),
            ("smtp error: SMTP EHLO: early eof", "smtp, EHLO, early eof"),
            (
                "smtp error: SMTP STARTTLS returned an invalid response",
                "smtp, STARTTLS",
            ),
            (
                "smtp error: smtp.example.com:465 answered DATA with 250",
                "smtp, DATA, reply 250",
            ),
            (
                "smtp error: smtp.example.com:465: permanent error (554): it answered DATA with 123",
                "smtp, permanent error, reply 554",
            ),
            (
                "network error: error sending request for url (https://mail.example.com/?token=s3cret): connection closed before message completed",
                "network, error sending request, connection closed before message completed",
            ),
            (
                "caldav error: PROPFIND /calendars/ana/ returned 503 Service Unavailable",
                "caldav, HTTP 503, service unavailable",
            ),
            (
                "auth failed: network error: AADSTS50076: Due to a change made by your administrator",
                "auth, network, AADSTS50076",
            ),
            (
                "imap.example.com asked to wait: [THROTTLED] slow down",
                "rate_limited, THROTTLED",
            ),
            (
                "smtp error: 550 5.7.60 Client does not have permissions",
                "smtp, 5.7.60",
            ),
            ("smtp error: 550-5.7.1 Blocked", "smtp, 5.7.1"),
            ("offline", "offline"),
            (
                "imap error: Server closed before the IMAP greeting.",
                "imap, closed before the IMAP greeting",
            ),
            (
                "imap error: The server didn't answer as an IMAP server does. If this account worked before, the server may have a problem. Otherwise check the server port and security mode.",
                "imap, didn't answer as an IMAP server does",
            ),
            ("auth failed: sign-in cancelled", "auth, sign-in cancelled"),
            (
                "auth failed: sign-in was cancelled",
                "auth, sign-in was cancelled",
            ),
            (
                "auth failed: Google didn't let this app reach your mail; sign in again and allow access to Gmail on Google's page",
                "auth, didn't let this app reach",
            ),
            (
                "auth failed: this device's date or time is wrong; set it and sign in again",
                "auth, date or time is wrong",
            ),
            (
                "auth failed: the sign-in page came back without an answer; try again",
                "auth, came back without an answer",
            ),
            (
                "auth failed: the sign-in page returned an error",
                "auth, the sign-in page returned an error",
            ),
            (
                "auth failed: the sign-in page came back to an unexpected address; try again",
                "auth, came back to an unexpected address",
            ),
            (
                "auth failed: oauth error: org_internal",
                "auth, org_internal",
            ),
            (
                "auth failed: oauth error: account_selection_required",
                "auth, account_selection_required",
            ),
            ("imap error: Hallo Welt", "imap, other"),
            ("Ana's holiday plans", "other"),
            ("", "other"),
        ];
        for (text, said) in cases {
            assert_eq!(known(text), said, "{text}");
        }
        #[cfg(unix)]
        assert_eq!(
            known(&format!(
                "io error: /home/ana/x.db: {}",
                io::Error::from_raw_os_error(2)
            )),
            "io, no such file or directory, os error 2 NotFound",
        );
    }

    /// The refusals of the core's own TLS checks, in the words it uses today.
    #[test]
    fn refused_certificates_and_older_encryption_are_told_apart() {
        let certificate = |changed| {
            CoreError::CertificateNameMismatch(Box::new(CertificateMismatch {
                protocol: "IMAP",
                host: "mail.lopez.example".into(),
                port: 993,
                certificate: PresentedCertificate {
                    sha256: "0".repeat(64),
                    names: vec!["host.example.net".into()],
                    organization: None,
                    issuer: "Example CA".into(),
                    not_before: None,
                    not_after: None,
                    path: Vec::new(),
                    anchor: PathAnchor::NotFound,
                },
                changed,
            }))
        };
        let encryption = |failure| {
            CoreError::KeyExchange(Box::new(KeyExchangeMismatch {
                protocol: "IMAP",
                host: "mail.lopez.example".into(),
                port: 993,
                failure,
                detail: "received fatal alert: HandshakeFailure".into(),
                asked: false,
            }))
        };
        let cases = [
            (certificate(false), "tls, certificate is issued for"),
            (
                certificate(true),
                "tls, certificate changed since you trusted it",
            ),
            (
                encryption(KeyExchangeFailure::DheAvailable),
                "tls, offers only older encryption (DHE key exchange)",
            ),
            (
                encryption(KeyExchangeFailure::DheUnchecked),
                "tls, with parameters Flectar Mail can't check",
            ),
            (
                encryption(KeyExchangeFailure::DheChanged),
                "tls, now uses parameters Flectar Mail can't check",
            ),
            (
                encryption(KeyExchangeFailure::NoneInCommon),
                "tls, received fatal alert, HandshakeFailure",
            ),
        ];
        for (error, said) in cases {
            assert_eq!(known(&error.to_string()), said, "{error}");
        }
    }

    /// Advice names what to check, such as STARTTLS, and not what went wrong.
    #[test]
    fn advice_is_no_reason() {
        let handshake = |error| {
            let host = "mail.lopez.example";
            crate::net::tls::handshake_error("IMAP", host, 993, &error).to_string()
        };
        let closed = io::Error::new(io::ErrorKind::UnexpectedEof, "tls handshake eof");
        for (error, said) in [
            (handshake(closed), "tls, tls handshake eof"),
            (handshake(io::Error::other("ana")), "tls, other"),
            (
                "auth failed: mail.lopez.example accepts passwords only over an encrypted \
                 connection. Choose STARTTLS or SSL/TLS."
                    .to_owned(),
                "auth, only over an encrypted connection",
            ),
            (
                "imap error: IMAP STARTTLS was rejected: NO".to_owned(),
                "imap, STARTTLS",
            ),
        ] {
            assert_eq!(known(&error), said, "{error}");
        }
    }

    #[test]
    fn a_password_that_jmap_refuses_is_known() {
        let refused = jmap_client::Error::Server("401 Unauthorized".into());
        let refused = crate::jmap::client::map_error(refused).to_string();
        assert_eq!(known(&refused), "auth, JMAP rejected the password");
    }

    #[test]
    fn a_refused_backup_says_why() {
        for (error, said) in [
            (
                "invalid account email address: ana.lopez",
                "invalid account email address",
            ),
            (
                "invalid account data: missing field `ana`",
                "invalid account data, missing field",
            ),
            (
                "invalid JSON: expected value at line 1 column 1",
                "invalid JSON, expected value",
            ),
        ] {
            assert_eq!(known(error), said);
        }
    }

    #[test]
    fn the_readers_errors_are_known() {
        for (error, said) in [
            (
                "Message structure exceeds rendering limits. Use plain text.",
                "exceeds rendering limits",
            ),
            (
                "This message could not be laid out. Use the plain text view.",
                "could not be laid out",
            ),
        ] {
            assert_eq!(known(error), said);
        }
    }

    /// Numbers can name someone, too: a telephone, a code to sign in with, an
    /// address on the internet, a date, an amount.
    #[test]
    fn numbers_out_of_place_stay_out() {
        for text in [
            "Your code is 482913",
            "call (415) 555-0100",
            "from 192.168.5.7 and 5.7.8.9",
            "room 404",
            "x5.7.8",
            "version 5.7.8-beta",
            "AADSTS123",
            "a transfer of 5.000.000 EUR",
            "Trip 4.7.26",
            "(450): 5.7.8",
            "1550 5.7.1",
            "550 5.8.1",
            "550 5.7.1.2",
        ] {
            assert_eq!(known(text), "other", "{text}");
        }
        // Servers repeat the name of a folder they refuse.
        for folder in ["DNI 4.123.456", "Rechnungen 4.12.26"] {
            let reply = format!("NO Mailbox doesn't exist: {folder}");
            assert_eq!(known(&reply), "mailbox doesn't exist", "{folder}");
        }
    }

    /// Whatever a text holds, each word of the answer is the program's own.
    #[test]
    fn nothing_of_a_text_is_copied() {
        let secrets = [
            "hunter2",
            "ya29.a0AfH6SMBx",
            "Bearer eyJhbGciOi",
            "ana.lopez@example.com",
            "Re: Your biopsy results",
            "/home/ana/.local/share/flectar-mail/mail/3/12.eml",
            "C:\\Users\\Ana\\Documents\\Offer.pdf",
            "https://lists.example.com/unsubscribe?u=9f8e7d",
            "Κατάσταση",
            "邮件内容",
        ];
        let mut said = PHRASES.to_vec();
        said.extend(RESPONSE_CODES);
        said.extend(KINDS.iter().chain(KINDS_AFTER_A_NAME).map(|(_, kind)| kind));
        said.push("other");
        for secret in secrets {
            for frame in [
                "{}",
                "imap error: {}",
                "imap error: NO [ALERT] {} timed out",
                "smtp error: permanent error (550): 5.1.1 <{}>: user unknown",
                "{} asked to wait: {}",
                "HTTP 401 {}: invalid_grant {}",
            ] {
                let text = frame.replace("{}", secret);
                for word in known(&text).split(", ") {
                    assert!(
                        said.contains(&word) || ["reply 550", "5.1.1", "HTTP 401"].contains(&word),
                        "{word:?} of {text:?}"
                    );
                }
            }
        }
    }

    /// Each kind of error is told by the code the interface knows it by, which
    /// takes its first words from `KINDS`.
    #[test]
    fn every_kind_of_error_is_known_by_its_code() {
        let text = || "ana@example.com".to_owned();
        let errors = [
            CoreError::Db(rusqlite::Error::InvalidQuery),
            CoreError::StoreDamaged {
                store: crate::db::StoreKind::Mail,
                source: rusqlite::Error::InvalidQuery,
            },
            CoreError::Io(io::Error::other(text())),
            CoreError::Network(text()),
            CoreError::ResponseTooLarge {
                context: "the page",
                max_bytes: 7,
            },
            CoreError::Imap(text()),
            CoreError::ImapRefused(text()),
            CoreError::ImapParse(text()),
            CoreError::Jmap(text()),
            CoreError::JmapRefused(text()),
            CoreError::Pop3(text()),
            CoreError::Exchange(text()),
            CoreError::ExchangeRefused(text()),
            CoreError::SmtpAuthPolicy {
                detail: text(),
                refresh: false,
            },
            CoreError::NeedsSendPermission(crate::SendPermission::Upload),
            CoreError::SendUncertain(text()),
            CoreError::ScheduledElsewhere,
            CoreError::NotSent(crate::error::CHANGED_ELSEWHERE),
            CoreError::NotSent(crate::error::VERSION_NOT_KEPT),
            CoreError::Smtp(text()),
            CoreError::RecipientsRefused(text()),
            CoreError::Tls(text()),
            CoreError::CertificateNameMismatch(Box::new(CertificateMismatch {
                protocol: "IMAP",
                host: text(),
                port: 993,
                certificate: PresentedCertificate {
                    sha256: "0".repeat(64),
                    names: vec![text()],
                    organization: None,
                    issuer: text(),
                    not_before: None,
                    not_after: None,
                    path: Vec::new(),
                    anchor: PathAnchor::NotFound,
                },
                changed: false,
            })),
            CoreError::KeyExchange(Box::new(KeyExchangeMismatch {
                protocol: "IMAP",
                host: text(),
                port: 993,
                failure: KeyExchangeFailure::NoneInCommon,
                detail: text(),
                asked: false,
            })),
            CoreError::Auth(text()),
            CoreError::AppPasswordNeeded {
                answer: text(),
                for_smtp: false,
            },
            CoreError::NeedsReauth,
            CoreError::CredentialStoreUnavailable(text()),
            CoreError::Keyring(text()),
            CoreError::Mime(text()),
            CoreError::CalDav(text()),
            CoreError::CardDav(text()),
            CoreError::NotACalendar,
            CoreError::CalendarTooLarge,
            CoreError::CalendarBreaksOff,
            CoreError::CalendarNotSent {
                retry_after: None,
                detail: text(),
            },
            CoreError::NotPublic,
            CoreError::NoSecureConnection,
            CoreError::AlreadySubscribed,
            CoreError::NoStoredAddress,
            CoreError::NotFound(text()),
            CoreError::NoArchive(text()),
            CoreError::NotAllowed(crate::models::ActionKind::MarkRead),
            CoreError::NotAllowed(crate::models::ActionKind::Move),
            CoreError::MailIsLeaving,
            CoreError::Offline,
            CoreError::NotConnected(Box::new(CoreError::Network(text()))),
            CoreError::RateLimited {
                service: "imap.example.com".into(),
                kind: crate::error::LimitKind::Requests,
                retry_after: None,
                detail: text(),
            },
            CoreError::AiNotConfigured,
            CoreError::Translation(crate::translate::TranslationError::NotSetUp),
            CoreError::Translation(crate::translate::TranslationError::KeyRefused),
            CoreError::Translation(crate::translate::TranslationError::TooLong),
            CoreError::Translation(crate::translate::TranslationError::SameLanguage),
            CoreError::Translation(crate::translate::TranslationError::Service(text())),
            CoreError::Other(text()),
        ];
        for error in errors {
            has_a_line(&error);
            let said = known(&error.to_string());
            assert_eq!(said.split(", ").next(), Some(error.code()), "{error}");
            assert!(!said.contains("ana"), "{said}");
        }
    }

    /// Doesn't compile without a new kind of error, which then needs a line in
    /// the list above as well.
    fn has_a_line(error: &CoreError) {
        match error {
            CoreError::Db(_)
            | CoreError::StoreDamaged { .. }
            | CoreError::Io(_)
            | CoreError::Network(_)
            | CoreError::ResponseTooLarge { .. }
            | CoreError::Imap(_)
            | CoreError::ImapRefused(_)
            | CoreError::ImapParse(_)
            | CoreError::Jmap(_)
            | CoreError::JmapRefused(_)
            | CoreError::Pop3(_)
            | CoreError::Exchange(_)
            | CoreError::ExchangeRefused(_)
            | CoreError::SmtpAuthPolicy { .. }
            | CoreError::NeedsSendPermission(_)
            | CoreError::SendUncertain(_)
            | CoreError::ScheduledElsewhere
            | CoreError::NotSent(_)
            | CoreError::Smtp(_)
            | CoreError::RecipientsRefused(_)
            | CoreError::Tls(_)
            | CoreError::CertificateNameMismatch(_)
            | CoreError::KeyExchange(_)
            | CoreError::Auth(_)
            | CoreError::AppPasswordNeeded { .. }
            | CoreError::NeedsReauth
            | CoreError::CredentialStoreUnavailable(_)
            | CoreError::Keyring(_)
            | CoreError::Mime(_)
            | CoreError::CalDav(_)
            | CoreError::CardDav(_)
            | CoreError::NotACalendar
            | CoreError::CalendarTooLarge
            | CoreError::CalendarBreaksOff
            | CoreError::CalendarNotSent { .. }
            | CoreError::NotPublic
            | CoreError::NoSecureConnection
            | CoreError::AlreadySubscribed
            | CoreError::NoStoredAddress
            | CoreError::NotFound(_)
            | CoreError::NoArchive(_)
            | CoreError::NotAllowed(_)
            | CoreError::MailIsLeaving
            | CoreError::Offline
            | CoreError::NotConnected(_)
            | CoreError::RateLimited { .. }
            | CoreError::AiNotConfigured
            | CoreError::Translation(_)
            | CoreError::Other(_) => {}
        }
    }

    #[test]
    fn only_words_of_the_apps_own_are_identifiers() {
        for own in ["mark_read", "XOAuth2", "en_US", "local-only"] {
            assert!(is_identifier(own), "{own}");
        }
        for other in ["", "ana@example.com", "a b", "mail.example.com", "42", "é"] {
            assert!(!is_identifier(other), "{other}");
        }
    }

    /// Files that only computers have, and what others print there alone.
    const ON_COMPUTERS: &[&str] = &[
        "/src/agents/bridge.rs",
        "/src/default_email_app.rs",
        "/src/gpu_start.rs",
        "/src/single_instance.rs",
        "/src/window_chrome/",
        "/src/window_places.rs",
        "GPU rendering failed",
        "benchmark screenshot",
        "could not coordinate with other Flectar Mail processes",
        "could not read the sign-in entry",
        "could not remove the GPU start guard",
        "could not save renderer preference",
        "could not update the launcher icon",
        "could not update the sign-in entry",
        "ignoring FLECTAR_PREVIEW_SIZE",
        // The program that starts the system's look from a library, before
        // there is a log, and the library's end.
        "the look to start in can't be saved",
        "the system's look didn't start",
        "\"Error: {error}\"",
    ];

    /// The log takes an event's sentence as it is, so nothing may be put into
    /// one. Values go into fields, where the log can tell what they are.
    /// Android copies what the app prints to the system's log, past all that.
    #[test]
    fn no_sentence_of_the_log_holds_a_value() {
        let core = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut wrong = Vec::new();
        let mut printed = Vec::new();
        let mut events = 0;
        let repository = core.join("../..");
        for sources in [
            core.join("src"),
            repository.join("src"),
            repository.join("platform/android/src"),
            repository.join("platform/ohos/mail/src"),
        ] {
            for file in rust_files(&sources) {
                let source = std::fs::read_to_string(&file).unwrap().replace('\r', "");
                // The log's own tests try what is wrong.
                let source = source.split("mod tests {").next().unwrap();
                for (line, arguments) in logged(source) {
                    events += 1;
                    if holds_a_value(&arguments) {
                        wrong.push(format!("{}:{line}", file.display()));
                    }
                }
                for (line, arguments) in calls(source, &["print", "println", "eprint", "eprintln"])
                {
                    let file = file.display().to_string().replace('\\', "/");
                    let print = format!("{file}:{line}: {}", arguments.join(", "));
                    if holds_an_error(&arguments)
                        && !file.ends_with("_tests.rs")
                        && !ON_COMPUTERS.iter().any(|own| print.contains(own))
                    {
                        printed.push(print);
                    }
                }
            }
        }
        assert!(events > 400, "only {events} events found");
        assert!(
            wrong.is_empty(),
            "These log a sentence with a value in it, which could be anything of the user's:\n{}\n\
             Write a plain sentence and put the values into fields before it, an error or a \
             server's answer into `error`, `reason` or `reply`:\n\
             tracing::warn!(account_id, error = %e, \"imap connect failed\");\n\
             A field named `message` is the sentence itself, so give it another name.\n\
             The fields in `OWN_WORDS` of src/app_log.rs are written as they are, so only the \
             program's own words may go into them.",
            wrong.join("\n")
        );
        assert!(
            printed.is_empty(),
            "These print an error, which a phone's log then has in full:\n{}\n\
             Log it with `tracing::warn!(%error, \"...\")`, or name what only computers \
             print in `ON_COMPUTERS`.",
            printed.join("\n")
        );
    }

    #[test]
    fn a_value_in_a_sentence_is_found() {
        for (source, wrong) in [
            (r#"warn!("failed: {e}")"#, true),
            (r#"tracing::info!(id, "failed: {}", e)"#, true),
            (
                "tracing::info!(\n    id = f(1, 2),\n    \"{SET}\",\n)",
                true,
            ),
            (r#"warn!(id, %message, "refused")"#, true),
            (r#"warn!(message = %e)"#, true),
            (r#"warn!(id, error = %e, "failed")"#, false),
            (r#"warn!(id, error = %message, "failed (again)")"#, false),
            (r#"warn!(quote = '"', text = "{e}", "a {{brace}}")"#, false),
        ] {
            let found = logged(source);
            assert_eq!(found.len(), 1, "{source}");
            assert_eq!(holds_a_value(&found[0].1), wrong, "{source}");
        }
        for (source, wrong) in [
            (r#"eprintln!("failed: {error}")"#, true),
            (r#"eprintln!("failed: {error:?}")"#, true),
            (r#"eprintln!("{}: {}", "failed", error)"#, true),
            (r#"eprintln!("failed: {}", error.to_string())"#, true),
            (r#"eprintln!("failed: {}", e.kind())"#, true),
            (r#"eprintln!("drawn in {:.2} ms", error_free_time)"#, false),
        ] {
            let found = calls(source, &["eprintln"]);
            assert_eq!(found.len(), 1, "{source}");
            assert_eq!(holds_an_error(&found[0].1), wrong, "{source}");
        }
    }

    fn rust_files(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(rust_files(&path));
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
        files
    }

    /// The events in `source`, each with its line and its arguments.
    fn logged(source: &str) -> Vec<(usize, Vec<String>)> {
        calls(source, &["trace", "debug", "info", "warn", "error"])
    }

    /// The calls of `macros` in `source`, each with its line and its arguments.
    fn calls(source: &str, macros: &[&str]) -> Vec<(usize, Vec<String>)> {
        let mut calls = Vec::new();
        for name in macros {
            let call = format!("{name}!(");
            for (start, _) in source.match_indices(&call) {
                let before = source[..start].chars().next_back();
                if before.is_none_or(|c| !c.is_alphanumeric() && c != '_') {
                    let line = source[..start].matches('\n').count() + 1;
                    calls.push((line, arguments(&source[start + call.len()..])));
                }
            }
        }
        calls
    }

    /// What stands between the commas up to the closing parenthesis.
    fn arguments(source: &str) -> Vec<String> {
        let mut arguments = vec![String::new()];
        let mut depth = 0;
        let mut quoted = false;
        let mut chars = source.chars();
        while let Some(c) = chars.next() {
            let argument = arguments.last_mut().unwrap();
            match c {
                '\\' if quoted => {
                    argument.push(c);
                    argument.extend(chars.next());
                    continue;
                }
                '"' => quoted = !quoted,
                '\'' if !quoted && chars.as_str().chars().nth(1) == Some('\'') => {
                    argument.push(c);
                    argument.extend(chars.by_ref().take(2));
                    continue;
                }
                '(' | '[' | '{' if !quoted => depth += 1,
                ')' if !quoted && depth == 0 => break,
                ')' | ']' | '}' if !quoted => depth -= 1,
                ',' if !quoted && depth == 0 => {
                    arguments.push(String::new());
                    continue;
                }
                _ => {}
            }
            argument.push(c);
        }
        arguments
            .iter()
            .map(|argument| argument.trim().to_owned())
            .filter(|argument| !argument.is_empty())
            .collect()
    }

    fn holds_an_error(arguments: &[String]) -> bool {
        const NAMES: [&str; 3] = ["error", "err", "e"];
        arguments.iter().any(|argument| {
            NAMES.contains(&argument.as_str())
                || NAMES.iter().any(|name| {
                    argument.starts_with(&format!("{name}."))
                        || argument.contains(&format!("{{{name}}}"))
                        || argument.contains(&format!("{{{name}:"))
                })
        })
    }

    fn holds_a_value(arguments: &[String]) -> bool {
        arguments.iter().any(|argument| {
            let field = argument.split('=').next().unwrap_or_default();
            field.trim().trim_start_matches(['%', '?']) == "message"
                || argument.starts_with('"')
                    && argument.replace("{{", "").replace("}}", "").contains('{')
        })
    }
}
