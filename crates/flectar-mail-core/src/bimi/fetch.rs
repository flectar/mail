//! Downloads the files a domain's logo needs, from addresses strangers
//! choose: only from the internet, never from the user's own network.

use crate::error::{CoreError, Result};
use crate::net::proxy::{Owner, Route, SharedClient, http_route};
use reqwest::{
    StatusCode,
    dns::{Addrs, Name, Resolve, Resolving},
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

static CLIENT: SharedClient = SharedClient::new(|builder| {
    builder
        .user_agent("Flectar Mail")
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .dns_resolver(Arc::new(PublicOnly))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let secure = attempt
                .previous()
                .first()
                .is_none_or(|first| first.scheme() == "https");
            let allowed = if secure {
                is_allowed(attempt.url())
            } else {
                is_public(attempt.url())
            };
            if attempt.previous().len() > 3 || !allowed {
                attempt.error("the address leads elsewhere")
            } else {
                attempt.follow()
            }
        }))
});

/// Whether what is asked about `domain` goes straight to the network.
pub(super) fn connects_directly(domain: &str) -> bool {
    Url::parse(&format!("https://{domain}/"))
        .is_ok_and(|url| matches!(http_route(Owner::App, &url), Some(Route::Direct)))
}

/// Whether a certificate may come from `url`.
pub(super) fn is_allowed(url: &Url) -> bool {
    url.scheme() == "https" && is_public(url)
}

/// A named server on the internet, on its scheme's own port.
fn is_public(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.host(), Some(url::Host::Domain(host)) if psl::domain(host.as_bytes())
            .is_some_and(|domain| domain.suffix().is_known()))
}

/// What `url` holds, or `None` when its server says there is nothing to use
/// there. An error means it is worth asking again later.
pub(super) async fn bytes(url: &Url, max_bytes: usize) -> Result<Option<Vec<u8>>> {
    let failed = |error: reqwest::Error| CoreError::Network(error.without_url().to_string());
    // A proxy that came in between would be asked for the name instead.
    if !matches!(http_route(Owner::App, url), Some(Route::Direct)) {
        return Err(CoreError::Network("logos don't go through a proxy".into()));
    }
    let client = CLIENT.get(Owner::App).map_err(failed)?;
    let mut response = match client.get(url.clone()).send().await {
        Ok(response) => response,
        Err(error) if error.is_redirect() => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let status = response.status();
    if status.is_client_error()
        && status != StatusCode::REQUEST_TIMEOUT
        && status != StatusCode::TOO_MANY_REQUESTS
    {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(CoreError::Network(format!("the server answered {status}")));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > max_bytes {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// The list of revoked certificates that all of `addresses` hold, from the
/// first that answers. Its authority signed it, so plain HTTP will do, as
/// RFC 5280 section 8 has it.
pub(super) async fn first_of(addresses: &[String], max_bytes: usize) -> Result<Vec<u8>> {
    let mut last = CoreError::Network("no list of revoked certificates can be asked for".into());
    for address in addresses {
        let Some(url) = Url::parse(address).ok().filter(is_public) else {
            continue;
        };
        match bytes(&url, max_bytes).await {
            Ok(Some(list)) => return Ok(list),
            Ok(None) => {}
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Leaves out the addresses of the user's own network, which a name on the
/// internet can point to.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| on_the_internet(address.ip()))
                .collect();
            if found.is_empty() {
                return Err("the name has no address on the internet".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// Whether `address` is on the internet, by the registries of addresses with
/// a special purpose (RFC 6890). 198.18.0.0/15 counts, which local tools
/// stand in for any server.
fn on_the_internet(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, third, _] = address.octets();
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_documentation()
                || first == 0
                || first >= 224
                || (first == 100 && (64..128).contains(&second))
                || (first == 192 && second == 0 && third == 0))
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            if let Some(address) = address.to_ipv4_mapped() {
                return on_the_internet(address.into());
            }
            // Networks with IPv6 only reach IPv4 servers through these
            // (RFC 6052).
            if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return on_the_internet(embedded(address).into());
            }
            // Nor through the old tunnels, 6to4 and Teredo, which can wrap a
            // private address.
            (segments[0] & 0xe000) == 0x2000
                && segments[0] != 0x2002
                && segments[..2] != [0x2001, 0]
                && segments[..2] != [0x2001, 0xdb8]
        }
    }
}

fn embedded(address: Ipv6Addr) -> Ipv4Addr {
    let octets = address.octets();
    Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_comes_only_from_a_named_server_over_https() {
        let allowed = |url: &str| is_allowed(&Url::parse(url).unwrap());
        assert!(allowed("https://logo.brand.com/a.pem?b=c"));
        for url in [
            "http://logo.brand.com/a.pem",
            "https://logo.brand.com:8443/a.pem",
            "https://me@logo.brand.com/a.pem",
            "https://localhost/a.pem",
            "https://printer.local/a.pem",
            "https://intranet/a.pem",
            "https://192.168.1.1/a.pem",
            "https://[fd00::1]/a.pem",
            "https://93.184.215.14/a.pem",
            "file:///etc/passwd",
        ] {
            assert!(!allowed(url), "{url}");
        }
    }

    #[test]
    fn names_never_lead_into_the_user_s_own_network() {
        let public = |address: &str| on_the_internet(address.parse().unwrap());
        for address in [
            "93.184.215.14",
            "2606:4700::1111",
            "64:ff9b::5db8:d70e",
            "::ffff:93.184.215.14",
        ] {
            assert!(public(address), "{address}");
        }
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:192.168.1.1",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "2001::a00:1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!public(address), "{address}");
        }
    }
}
