//! What a server's Authentication-Results field says against the sender of a
//! message, which the line above the message tells.
//!
//! Many harmless messages fail a check: a mailing list changes the text, a
//! forward comes from another server, a newsletter service sends for a shop.
//! So "couldn't confirm" is only for a message that nothing confirms, or whose
//! domain asks for such mail to be quarantined or rejected. Any other that came
//! through another domain gets that domain's name.

use super::authentication::{AuthenticationResult, AuthenticationResults};
use super::{dkim_domain, domain_of, domains_aligned, sender_verification};
use crate::models::{Address, DoubtReason, FailedChecks, SenderDoubt};

/// What `field`, which reads as `read`, says against the domain of `from`. None
/// when nothing does, or the field confirms the sender.
pub(super) fn sender_doubt(
    field: &str,
    read: Option<&AuthenticationResults>,
    from: Option<&Address>,
) -> Option<SenderDoubt> {
    let from_domain = from.map_or("", |from| domain_of(&from.email));
    if field.trim().is_empty() || from_domain.is_empty() {
        return None;
    }
    let past_receiver = match read {
        Some(_) => None,
        None => AuthenticationResults::read_past_receiver(field),
    };
    let Some(read) = read.or(past_receiver.as_ref()) else {
        return Some(SenderDoubt {
            reason: DoubtReason::Unclear,
            failed: FailedChecks::default(),
        });
    };
    if sender_verification(&read.results, from).is_verified() {
        return None;
    }
    let reason = reason(&read.results, from_domain)?;
    let failed = |method| {
        read.results
            .iter()
            .any(|result| result.gave(method, "fail"))
    };
    Some(SenderDoubt {
        reason,
        failed: FailedChecks {
            spf: failed("spf"),
            dkim: failed("dkim"),
            dmarc: failed("dmarc"),
        },
    })
}

fn reason(results: &[AuthenticationResult], from_domain: &str) -> Option<DoubtReason> {
    let of = |method: &str| results.iter().find(|result| result.is(method));
    let gave = |method: &str, outcome: &str| {
        let mut of_method = results.iter();
        of_method.any(|result| result.gave(method, outcome))
    };
    let dmarc = of("dmarc");
    // Microsoft weighs all checks together into compauth, "Uses the From:
    // domain as the basis of evaluation", and gives a reason:
    // https://learn.microsoft.com/en-us/defender-office-365/message-headers-eop-mdo
    let because = of("compauth")
        .and_then(|compauth| compauth.property("reason"))
        .unwrap_or_default();
    // An answer that a message couldn't be delivered, or mail that another
    // system received first, whose server the checks then judged.
    if gave("compauth", "none") && ["501", "502", "905"].contains(&because) {
        return None;
    }
    let judged = dmarc.and_then(|dmarc| dmarc.property("header.from"));
    if judged.is_some_and(|domain| !domain.is_empty() && !same_organization(domain, from_domain)) {
        return Some(DoubtReason::Unclear);
    }

    let refused = gave("compauth", "fail");
    if dmarc.is_some_and(asks_for_strictness)
        || refused && ["000", "002", "010", "601"].contains(&because)
    {
        return Some(DoubtReason::Unconfirmed);
    }

    // SPF's is the server that handed the message over last.
    let passed: Vec<Option<String>> = results
        .iter()
        .filter(|result| result.passed("spf"))
        .map(spf_domain)
        .chain(
            results
                .iter()
                .filter(|result| result.passed("dkim"))
                .map(|result| dkim_domain(result).and_then(host_name)),
        )
        .collect();
    let mut named = passed.iter().flatten();
    let through = named
        .find(|domain| !same_organization(domain, from_domain))
        .map(|domain| DoubtReason::Through(domain.clone()));
    if refused {
        return through.or(Some(DoubtReason::Unconfirmed));
    }
    let own = gave("dmarc", "pass")
        || gave("dmarc", "bestguesspass")
        || passed
            .iter()
            .flatten()
            .any(|domain| same_organization(domain, from_domain));
    if own && !gave("dmarc", "fail") {
        return None;
    }
    if through.is_some() {
        return through;
    }
    if own || gave("compauth", "softpass") {
        return None;
    }
    // A check that couldn't run leaves it open when it was the sender's own.
    // Microsoft gives DMARC's error as "action" too.
    let own_domain = |domain: Option<String>| {
        domain.is_some_and(|domain| same_organization(&domain, from_domain))
    };
    let undecided = results.iter().any(|result| {
        result.gave("dmarc", "temperror")
            || result.gave("spf", "temperror") && own_domain(spf_domain(result))
            || result.gave("dkim", "temperror")
                && own_domain(dkim_domain(result).and_then(host_name))
    }) || dmarc
        .and_then(|dmarc| dmarc.property("action"))
        .is_some_and(|action| action.eq_ignore_ascii_case("temperror"));
    if !passed.is_empty() || undecided {
        return Some(DoubtReason::Unclear);
    }
    // Every message from outside has an SPF result. Without one the server
    // checked nothing, as with mail inside an organization.
    let checked = of("spf").is_some() || gave("dkim", "fail") || gave("dmarc", "fail");
    checked.then_some(DoubtReason::Unconfirmed)
}

/// Whether DMARC failed and the domain asks for such mail to be quarantined or
/// rejected. Gmail gives its policy only in the comment after the result, with
/// what Gmail did: "(p=REJECT sp=REJECT dis=QUARANTINE)". Microsoft gives what it
/// did as "action", where "oreject" is a rejection it overrode. "pct.reject"
/// asks for quarantine, as the domain spared this message the rejection, and
/// "pct.quarantine" for nothing (RFC 7489 section 6.6.4).
/// Gmail doesn't say whether "p" or "sp", the policy for subdomains, applied. So
/// a subdomain that "sp=NONE" leaves alone counts as strict when "p" is.
fn asks_for_strictness(dmarc: &AuthenticationResult) -> bool {
    if !dmarc.gave("dmarc", "fail") {
        return false;
    }
    let strict = |policy: &str| {
        policy.eq_ignore_ascii_case("quarantine") || policy.eq_ignore_ascii_case("reject")
    };
    let mut words = dmarc
        .comment
        .split(|character: char| character.is_ascii_whitespace() || "()".contains(character));
    words.any(|word| {
        word.split_once('=').is_some_and(|(name, policy)| {
            (name.eq_ignore_ascii_case("p") || name.eq_ignore_ascii_case("dis")) && strict(policy)
        })
    }) || dmarc.property("action").is_some_and(|action| {
        strict(action)
            || action.eq_ignore_ascii_case("oreject")
            || action.eq_ignore_ascii_case("pct.reject")
    })
}

/// The domain a passing SPF result is about: that of the envelope sender, or
/// the server's name for itself when there is none (RFC 7208 section 2.4).
fn spf_domain(result: &AuthenticationResult) -> Option<String> {
    let of = |property: &str| result.property(property).and_then(host_name);
    of("smtp.mailfrom").or_else(|| of("smtp.helo"))
}

/// The domain of `value`, an address or a domain, when it is one.
fn host_name(value: &str) -> Option<String> {
    let domain = domain_of(value).trim_end_matches('.').to_lowercase();
    let plain = |character: char| character.is_alphanumeric() || "-_.".contains(character);
    (domain.len() <= 253 && domain.contains('.') && domain.chars().all(plain)).then_some(domain)
}

/// Whether two domains belong to one organization: mail.example.com and
/// bounce.example.com do. This is close to relaxed alignment, which finds the
/// organization with DNS queries (RFC 9989 section 4.10). The public suffix
/// list stands in for them, as in RFC 7489 section 3.2. This only keeps a line
/// away. Who counts as confirmed goes by the stricter `domains_aligned`.
fn same_organization(a: &str, b: &str) -> bool {
    let registered = |domain: &str| {
        let domain = domain.trim().trim_end_matches('.').to_lowercase();
        psl::domain_str(&domain).map(str::to_owned)
    };
    domains_aligned(a, b) || registered(a).is_some_and(|a| registered(b) == Some(a))
}

#[cfg(test)]
mod tests;
