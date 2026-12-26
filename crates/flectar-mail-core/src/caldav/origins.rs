//! Which servers a CalDAV or CardDAV connection's password goes to.

use std::sync::{Mutex, PoisonError};
use url::{Host, Origin, Url};

/// The server the user entered and, when that server keeps the account's
/// calendars or address books on another host, that one host too.
pub(crate) struct Origins {
    server: Url,
    home_set: Mutex<Option<Origin>>,
}

impl Origins {
    pub(crate) fn new(server: Url) -> Self {
        Self {
            server,
            home_set: Mutex::new(None),
        }
    }

    pub(crate) fn include(&self, url: &Url) -> bool {
        let origin = url.origin();
        origin == self.server.origin() || self.home_set().as_ref() == Some(&origin)
    }

    /// Add the origin of the home set the server named, in place of an
    /// earlier one. False, with nothing added, when it may not be there (see
    /// [`may_hold_home_set`]).
    pub(crate) fn follow_home_set(&self, home_set: &Url) -> bool {
        let allowed = may_hold_home_set(&self.server, home_set);
        *self.home_set() = allowed.then(|| home_set.origin());
        allowed
    }

    fn home_set(&self) -> std::sync::MutexGuard<'_, Option<Origin>> {
        self.home_set.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether the home set of an account on `server` may be at `home_set`: on
/// the same origin, or on another host of the same registrable domain, as
/// iCloud's are. A home set may be on any server (RFC 4791 §6.2.1, RFC 6352
/// §7.1.1), but the password goes there too. The other host has to use HTTPS
/// on its standard port, and the domain has to be under a suffix the Public
/// Suffix List knows, so numeric addresses and local names only match
/// themselves.
pub(crate) fn may_hold_home_set(server: &Url, home_set: &Url) -> bool {
    server.origin() == home_set.origin()
        || https_site(server)
            .zip(https_site(home_set))
            .is_some_and(|(server, home_set)| server == home_set)
}

fn https_site(url: &Url) -> Option<&str> {
    // The URL parser leaves out a scheme's standard port.
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let Some(Host::Domain(host)) = url.host() else {
        return None;
    };
    psl::suffix(host.as_bytes()).filter(|suffix| suffix.is_known())?;
    psl::domain_str(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn may_hold(server: &str, home_set: &str) -> bool {
        may_hold_home_set(&Url::parse(server).unwrap(), &Url::parse(home_set).unwrap())
    }

    #[test]
    fn a_home_set_may_be_on_another_host_of_the_domain() {
        for (server, home_set) in [
            (
                "https://caldav.icloud.com/",
                "https://p52-caldav.icloud.com:443/123/calendars/",
            ),
            (
                "https://contacts.icloud.com/",
                "https://p52-contacts.icloud.com:443/123/carddavhome/",
            ),
            ("https://dav.example.co.uk/", "https://cal.example.co.uk/"),
            // The same server, whatever it is.
            ("https://192.0.2.1/", "https://192.0.2.1/cal/"),
            ("http://localhost:8080/", "http://localhost:8080/cal/"),
            ("https://dav.internal:8443/", "https://dav.internal:8443/a/"),
        ] {
            assert!(may_hold(server, home_set), "{server} {home_set}");
        }
    }

    #[test]
    fn a_home_set_may_not_be_anywhere_else() {
        for (server, home_set) in [
            // Another domain, however alike.
            ("https://caldav.icloud.com/", "https://icloud.com.example/"),
            ("https://caldav.icloud.com/", "https://evil-icloud.com/"),
            // Customers of one provider, and domains of one registry.
            ("https://ada.github.io/", "https://bob.github.io/"),
            ("https://github.io/", "https://bob.github.io/"),
            ("https://dav.example.co.uk/", "https://dav.other.co.uk/"),
            // Without TLS, or another service of the host.
            ("https://caldav.icloud.com/", "http://caldav.icloud.com/"),
            (
                "https://caldav.icloud.com/",
                "http://p52-caldav.icloud.com/",
            ),
            (
                "https://caldav.icloud.com/",
                "https://caldav.icloud.com:8443/",
            ),
            (
                "https://caldav.icloud.com/",
                "https://p52-caldav.icloud.com:8443/",
            ),
            ("https://dav.example.com:8443/", "https://cal.example.com/"),
            // Numeric addresses and local names.
            ("https://caldav.icloud.com/", "https://192.0.2.1/"),
            ("https://192.0.2.1/", "https://192.0.2.2/"),
            ("https://[2001:db8::1]/", "https://[2001:db8::2]/"),
            ("https://caldav.icloud.com/", "http://127.0.0.1/"),
            ("https://caldav.icloud.com/", "https://localhost/"),
            (
                "https://dav.office.internal/",
                "https://cal.office.internal/",
            ),
        ] {
            assert!(!may_hold(server, home_set), "{server} {home_set}");
        }
    }

    #[test]
    fn only_the_server_and_its_latest_home_set_are_included() {
        let url = |url: &str| Url::parse(url).unwrap();
        let origins = Origins::new(url("https://caldav.icloud.com/"));
        let (first, second) = (
            url("https://p52-caldav.icloud.com/1/calendars/"),
            url("https://p53-caldav.icloud.com/1/calendars/"),
        );
        assert!(!origins.include(&first));
        assert!(origins.follow_home_set(&first));
        assert!(origins.include(&first));
        assert!(origins.include(&url("https://caldav.icloud.com/1/principal/")));
        assert!(!origins.include(&second));

        assert!(origins.follow_home_set(&second));
        assert!(origins.include(&second));
        assert!(!origins.include(&first));

        assert!(!origins.follow_home_set(&url("https://dav.example.com/")));
        assert!(!origins.include(&url("https://dav.example.com/")));
        assert!(!origins.include(&second));
    }
}
