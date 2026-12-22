//! The servers an account allows DHE key exchange (#721), and how the app
//! finds out that a server needs it.
//!
//! A server that turns down every TLS version and cipher suite the app
//! offers may still offer DHE, which RFC 10015 3 retires in TLS 1.2. When
//! that happens while an account is set up or its settings are saved, the
//! app connects once more with only the DHE suites and the groups checked in
//! advance (`ffdhe`), inside `probe`. That connection checks the server's
//! certificate as usual and ends as soon as the handshake succeeds, before
//! anything is sent over it, credentials included. Only such a handshake
//! makes the account's form offer to allow DHE for that server, and the
//! user decides. Allowed, the server gets the DHE suites after all the
//! others, so it moves to ECDHE or TLS 1.3 by itself once it offers them.

use crate::error::{CoreError, Result};
use crate::models::DheServer;
use rustls::{AlertDescription, PeerMisbehaved};
use std::fmt;
use std::future::Future;

/// The most servers one account allows DHE: its incoming and outgoing
/// servers need two, and a few more cover servers it moved between.
const MOST_SERVERS: usize = 16;

/// Whether `servers` allow DHE for the server at `host` and `port`.
pub(super) fn allowed(servers: &[DheServer], host: &str, port: u16) -> bool {
    servers.iter().any(|server| server.is_for(host, port))
}

/// Refuse lists that the app couldn't have made, as from a damaged backup or
/// a synced record.
pub fn validate(servers: &[DheServer]) -> Result<()> {
    let invalid =
        || CoreError::Tls("A server this account allows older encryption is invalid.".into());
    if servers.len() > MOST_SERVERS {
        return Err(invalid());
    }
    if servers
        .iter()
        .any(|server| server.host.is_empty() || server.host.len() > 253 || server.port == 0)
    {
        return Err(invalid());
    }
    Ok(())
}

/// Keep the servers the account has: one it no longer uses would allow DHE
/// again if it went back to it.
pub fn retain_for_servers(allowed: &mut Vec<DheServer>, servers: &[(&str, u16)]) {
    allowed.retain(|allowed| {
        servers
            .iter()
            .any(|(host, port)| !host.is_empty() && allowed.is_for(host, *port))
    });
}

tokio::task_local! {
    /// The server `probe` asks about.
    static PROBE: (String, u16);
}

/// Run `work`, a connection to the server at `host` and `port`, offering
/// only DHE with the groups checked in advance. Its handshake ends as soon
/// as it succeeds, with [`KeyExchangeFailure::DheAvailable`], so nothing is
/// sent over the connection.
pub async fn probe<F: Future>(host: &str, port: u16, work: F) -> F::Output {
    PROBE.scope((host.to_owned(), port), work).await
}

/// Whether a connection to `host` and `port` is the one `probe` asks about.
pub(super) fn probing(host: &str, port: u16) -> bool {
    PROBE
        .try_with(|(probed, probed_port)| *probed_port == port && probed.eq_ignore_ascii_case(host))
        .unwrap_or(false)
}

/// What a failed handshake says about the key exchange a server offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyExchangeFailure {
    /// The server turned down every version and cipher suite offered.
    NoneInCommon,
    /// It offers DHE with a group checked in advance (`probe` found it).
    DheAvailable,
    /// It offers DHE, but with a group that wasn't checked.
    DheUnchecked,
    /// A server allowed DHE picked a group that wasn't checked, so its
    /// parameters changed since it was allowed.
    DheChanged,
}

/// A probe's handshake that succeeded with DHE, which `handshake` turns into
/// an error so that the connection goes no further.
#[derive(Debug)]
pub(super) struct DheOffered;

impl fmt::Display for DheOffered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the server offers only older encryption (DHE key exchange)")
    }
}

impl std::error::Error for DheOffered {}

/// A server that picked DHE, offered for it, with a group that wasn't
/// checked in advance: in a probe, or for a server the account allows DHE
/// (`allowed`).
#[derive(Debug)]
pub(super) struct DheUnchecked {
    pub(super) allowed: bool,
}

impl fmt::Display for DheUnchecked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "the server picked DHE key exchange with parameters that weren't checked in advance",
        )
    }
}

impl std::error::Error for DheUnchecked {}

/// Whether a failed handshake was about the key exchange, and how.
pub fn failure(error: &std::io::Error) -> Option<KeyExchangeFailure> {
    let inner = error.get_ref()?;
    if inner.is::<DheOffered>() {
        return Some(KeyExchangeFailure::DheAvailable);
    }
    if let Some(unchecked) = inner.downcast_ref::<DheUnchecked>() {
        return Some(if unchecked.allowed {
            KeyExchangeFailure::DheChanged
        } else {
            KeyExchangeFailure::DheUnchecked
        });
    }
    match inner.downcast_ref::<rustls::Error>()? {
        // What servers send when nothing offered suits them (RFC 5246
        // 7.4.1.3, RFC 7919 4).
        rustls::Error::AlertReceived(
            AlertDescription::HandshakeFailure | AlertDescription::InsufficientSecurity,
        ) => Some(KeyExchangeFailure::NoneInCommon),
        _ => None,
    }
}

/// `error`, of a connection that offered DHE, as `DheUnchecked` when the
/// server picked a group that isn't listed. `allowed`: the connection is to
/// a server the account allows DHE, not a probe.
pub(super) fn unchecked_group(error: std::io::Error, allowed: bool) -> std::io::Error {
    let picked_unlisted = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|error| {
            matches!(
                error,
                rustls::Error::PeerMisbehaved(PeerMisbehaved::SelectedUnofferedKxGroup)
            )
        });
    if picked_unlisted {
        std::io::Error::new(std::io::ErrorKind::InvalidData, DheUnchecked { allowed })
    } else {
        error
    }
}

/// A connection to one of an account's servers that failed over the key
/// exchange, with the server it was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyExchangeMismatch {
    /// "IMAP", "POP3" or "SMTP".
    pub protocol: &'static str,
    pub host: String,
    pub port: u16,
    pub failure: KeyExchangeFailure,
    /// What the TLS library said.
    pub detail: String,
    /// The app already asked the server whether it offers older encryption,
    /// or the account allows it already, so the error doesn't point to the
    /// account's settings for it.
    pub asked: bool,
}

impl KeyExchangeMismatch {
    /// The entry that allows DHE for this server.
    pub fn allowed(&self) -> DheServer {
        DheServer {
            host: self.host.clone(),
            port: self.port,
        }
    }
}

impl fmt::Display for KeyExchangeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            protocol,
            host,
            port,
            ..
        } = self;
        match self.failure {
            KeyExchangeFailure::NoneInCommon => {
                write!(
                    f,
                    "{protocol} {host}:{port}: {}. The server and this app have no TLS version or cipher suite in common. Servers that offer only outdated encryption need an update from their administrator.",
                    self.detail
                )?;
                if !self.asked {
                    f.write_str(" If the server offers only older encryption, saving the account's settings lets you allow it for this server.")?;
                }
                Ok(())
            }
            KeyExchangeFailure::DheAvailable => write!(
                f,
                "{protocol} {host}:{port} offers only older encryption (DHE key exchange), which Flectar Mail uses only for servers you allow."
            ),
            KeyExchangeFailure::DheUnchecked => write!(
                f,
                "{protocol} {host}:{port}: the server offers only older encryption, with parameters Flectar Mail can't check. Ask your provider to update its servers."
            ),
            KeyExchangeFailure::DheChanged => write!(
                f,
                "{protocol} {host}:{port}: the server's older encryption now uses parameters Flectar Mail can't check. Ask your provider to update its servers."
            ),
        }
    }
}

/// The result of a connection check of an account being set up or saved,
/// `checked`, and if it failed because the server turned down every suite
/// offered, of `retry` run as a `probe` of that server: whether it offers
/// DHE with a group checked in advance. The probe reports only that or an
/// unchecked group, or a certificate issued for other names; anything else,
/// a timeout included, leaves `checked` as it was. Servers the account
/// already allows DHE aren't probed again.
pub async fn check<T, F: Future<Output = Result<T>>>(
    mut checked: Result<T>,
    allowed: &[DheServer],
    retry: impl FnOnce() -> F,
) -> Result<T> {
    let Err(CoreError::KeyExchange(mismatch)) = &mut checked else {
        return checked;
    };
    if mismatch.failure != KeyExchangeFailure::NoneInCommon {
        return checked;
    }
    // Saving the settings again would change nothing: the server is asked
    // below, or allowed already.
    mismatch.asked = true;
    if self::allowed(allowed, &mismatch.host, mismatch.port) {
        return checked;
    }
    let (host, port) = (mismatch.host.clone(), mismatch.port);
    match probe(&host, port, retry()).await {
        Err(CoreError::KeyExchange(found))
            if found.host == host
                && found.port == port
                && matches!(
                    found.failure,
                    KeyExchangeFailure::DheAvailable | KeyExchangeFailure::DheUnchecked
                ) =>
        {
            Err(CoreError::KeyExchange(found))
        }
        // A server that offers only DHE shows its certificate only to the
        // probe, so one issued for other names is offered from here, to be
        // accepted as usual. Saving again then finds the DHE.
        Err(CoreError::CertificateNameMismatch(found))
            if found.host == host && found.port == port =>
        {
            Err(CoreError::CertificateNameMismatch(found))
        }
        _ => checked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str, port: u16) -> DheServer {
        DheServer {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn lists_hold_servers_the_app_could_have_added() {
        validate(&[server("imap.sina.com", 993)]).unwrap();
        validate(&[]).unwrap();
        assert!(validate(&[server("", 993)]).is_err());
        assert!(validate(&[server("imap.sina.com", 0)]).is_err());
        assert!(validate(&[server(&"a".repeat(254), 993)]).is_err());
        assert!(validate(&vec![server("imap.sina.com", 993); MOST_SERVERS + 1]).is_err());
    }

    #[test]
    fn servers_count_by_host_and_port() {
        let servers = [server("IMAP.Sina.com", 993)];
        assert!(allowed(&servers, "imap.sina.com", 993));
        assert!(!allowed(&servers, "imap.sina.com", 143));
        assert!(!allowed(&servers, "smtp.sina.com", 993));
        let mut kept = vec![server("imap.sina.com", 993), server("pop.sina.com", 995)];
        retain_for_servers(&mut kept, &[("imap.sina.com", 993), ("smtp.sina.com", 465)]);
        assert_eq!(kept, [server("imap.sina.com", 993)]);
    }

    #[tokio::test]
    async fn a_probe_is_for_one_server() {
        assert!(!probing("imap.sina.com", 993));
        probe("imap.sina.com", 993, async {
            assert!(probing("IMAP.SINA.COM", 993));
            assert!(!probing("imap.sina.com", 143));
            assert!(!probing("smtp.sina.com", 993));
        })
        .await;
    }

    fn failed(error: rustls::Error) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, error)
    }

    #[test]
    fn failures_are_told_apart() {
        let alert = |description| failed(rustls::Error::AlertReceived(description));
        assert_eq!(
            failure(&alert(AlertDescription::HandshakeFailure)),
            Some(KeyExchangeFailure::NoneInCommon)
        );
        assert_eq!(
            failure(&alert(AlertDescription::InsufficientSecurity)),
            Some(KeyExchangeFailure::NoneInCommon)
        );
        // A TLS 1.0 server can't be helped: rustls has TLS 1.2 and 1.3 only.
        assert_eq!(failure(&alert(AlertDescription::ProtocolVersion)), None);
        let unlisted = failed(rustls::Error::PeerMisbehaved(
            PeerMisbehaved::SelectedUnofferedKxGroup,
        ));
        assert_eq!(
            failure(&unchecked_group(unlisted, false)),
            Some(KeyExchangeFailure::DheUnchecked)
        );
        let changed = failed(rustls::Error::PeerMisbehaved(
            PeerMisbehaved::SelectedUnofferedKxGroup,
        ));
        assert_eq!(
            failure(&unchecked_group(changed, true)),
            Some(KeyExchangeFailure::DheChanged)
        );
        let offered = std::io::Error::other(DheOffered);
        assert_eq!(failure(&offered), Some(KeyExchangeFailure::DheAvailable));
        let eof = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof");
        assert_eq!(failure(&eof), None);
    }

    fn mismatch(failure: KeyExchangeFailure) -> CoreError {
        CoreError::KeyExchange(Box::new(KeyExchangeMismatch {
            protocol: "IMAP",
            host: "imap.sina.com".into(),
            port: 993,
            failure,
            detail: "received fatal alert: HandshakeFailure".into(),
            asked: false,
        }))
    }

    const SAVING: &str = "saving the account's settings lets you allow it";

    #[tokio::test]
    async fn only_a_server_turning_every_suite_down_is_probed() {
        let probed = || async {
            assert!(probing("imap.sina.com", 993));
            Err::<(), _>(mismatch(KeyExchangeFailure::DheAvailable))
        };
        let offer = check(Err(mismatch(KeyExchangeFailure::NoneInCommon)), &[], probed)
            .await
            .unwrap_err();
        assert!(
            offer.to_string().contains("offers only older encryption"),
            "{offer}"
        );
        // Allowed already: the error stays.
        let kept = check(
            Err(mismatch(KeyExchangeFailure::NoneInCommon)),
            &[server("imap.sina.com", 993)],
            probed,
        )
        .await
        .unwrap_err();
        assert!(
            kept.to_string().contains("no TLS version or cipher suite"),
            "{kept}"
        );
        // Neither points to the settings again, as a failed sync does.
        assert!(!kept.to_string().contains(SAVING), "{kept}");
        let synced = mismatch(KeyExchangeFailure::NoneInCommon);
        assert!(synced.to_string().contains(SAVING), "{synced}");
        // Other errors aren't probed, and a probe that fails otherwise keeps
        // the first error.
        let unprobed = || async { panic!("probed") };
        let other = check::<(), _>(Err(CoreError::Tls("x".into())), &[], unprobed)
            .await
            .unwrap_err();
        assert_eq!(other.to_string(), "tls error: x");
        let timed_out = check(
            Err(mismatch(KeyExchangeFailure::NoneInCommon)),
            &[],
            || async { Err::<(), _>(CoreError::Network("IMAP connect timed out".into())) },
        )
        .await
        .unwrap_err();
        assert!(
            timed_out.to_string().contains("no TLS version"),
            "{timed_out}"
        );
        assert!(!timed_out.to_string().contains(SAVING), "{timed_out}");
    }

    fn name_mismatch(host: &str) -> CoreError {
        use crate::net::tls::{CertificateMismatch, PresentedCertificate};
        CoreError::CertificateNameMismatch(Box::new(CertificateMismatch {
            protocol: "IMAP",
            host: host.into(),
            port: 993,
            certificate: PresentedCertificate {
                sha256: "ab".repeat(32),
                names: vec!["mail.provider.example".into()],
                organization: None,
                issuer: "Example CA".into(),
                not_before: None,
                not_after: None,
                path: Vec::new(),
                anchor: crate::net::tls::PathAnchor::NotFound,
            },
            changed: false,
        }))
    }

    #[tokio::test]
    async fn a_probe_shows_a_certificate_issued_for_other_names() {
        // The server's certificate shows only to the probe, which offers DHE.
        let found = check(
            Err::<(), _>(mismatch(KeyExchangeFailure::NoneInCommon)),
            &[],
            || async { Err(name_mismatch("imap.sina.com")) },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&found, CoreError::CertificateNameMismatch(found) if found.host == "imap.sina.com"),
            "{found}"
        );
        // One for another server isn't this server's.
        let kept = check(
            Err::<(), _>(mismatch(KeyExchangeFailure::NoneInCommon)),
            &[],
            || async { Err(name_mismatch("smtp.sina.com")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(kept, CoreError::KeyExchange(_)), "{kept}");
    }
}
