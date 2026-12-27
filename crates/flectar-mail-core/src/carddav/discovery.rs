//! RFC 6764/6352 discovery from a service URL to address-book collections.

use super::{
    http::{Transport, validated_url},
    xml,
};
use crate::caldav::{
    collection_identity,
    discovery::{HomeLists, NamedHomes, same_resource},
    origins::may_hold_home_set,
};
use crate::error::{CoreError, Result};
use crate::models::CardDavKind;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAddressBook {
    pub url: String,
    pub display_name: Option<String>,
    pub read_only: bool,
    /// The server says it is somebody else's, or in their home set.
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub principal_url: Option<String>,
    pub home_set_url: String,
    /// The server says that home set is the user's own.
    pub is_own: bool,
    pub addressbooks: Vec<DiscoveredAddressBook>,
    /// Home sets that didn't list all their address books now: nothing says
    /// that a book in one of them is gone.
    pub unread: Vec<String>,
}

/// Resolve a (possibly relative) href against the URL it came from, whose
/// origin it must not leave.
pub fn resolve(base: &str, href: &str) -> Result<String> {
    let (base, joined) = join(base, href)?;
    if joined.origin() != base.origin() {
        return Err(super::err(
            "address-book href changed origin; refusing to forward credentials",
        ));
    }
    Ok(joined.to_string())
}

/// Resolve the home set the principal at `principal` names, which may be on
/// another host (see [`may_hold_home_set`]).
fn resolve_home_set(principal: &str, href: &str) -> Result<String> {
    let (principal, home_set) = join(principal, href)?;
    if !may_hold_home_set(&principal, &home_set) {
        return Err(super::err(
            "address-book href changed origin; refusing to forward credentials",
        ));
    }
    Ok(home_set.to_string())
}

fn join(base: &str, href: &str) -> Result<(url::Url, url::Url)> {
    let base = validated_url(base)?;
    let joined = base
        .join(href)
        .map_err(|e| super::err(format!("invalid href: {e}")))?;
    validated_url(joined.as_str())?;
    Ok((base, joined))
}

/// PROPFIND `url`. `step` names what is there, such as the principal, in the
/// error, which leaves the address out.
async fn propfind(
    t: &dyn Transport,
    step: &str,
    url: &str,
    depth: &str,
    body: String,
) -> Result<xml::Multistatus> {
    let response = t
        .request(
            "PROPFIND",
            url,
            Some(depth),
            &[],
            Some("application/xml; charset=utf-8"),
            Some(body),
        )
        .await?;
    if response.status != 207 {
        return Err(super::err(format!(
            "PROPFIND {step}: HTTP {}",
            response.status
        )));
    }
    xml::parse(&response.body)
}

/// The address books of a connection of `kind` at `base_url`, which keeps
/// the home set at `kept`.
pub async fn discover_for(
    kind: CardDavKind,
    t: &dyn Transport,
    base_url: &str,
    kept: Option<&str>,
) -> Result<Discovery> {
    match kind {
        CardDavKind::Generic => discover_again(t, base_url, kept).await,
        CardDavKind::Google => super::google::discover(t, base_url).await,
        CardDavKind::Microsoft => Err(super::err("Outlook contacts use Microsoft Graph")),
    }
}

pub async fn discover(t: &dyn Transport, base_url: &str) -> Result<Discovery> {
    discover_again(t, base_url, None).await
}

/// As [`discover`], for a connection that keeps the home set at `kept`.
pub async fn discover_again(
    t: &dyn Transport,
    base_url: &str,
    kept: Option<&str>,
) -> Result<Discovery> {
    validated_url(base_url)?;
    // A pasted collection URL is a useful and common shortcut.
    if let Ok(multistatus) = propfind(t, "address", base_url, "0", xml::collections()).await
        && let Some(item) = multistatus.items.iter().find(|item| item.is_addressbook)
    {
        return Ok(Discovery {
            principal_url: None,
            home_set_url: base_url.into(),
            is_own: false,
            addressbooks: vec![DiscoveredAddressBook {
                url: base_url.into(),
                display_name: item.display_name.clone(),
                read_only: item.can_write == Some(false),
                shared: false,
            }],
            unread: Vec::new(),
        });
    }

    let mut principal = None;
    let mut unreached = false;
    for candidate in [
        base_url.to_owned(),
        resolve(base_url, "/.well-known/carddav")?,
    ] {
        match propfind(t, "address", &candidate, "0", xml::principal()).await {
            Ok(ms) => {
                if let Some(href) = ms.items.iter().find_map(|item| item.principal.clone()) {
                    principal = Some(resolve(&candidate, &href)?);
                    break;
                }
            }
            Err(error @ (CoreError::NeedsReauth | CoreError::RateLimited { .. })) => {
                return Err(error);
            }
            Err(error) => unreached |= matches!(error, CoreError::Offline),
        }
    }
    // Contacts that sync wait for the network, and try again soon.
    if principal.is_none() && unreached {
        return Err(CoreError::Offline);
    }
    let principal = principal.ok_or_else(|| super::err("no current-user-principal found"))?;
    let named = home_sets(t, &principal).await?;
    let mut unread = named.unread(&principal);
    let first = named
        .homes
        .first()
        .ok_or_else(|| super::err("no addressbook-home-set found"))?;
    t.follow_home_set(first)?;
    let mut lists = HomeLists::of(named.homes, kept, |listed: &Listed| listed.own)
        .ok_or_else(|| super::err("no addressbook-home-set found"))?;
    while let Some(home) = lists.pop() {
        let listed = list_home_set(t, &home, &principal).await;
        lists.put(home, listed)?;
    }
    let chosen = lists.choose()?;
    unread.extend(chosen.unread);
    // The user's own come first, as the first is where new contacts go.
    let mut addressbooks = Vec::new();
    for listed in chosen.lists {
        unread.extend(listed.cut_off);
        addressbooks.extend(listed.books);
    }
    let mut found = HashSet::new();
    addressbooks
        .retain(|book: &DiscoveredAddressBook| found.insert(collection_identity(&book.url)));
    if addressbooks.is_empty() {
        return Err(super::err("no address books found on the server"));
    }
    Ok(Discovery {
        principal_url: Some(principal),
        home_set_url: chosen.home,
        is_own: chosen.is_own,
        addressbooks,
        unread,
    })
}

/// The home sets the principal at `principal` names, in its order, which
/// means nothing (RFC 6352 §7.1.1).
async fn home_sets(t: &dyn Transport, principal: &str) -> Result<NamedHomes> {
    let answer = propfind(t, "principal", principal, "0", xml::home_set()).await?;
    let mut named = NamedHomes {
        whole: answer.complete,
        ..NamedHomes::default()
    };
    for href in answer.items.iter().flat_map(|item| &item.home_sets) {
        if named.homes.is_empty() {
            named.homes.push(resolve_home_set(principal, href)?);
            continue;
        }
        let (principal, home) = join(principal, href)?;
        named.add(&principal, &home);
    }
    Ok(named)
}

/// What a home set lists.
struct Listed {
    books: Vec<DiscoveredAddressBook>,
    /// Whether it is the user's own, when the server says whose it is
    /// (DAV:owner, RFC 3744 §5.1).
    own: Option<bool>,
    /// The home set, when its answer didn't come to its end.
    cut_off: Option<String>,
}

/// The address books in the home set at `home` of the principal at
/// `principal`.
async fn list_home_set(t: &dyn Transport, home: &str, principal: &str) -> Result<Listed> {
    let answer = propfind(t, "home set", home, "1", xml::collections()).await?;
    let is_users = |owner: &String| same_resource(home, owner, principal);
    let own = answer
        .items
        .iter()
        .find(|item| same_resource(home, &item.href, home))
        .and_then(|item| item.owner.as_ref())
        .map(is_users);
    let books = answer
        .items
        .iter()
        .filter(|item| item.is_addressbook && !item.href.is_empty())
        .map(|item| {
            Ok(DiscoveredAddressBook {
                url: resolve(home, &item.href)?,
                display_name: item.display_name.clone(),
                read_only: item.can_write == Some(false),
                shared: !item.owner.as_ref().map(is_users).or(own).unwrap_or(true),
            })
        })
        .collect::<Result<_>>()?;
    Ok(Listed {
        books,
        own,
        cut_off: (!answer.complete).then(|| home.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carddav::http::{DavResponse, MockTransport};
    fn response(body: &str) -> DavResponse {
        DavResponse {
            status: 207,
            body: body.into(),
            etag: None,
            location: None,
        }
    }

    #[tokio::test]
    async fn discovers_a_standard_addressbook_home() {
        let not_book = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let principal = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/me/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let home = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><d:response><d:href>/principals/me/</d:href><d:propstat><d:prop><c:addressbook-home-set><d:href>/dav/addressbooks/me/</d:href></c:addressbook-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let books = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><d:response><d:href>/dav/addressbooks/me/contacts/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:addressbook/></d:resourcetype><d:displayname>Contacts</d:displayname><d:current-user-privilege-set><d:privilege><d:read/></d:privilege></d:current-user-privilege-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let transport = MockTransport::new(vec![
            response(not_book),
            response(principal),
            response(home),
            response(books),
        ]);
        let found = discover(&transport, "https://dav.example.test/")
            .await
            .unwrap();
        assert_eq!(
            found.home_set_url,
            "https://dav.example.test/dav/addressbooks/me/"
        );
        assert_eq!(
            found.addressbooks[0].display_name.as_deref(),
            Some("Contacts")
        );
        assert!(found.addressbooks[0].read_only);
    }

    #[test]
    fn refuses_cross_origin_hrefs() {
        assert!(resolve("https://dav.example.test/", "https://evil.example/a/").is_err());
    }

    /// iCloud's principal on contacts.icloud.com, and the account's home set
    /// at `home_set`.
    fn icloud(home_set: &str) -> MockTransport {
        let answer = |href: &str, prop: &str| {
            response(&format!(
                r#"<multistatus xmlns="DAV:"><response><href>{href}</href><propstat><prop>{prop}</prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#
            ))
        };
        MockTransport::new(vec![
            answer("/", "<resourcetype><collection/></resourcetype>"),
            answer(
                "/",
                "<current-user-principal><href>/123/principal/</href></current-user-principal>",
            ),
            answer(
                "/123/principal/",
                &format!(
                    r#"<addressbook-home-set xmlns="urn:ietf:params:xml:ns:carddav"><href xmlns="DAV:">{home_set}</href></addressbook-home-set>"#
                ),
            ),
            answer(
                "/123/carddavhome/card/",
                r#"<resourcetype><collection/><addressbook xmlns="urn:ietf:params:xml:ns:carddav"/></resourcetype>"#,
            ),
        ])
    }

    /// The books of the user's own home set come first, in whatever order
    /// the principal names the home sets.
    #[tokio::test]
    async fn the_kept_home_set_is_the_users_own() {
        let answer = |items: &[(&str, &str)]| {
            let items: String = items
                .iter()
                .map(|(path, props)| {
                    format!(
                        "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{props}</d:prop>\
                         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    )
                })
                .collect();
            response(&format!(
                "<d:multistatus xmlns:d=\"DAV:\" \
                 xmlns:c=\"urn:ietf:params:xml:ns:carddav\">{items}</d:multistatus>"
            ))
        };
        let book = "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype>";
        let transport = MockTransport::new(vec![
            answer(&[("/", "")]),
            answer(&[(
                "/",
                "<d:current-user-principal><d:href>/me/</d:href></d:current-user-principal>",
            )]),
            answer(&[(
                "/me/",
                "<c:addressbook-home-set><d:href>/card/kim/</d:href><d:href>/card/me/</d:href>\
                 </c:addressbook-home-set>",
            )]),
            answer(&[
                ("/card/kim/", "<d:owner><d:href>/kim/</d:href></d:owner>"),
                ("/card/kim/team/", book),
            ]),
            answer(&[
                ("/card/me/", "<d:owner><d:href>/me/</d:href></d:owner>"),
                ("/card/me/own/", book),
            ]),
        ]);
        let found = discover(&transport, "https://dav.test/").await.unwrap();
        assert_eq!(found.home_set_url, "https://dav.test/card/me/");
        let books: Vec<&str> = found.addressbooks.iter().map(|b| b.url.as_str()).collect();
        assert_eq!(
            books,
            [
                "https://dav.test/card/me/own/",
                "https://dav.test/card/kim/team/"
            ]
        );
    }

    #[tokio::test]
    async fn icloud_keeps_the_address_book_on_another_host() {
        let transport = icloud("https://p52-contacts.icloud.com:443/123/carddavhome/");
        let found = discover(&transport, "https://contacts.icloud.com/")
            .await
            .unwrap();
        assert_eq!(
            found.principal_url.as_deref(),
            Some("https://contacts.icloud.com/123/principal/")
        );
        assert_eq!(
            found.home_set_url,
            "https://p52-contacts.icloud.com/123/carddavhome/"
        );
        assert_eq!(
            found.addressbooks[0].url,
            "https://p52-contacts.icloud.com/123/carddavhome/card/"
        );
    }

    #[tokio::test]
    async fn a_home_set_elsewhere_is_never_asked() {
        for home_set in [
            "https://contacts.example.com/123/carddavhome/",
            "https://icloud.com.example.com/123/carddavhome/",
            "http://p52-contacts.icloud.com/123/carddavhome/",
            "https://p52-contacts.icloud.com:8443/123/carddavhome/",
            "https://192.0.2.1/123/carddavhome/",
        ] {
            let transport = icloud(home_set);
            assert!(
                discover(&transport, "https://contacts.icloud.com/")
                    .await
                    .is_err(),
                "{home_set}"
            );
            let seen = transport.seen.lock().unwrap();
            assert_eq!(seen.len(), 3, "{home_set}");
            assert!(
                seen.iter()
                    .all(|request| request.1.starts_with("https://contacts.icloud.com/")),
                "{home_set}"
            );
        }
    }
}
