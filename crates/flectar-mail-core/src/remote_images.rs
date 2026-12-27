//! Exceptions to blocking remote images. A permission names a sender, never
//! an image host. A domain permission covers only that exact From domain.

pub mod file;

use crate::models::SenderVerification;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Free mail services and list hosts where anyone can have an address.
/// Only individual addresses may be allowed. Sorted for a binary search.
const SHARED_DOMAINS: &[&str] = &[
    "126.com",
    "163.com",
    "aol.com",
    "fastmail.com",
    "gmail.com",
    "gmx.at",
    "gmx.ch",
    "gmx.com",
    "gmx.de",
    "gmx.net",
    "googlegroups.com",
    "googlemail.com",
    "groups.io",
    "hey.com",
    "hotmail.co.uk",
    "hotmail.com",
    "hotmail.de",
    "hotmail.es",
    "hotmail.fr",
    "hotmail.it",
    "icloud.com",
    "live.co.uk",
    "live.com",
    "live.de",
    "live.fr",
    "live.it",
    "mac.com",
    "mail.com",
    "mail.ru",
    "me.com",
    "msn.com",
    "outlook.com",
    "outlook.de",
    "outlook.es",
    "outlook.fr",
    "outlook.it",
    "pm.me",
    "proton.me",
    "protonmail.com",
    "qq.com",
    "substack.com",
    "t-online.de",
    "tuta.com",
    "tuta.io",
    "tutanota.com",
    "web.de",
    "yahoo.co.jp",
    "yahoo.co.uk",
    "yahoo.com",
    "yahoo.de",
    "yahoo.es",
    "yahoo.fr",
    "yahoo.it",
    "yandex.com",
    "yandex.ru",
    "ymail.com",
    "zoho.com",
    "zohomail.com",
];

pub(crate) fn shared_domain(domain: &str) -> bool {
    SHARED_DOMAINS.binary_search(&domain).is_ok()
}

/// Even at 254 bytes per key this leaves ample room in a Sync preference.
/// A concurrent merge observes the same bound as a local edit.
pub const MAX_RULES: usize = 512;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct RemoteImageRule(String);

impl RemoteImageRule {
    /// Accept bare DNS domains and ordinary dot-atom mailboxes, in one form
    /// for the UI and on disk: the ASCII domain, and the local part in lower
    /// case. Nothing authenticates the local part, only the domain, so its
    /// case would only make an exception miss.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        let (local, host) = match input.split_once('@') {
            Some((local, host)) => {
                if local.is_empty()
                    || local.len() > 64
                    || local.split('.').any(str::is_empty)
                    || !local
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
                {
                    return None;
                }
                (Some(local), host)
            }
            None => (None, input),
        };
        if host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        let domain = idna::domain_to_ascii_strict(host).ok()?;
        // Never allow a public suffix, an address literal or a local name.
        psl::domain_str(&domain)?;
        if domain.ends_with('.')
            || domain
                .rsplit('.')
                .next()?
                .bytes()
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let key = match local {
            Some(local) => format!("{}@{domain}", local.to_ascii_lowercase()),
            // An import or synced preference must respect the same limit
            // as the reader, after case and IDNA normalization.
            None if shared_domain(&domain) => return None,
            None => domain,
        };
        (key.len() <= 254).then_some(Self(key))
    }

    /// The receiver's result concerns the From domain. A display badge or
    /// composite authentication alone isn't enough to authorize a fetch.
    pub fn for_sender(address: &str, verification: SenderVerification) -> Option<Self> {
        if !matches!(
            verification,
            SenderVerification::Domain | SenderVerification::Bimi | SenderVerification::Brand
        ) {
            return None;
        }
        Self::parse(address).filter(Self::is_address)
    }

    pub fn is_address(&self) -> bool {
        self.0.contains('@')
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn domain(&self) -> &str {
        self.0.split_once('@').map_or(&self.0, |(_, domain)| domain)
    }

    /// The address's domain, if everyone there may be allowed at once: not
    /// one where anyone can have an address.
    pub fn domain_to_offer(&self) -> Option<&str> {
        let domain = self.domain();
        (self.is_address() && !shared_domain(domain)).then_some(domain)
    }
}

impl std::borrow::Borrow<str> for RemoteImageRule {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

/// Each key is a distinct grant. Sync's three-way object merge can then
/// preserve both a removal and an unrelated addition. Keep the empty map
/// on the wire so removing the last exception also propagates.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RemoteImageRules(BTreeMap<RemoteImageRule, bool>);

impl<'de> Deserialize<'de> for RemoteImageRules {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Bad entries must neither authorize requests nor break Settings.
        let mut rules = Self::default();
        if let Value::Object(entries) = Value::deserialize(deserializer)? {
            for (key, granted) in entries {
                if granted == true
                    && let Some(rule) = RemoteImageRule::parse(&key)
                    && rule.as_str() == key
                {
                    rules.0.insert(rule, true);
                    if rules.len() == MAX_RULES {
                        break;
                    }
                }
            }
        }
        Ok(rules)
    }
}

impl RemoteImageRules {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &RemoteImageRule> {
        self.0.keys()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub fn allows(&self, sender: &RemoteImageRule) -> bool {
        sender.is_address() && (self.contains(sender.as_str()) || self.contains(sender.domain()))
    }

    /// Add all the reviewed entries or none if the list would overflow.
    pub fn extend(&mut self, rules: &[RemoteImageRule]) -> bool {
        let mut next = self.clone();
        for rule in rules {
            next.0.insert(rule.clone(), true);
            if next.len() > MAX_RULES {
                return false;
            }
        }
        *self = next;
        true
    }

    pub fn remove(&mut self, rule: &RemoteImageRule) {
        self.0.remove(rule);
    }

    pub fn retain(&mut self, keep: impl Fn(&RemoteImageRule) -> bool) {
        self.0.retain(|rule, _| keep(rule));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rule(input: &str) -> RemoteImageRule {
        RemoteImageRule::parse(input).unwrap()
    }

    #[test]
    fn mailboxes_and_domains_match_in_one_case_and_idna_form() {
        let mut rules = RemoteImageRules::default();
        assert!(rules.extend(&[rule(" Ada+News@BÜCHER.example "), rule("SHOP.example")]));
        assert_eq!(
            rules
                .iter()
                .map(RemoteImageRule::as_str)
                .collect::<Vec<_>>(),
            ["ada+news@xn--bcher-kva.example", "shop.example"]
        );
        assert!(rules.allows(&rule("Ada+News@xn--bcher-kva.example")));
        assert!(rules.allows(&rule("ada+news@bücher.example")));
        assert!(!rules.allows(&rule("Ada@bücher.example")));
        assert!(rules.allows(&rule("other@shop.example")));
        assert!(!rules.allows(&rule("news@sub.shop.example")));
        assert!(!rules.allows(&rule("news@notshop.example")));
        rules.remove(&rule("shop.example"));
        assert!(!rules.allows(&rule("other@shop.example")));
    }

    #[test]
    fn everyone_at_a_shared_domain_is_never_offered() {
        assert!(SHARED_DOMAINS.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            rule("news@shop.example").domain_to_offer(),
            Some("shop.example")
        );
        // A service's own mail comes from domains of its own.
        assert_eq!(
            rule("no-reply@accounts.google.com").domain_to_offer(),
            Some("accounts.google.com")
        );
        for address in ["someone@gmail.com", "Someone@GMail.com", "a@hotmail.co.uk"] {
            assert_eq!(rule(address).domain_to_offer(), None, "{address}");
        }
        for domain in SHARED_DOMAINS {
            assert_eq!(RemoteImageRule::parse(domain), None, "{domain}");
        }
        // Only an address has a domain to offer.
        assert_eq!(rule("shop.example").domain_to_offer(), None);
    }

    #[test]
    fn require_a_mailbox_and_a_domain_result() {
        use SenderVerification::*;
        for verification in [Domain, Brand, Bimi] {
            assert!(RemoteImageRule::for_sender("me@example.com", verification).is_some());
            assert!(RemoteImageRule::for_sender("example.com", verification).is_none());
        }
        for verification in [None, Microsoft] {
            assert!(RemoteImageRule::for_sender("me@example.com", verification).is_none());
        }
    }

    #[test]
    fn reject_ambiguous_names_hosts_and_public_suffixes() {
        for input in [
            "",
            "a",
            "Ada <me@example.com>",
            "@example.com",
            "a@",
            "a@@example.com",
            "a..b@example.com",
            "a b@example.com",
            "x@a..example.com",
            ".example.com",
            "example.com.",
            "https://example.com",
            "example.com:443",
            "*.example.com",
            "shop.example/path",
            "-example.com",
            "a@localhost",
            "co.uk",
            "github.io",
            "127.0.0.1",
            "x@[::1]",
            "foo_bar.example",
            &format!("{}@example.com", "a".repeat(65)),
        ] {
            assert_eq!(RemoteImageRule::parse(input), None, "{input:?}");
        }
    }

    #[test]
    fn only_explicit_canonical_grants_survive_storage() {
        let rules: RemoteImageRules = serde_json::from_value(json!({
            "example.com": true, "user@example.org": false, "example.net": null,
            "example.ORG": true, "co.uk": true, "a@b.example": "true",
            "Ann@example.com": true
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&rules).unwrap(),
            json!({"example.com":true})
        );
        assert!(
            serde_json::from_value::<RemoteImageRules>(json!("invalid"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn adding_too_many_does_not_partly_grant_an_import() {
        let mut rules = RemoteImageRules::default();
        let batch: Vec<_> = (0..=MAX_RULES)
            .map(|i| rule(&format!("{i}@example.com")))
            .collect();
        assert!(!rules.extend(&batch));
        assert!(rules.is_empty());
        assert!(rules.extend(&batch[..MAX_RULES]));
        assert!(rules.extend(&batch[..1]));
        assert_eq!(rules.len(), MAX_RULES);
    }
}
