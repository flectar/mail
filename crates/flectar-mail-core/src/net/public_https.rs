//! Requests to an https address that comes from outside the app, such as the
//! link in a mail or the address of a calendar. They never reach this device
//! or a local network, not even through a name that resolves to one.

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use url::{Host, Url};

use super::{proxy, public_ip, tls};
use crate::error::{CoreError, Result};

const MAX_URL_BYTES: usize = 16 * 1024;

/// `value` as the address of a public https server. The errors don't repeat
/// it, as it may be a secret one.
pub(crate) fn url(value: &str) -> Result<Url> {
    if value.len() > MAX_URL_BYTES {
        return Err(CoreError::Network("the address is too long".into()));
    }
    let url = Url::parse(value)
        .map_err(|error| CoreError::Network(format!("invalid address: {error}")))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(CoreError::Network(
            "only a credential-free https address on port 443 is allowed".into(),
        ));
    }
    if literal_address(&url).is_some_and(|address| !public_ip(address)) {
        return Err(not_public());
    }
    Ok(url)
}

/// A client for one request to `url`, as [`url()`] gave it. It connects only
/// to the public address checked here, keeps no cookies and follows no
/// redirects.
pub(crate) async fn client(url: &Url) -> Result<reqwest::Client> {
    let mut client = tls::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("flectar-mail/", env!("CARGO_PKG_VERSION")));
    match proxy::http_proxy(proxy::Owner::App, url) {
        // The proxy looks the name up. Looking it up here as well would send
        // the lookup past the proxy, so only an address in the URL is checked.
        Some(proxy) => {
            let proxy = reqwest::Proxy::all(proxy.as_str())
                .map_err(|error| CoreError::Network(error.to_string()))?;
            client = client.proxy(proxy);
        }
        None => {
            client = client.no_proxy();
            if let Some(Host::Domain(host)) = url.host() {
                let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, 443))
                    .await
                    .map_err(|_| CoreError::Offline)?
                    .collect();
                if addresses.iter().any(|address| !public_ip(address.ip())) {
                    return Err(not_public());
                }
                let address = addresses.first().ok_or_else(not_public)?;
                client = client.resolve(host, *address);
            }
        }
    }
    client
        .build()
        .map_err(|error| CoreError::Network(error.to_string()))
}

/// The address a URL names in place of a host name.
fn literal_address(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        Host::Ipv4(address) => Some(address.into()),
        Host::Ipv6(address) => Some(address.into()),
        Host::Domain(_) => None,
    }
}

fn not_public() -> CoreError {
    CoreError::Network("the address isn't on the public internet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_credentialed_addresses_are_refused() {
        assert!(url("https://example.com/u").is_ok());
        for value in [
            "https://127.0.0.1/u",
            "https://[::1]/u",
            "https://169.254.169.254/latest/meta-data",
            "https://user:secret@example.com/u",
            "https://example.com:444/u",
            "https://example.com/u#fragment",
            "http://example.com/u",
        ] {
            assert!(url(value).is_err(), "{value}");
        }
    }
}
