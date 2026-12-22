//! Portable exceptions. Keep the two scopes separate so a malformed address
//! in a file can never turn into a domain permission.

use super::{MAX_RULES, RemoteImageRule, RemoteImageRules};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_FILE_BYTES: usize = 192 * 1024;
const FORMAT: &str = "flectar-mail-remote-images";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    format: String,
    version: u8,
    addresses: Vec<String>,
    domains: Vec<String>,
}

pub fn export(rules: &RemoteImageRules) -> Vec<u8> {
    let mut addresses = Vec::new();
    let mut domains = Vec::new();
    for rule in rules.iter() {
        if rule.is_address() {
            addresses.push(rule.as_str().to_owned());
        } else {
            domains.push(rule.as_str().to_owned());
        }
    }
    serde_json::to_vec_pretty(&File {
        format: FORMAT.into(),
        version: 1,
        addresses,
        domains,
    })
    .expect("lists of strings serialize to JSON")
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    Invalid,
    TooLarge,
    TooMany,
}

/// Return only the grants the user would add. The caller displays these
/// exact keys before applying them in one transaction, without reopening
/// the file or re-adding a duplicate that was revoked during review.
pub fn preview(
    bytes: &[u8],
    current: &RemoteImageRules,
) -> Result<Vec<RemoteImageRule>, ImportError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ImportError::TooLarge);
    }
    let file: File = serde_json::from_slice(bytes).map_err(|_| ImportError::Invalid)?;
    if file.format != FORMAT || file.version != 1 {
        return Err(ImportError::Invalid);
    }
    let mut additions = BTreeSet::new();
    for (entries, address) in [(file.addresses, true), (file.domains, false)] {
        for key in entries {
            let rule = RemoteImageRule::parse(&key)
                .filter(|rule| rule.is_address() == address)
                .ok_or(ImportError::Invalid)?;
            if !current.contains(rule.as_str()) {
                additions.insert(rule);
                if current.len() + additions.len() > MAX_RULES {
                    return Err(ImportError::TooMany);
                }
            }
        }
    }
    Ok(additions.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(addresses: &[&str], domains: &[&str]) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "format": FORMAT, "version": 1, "addresses": addresses, "domains": domains
        }))
        .unwrap()
    }

    #[test]
    fn imports_are_additive_deduplicated_and_reviewed_once() {
        let mut current = RemoteImageRules::default();
        let domain = RemoteImageRule::parse("shop.example").unwrap();
        assert!(current.extend(std::slice::from_ref(&domain)));
        let bytes = file(
            &["Ada@BÜCHER.example", "Ada@xn--bcher-kva.example"],
            &["SHOP.example", "news.example"],
        );
        let additions = preview(&bytes, &current).unwrap();
        assert_eq!(additions.len(), 2);
        // A removal on another device while reviewing the file stands.
        current.remove(&domain);
        assert!(current.extend(&additions));
        assert!(!current.contains("shop.example"));
        let saved = export(&current);
        assert_eq!(
            preview(&saved, &RemoteImageRules::default()).unwrap(),
            additions
        );
        assert_eq!(preview(&saved, &current), Ok(vec![]));
    }

    #[test]
    fn shared_mail_services_can_only_be_imported_by_address() {
        let current = RemoteImageRules::default();
        let addresses = ["News@GMail.com"];
        assert_eq!(
            preview(&file(&addresses, &[]), &current).unwrap()[0].as_str(),
            "news@gmail.com"
        );
        assert_eq!(
            preview(&file(&addresses, &["GMail.com"]), &current),
            Err(ImportError::Invalid)
        );
    }

    #[test]
    fn a_bad_entry_or_ambiguous_format_rejects_the_whole_file() {
        let current = RemoteImageRules::default();
        for bytes in [
            file(&["user@shop.example", "shop.example"], &[]),
            file(&[], &["user@shop.example"]),
            file(&["user@shop.example"], &["co.uk"]),
            br#"{"version":1,"addresses":[],"domains":[]}"#.to_vec(),
            br#"{"format":"flectar-mail-remote-images","version":2,"addresses":[],"domains":[]}"#.to_vec(),
            br#"{"format":"flectar-mail-remote-images","version":1,"addresses":[],"domains":[],"loadRemoteImages":true}"#.to_vec(),
        ] {
            assert_eq!(preview(&bytes, &current), Err(ImportError::Invalid));
        }
        assert_eq!(
            preview(&vec![0; MAX_FILE_BYTES + 1], &current),
            Err(ImportError::TooLarge)
        );
    }

    #[test]
    fn a_full_export_fits_and_an_overflow_never_partly_imports() {
        let domain = format!(
            "{}.{}.{}.example",
            "a".repeat(60),
            "b".repeat(60),
            "c".repeat(60)
        );
        let rules: Vec<_> = (0..MAX_RULES)
            .map(|n| RemoteImageRule::parse(&format!("{n:060}@{domain}")).unwrap())
            .collect();
        let mut current = RemoteImageRules::default();
        assert!(current.extend(&rules));
        let bytes = export(&current);
        assert_eq!(
            preview(&bytes, &RemoteImageRules::default()).unwrap(),
            rules
        );
        assert_eq!(
            preview(&file(&[], &["shop.example"]), &current),
            Err(ImportError::TooMany)
        );
    }
}
