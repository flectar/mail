//! The address of a calendar published on the web, and which requests may
//! follow from it. Whoever has the address can read the calendar, so nothing
//! here gives it away: it has no `Debug`, and no error repeats any of it.

use std::net::IpAddr;

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use url::{Host, Url};

use crate::error::{CoreError, Result};
use crate::net::{proxy, public_https, public_ip};

const MAX_BYTES: usize = 16 * 1024;

/// The name and password a server asks for before it sends its calendar.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub username: String,
    pub password: String,
}

pub(super) struct Address {
    pub(super) url: Url,
    pub(super) login: Option<Login>,
    /// It comes from a link, which must not lead into the network this device
    /// is in. One that someone typed may be of a server at home.
    pub(super) public_only: bool,
    /// It asked for a connection that isn't secure (http), and got one that
    /// is.
    pub(super) made_secure: bool,
}

/// How a request goes to the server of an address.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// As to any server the user entered.
    Entered,
    /// Only to a server on the public internet.
    Public,
}

impl Address {
    /// The address `entered`, which may leave out https. webcal is another
    /// name for http (its entry at IANA), and http would show the address to
    /// everyone on the way, so both open over https, but for a server on this
    /// device.
    pub(super) fn of(entered: &str, login: Option<Login>, public_only: bool) -> Result<Self> {
        let (entered, own) = without_login(entered);
        if entered.len() > MAX_BYTES {
            return Err(CoreError::NotACalendar);
        }
        let (scheme, rest) = entered
            .split_once("://")
            .unwrap_or(("https", entered.as_str()));
        let made_secure = match scheme.to_ascii_lowercase().as_str() {
            "https" | "webcals" => false,
            "http" | "webcal" => true,
            _ => return Err(CoreError::NotACalendar),
        };
        let scheme = if made_secure { "http" } else { "https" };
        let mut url =
            Url::parse(&format!("{scheme}://{rest}")).map_err(|_| CoreError::NotACalendar)?;
        url.set_fragment(None);
        let made_secure = made_secure && !on_this_device(&url);
        if made_secure && url.set_scheme("https").is_err() {
            return Err(CoreError::NotACalendar);
        }
        Ok(Self {
            url,
            login: login.or(own),
            public_only,
            made_secure,
        })
    }

    /// The address as the credential store has it.
    pub(super) fn secret(&self) -> String {
        let mut url = self.url.clone();
        if let Some(login) = &self.login {
            let encoded = |part: &str| utf8_percent_encode(part, NON_ALPHANUMERIC).to_string();
            // An address with a host takes both.
            let _ = url.set_username(&encoded(&login.username));
            let _ = url.set_password(Some(&encoded(&login.password)));
        }
        url.into()
    }

    /// The login for a request to `url`: only the server it was entered for
    /// gets it.
    pub(super) fn login_at(&self, url: &Url) -> Option<&Login> {
        self.login.as_ref().filter(|_| self.is_for(url))
    }

    /// Whether `url` is at the server this address, and so its login, is for.
    pub(super) fn is_for(&self, url: &Url) -> bool {
        url.origin() == self.url.origin()
    }

    /// How to ask `url`, which is this address or one that its server
    /// redirects to. `local` says whether this address is of the network the
    /// device is in. A redirect never leaves https, nor leads from the
    /// internet into that network.
    pub(super) fn way_to(&self, url: &Url, local: bool) -> Result<Way> {
        let entered = !self.public_only && url.host() == self.url.host();
        let secure =
            url.scheme() == "https" || (entered && url.scheme() == "http" && on_this_device(url));
        if secure && (entered || (local && !self.public_only)) {
            return Ok(Way::Entered);
        }
        if url.scheme() != "https" {
            return Err(CoreError::NoSecureConnection);
        }
        public_https::url_on_any_port(url.as_str()).map(|_| Way::Public)
    }

    /// Whether its server, whose answer came from `answered`, is in the
    /// network the device is in. A name doesn't say so: whoever has it can
    /// give it an address there beside the one that answers. Behind a proxy
    /// only an address without a name says so, as the answer is the proxy's.
    pub(super) fn is_local(&self, answered: Option<IpAddr>) -> bool {
        let server = match self.url.host() {
            Some(Host::Ipv4(address)) => Some(address.into()),
            Some(Host::Ipv6(address)) => Some(address.into()),
            _ => answered.filter(|_| proxy::http_proxy(proxy::Owner::App, &self.url).is_none()),
        };
        server.is_some_and(|address| !public_ip(address))
    }
}

/// Whether `url` is a link to a calendar to subscribe to (webcal), rather
/// than to a page.
pub fn is_link(url: &str) -> bool {
    url.trim().split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("webcal") || scheme.eq_ignore_ascii_case("webcals")
    })
}

/// `entered` without the name and password it may have before its server's
/// name (RFC 3986 section 3.2.1), and those.
pub fn without_login(entered: &str) -> (String, Option<Login>) {
    let entered = entered.trim();
    let start = entered.find("://").map_or(0, |at| at + 3);
    let (scheme, rest) = entered.split_at(start);
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let Some(at) = rest[..end].rfind('@') else {
        return (entered.to_owned(), None);
    };
    let (username, password) = rest[..at].split_once(':').unwrap_or((&rest[..at], ""));
    let decoded = |part: &str| percent_decode_str(part).decode_utf8_lossy().into_owned();
    let login = Login {
        username: decoded(username),
        password: decoded(password),
    };
    (format!("{scheme}{}", &rest[at + 1..]), Some(login))
}

fn on_this_device(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(entered: &str) -> Address {
        Address::of(entered, None, false).unwrap_or_else(|_| panic!("{entered}"))
    }

    #[test]
    fn an_address_opens_over_https() {
        let https = "https://league.example/s3cret/basic.ics";
        for (entered, made_secure) in [
            (https, false),
            ("league.example/s3cret/basic.ics#games", false),
            ("webcals://league.example/s3cret/basic.ics", false),
            ("  webcal://league.example/s3cret/basic.ics\n", true),
            ("WebCal://league.example:80/s3cret/basic.ics", true),
            ("http://league.example/s3cret/basic.ics", true),
        ] {
            let address = typed(entered);
            assert_eq!(address.url.as_str(), https, "{entered}");
            assert_eq!(address.made_secure, made_secure, "{entered}");
        }
        for (entered, opens) in [
            (
                "http://192.168.1.4:5232/a.ics",
                "https://192.168.1.4:5232/a.ics",
            ),
            ("http://localhost:5232/a.ics", "http://localhost:5232/a.ics"),
            ("webcal://127.0.0.1/a.ics", "http://127.0.0.1/a.ics"),
        ] {
            assert_eq!(typed(entered).url.as_str(), opens);
        }
        assert!(is_link("WEBCALS://league.example/a.ics"));
        assert!(!is_link(https) && !is_link("webcal:a.ics"));
        for refused in [
            "file:///s3cret",
            "ftp://league.example/s3cret",
            "https://league.example:s3cret/",
            "",
        ] {
            let Err(error) = Address::of(refused, None, false) else {
                panic!("{refused}");
            };
            assert!(!format!("{error} {error:?}").contains("s3cret"));
        }
    }

    #[test]
    fn a_login_leaves_the_address_and_stays_with_its_server() {
        let address = typed("https://ann%40home:p%3Aw%2541@nas.example/a.ics");
        assert_eq!(address.url.as_str(), "https://nas.example/a.ics");
        let kept = Address::of(&address.secret(), None, false).unwrap_or_else(|_| panic!());
        assert_eq!(kept.url, address.url);
        let at = |url: &str| kept.login_at(&Url::parse(url).unwrap()).cloned();
        let login = at("https://nas.example/b.ics").unwrap();
        assert_eq!(
            (login.username.as_str(), login.password.as_str()),
            ("ann@home", "p:w%41")
        );
        for other in [
            "https://nas.example:8443/a.ics",
            "http://nas.example/a.ics",
            "https://cdn.example/a.ics",
        ] {
            assert!(at(other).is_none(), "{other}");
        }
        // An @ further on is no login.
        let (address, login) = without_login("https://nas.example/ann@home.ics");
        assert_eq!(address, "https://nas.example/ann@home.ics");
        assert!(login.is_none());
    }

    #[test]
    fn a_redirect_stays_on_https_and_out_of_the_local_network() {
        let way = |address: &Address, to: &str, local| {
            address.way_to(&Url::parse(to).unwrap(), local).ok()
        };
        let club = typed("https://club.example/a.ics");
        let home = typed("https://192.168.1.4:5232/a.ics");
        let linked =
            Address::of("https://club.example/a.ics", None, true).unwrap_or_else(|_| panic!());
        for (address, to, local, expected) in [
            (
                &club,
                "https://club.example:8443/b.ics",
                false,
                Some(Way::Entered),
            ),
            (&club, "https://cdn.example/a.ics", false, Some(Way::Public)),
            (&club, "https://192.168.1.4/a.ics", false, None),
            (&club, "https://127.0.0.1/a.ics", false, None),
            (&club, "http://club.example/a.ics", false, None),
            (
                &home,
                "https://192.168.1.4:5232/b.ics",
                true,
                Some(Way::Entered),
            ),
            (&home, "https://192.168.1.5/a.ics", true, Some(Way::Entered)),
            (&home, "http://192.168.1.5/a.ics", true, None),
            (
                &linked,
                "https://club.example/a.ics",
                false,
                Some(Way::Public),
            ),
            (&linked, "https://192.168.1.4/a.ics", true, None),
        ] {
            assert_eq!(way(address, to, local), expected, "{to}");
        }
        let refused = |to: &str| {
            let refused = club.way_to(&Url::parse(to).unwrap(), false);
            refused.err().map(|error| error.code())
        };
        let insecure = refused("http://cdn.example/a.ics");
        assert_eq!(insecure, Some("no_secure_connection"));
        assert_eq!(refused("https://192.168.1.4/a.ics"), Some("not_public"));
    }

    /// Whoever has a name can give it an address in the local network beside
    /// the one that answers.
    #[test]
    fn a_server_is_where_its_answer_came_from() {
        let (there, here) = (
            Some(IpAddr::from([93, 184, 215, 14])),
            Some(IpAddr::from([192, 168, 1, 4])),
        );
        // This name leads to this device, whatever answers.
        let named = typed("https://localhost/a.ics");
        assert!(!named.is_local(there) && named.is_local(here));
        assert!(!named.is_local(None));
        let club = typed("https://club.example/a.ics");
        assert!(!club.is_local(there) && club.is_local(here));
        // An address without a name is its own word.
        assert!(typed("https://192.168.1.4/a.ics").is_local(there));
        assert!(!typed("https://93.184.215.14/a.ics").is_local(here));
    }
}
