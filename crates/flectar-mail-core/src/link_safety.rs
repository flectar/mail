//! Links in received mail that may not lead where they seem to (#257): a
//! link's address as people should read it, and what to warn about before
//! one opens, when its text names another site or its site's name could
//! pass for another.

use idna::uts46::{AsciiDenyList, Hyphens, Uts46};
use std::borrow::Cow;
use unicode_script::{Script, UnicodeScript};
use unicode_security::mixed_script::AugmentedScriptSet;
use unicode_security::{RestrictionLevel, RestrictionLevelDetection};
use url::{Host, Position, Url};

mod ascii_lookalikes;

/// What to tell the user before a link of a message opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkWarning {
    /// The link's text is an address on another site than the one the
    /// link opens, as Thunderbird warns. Senders do that to count clicks,
    /// and scams to look like a site the reader trusts.
    Mismatch {
        /// The site the text names, as `shown_address` writes it.
        text_site: String,
        /// The address the text shows, which the reader can go to instead.
        text_url: String,
        /// The site the link opens, past any link checker the reader's own
        /// mail service sent it through.
        link_site: String,
        /// That site is a numeric address on the internet, which sites
        /// rarely use and scams often do.
        numeric: bool,
    },
    /// The site's name has letters that could pass for others, such as
    /// Cyrillic ones that look Latin. `site` is the name as the address
    /// shows it, with those labels in ASCII, as Punycode spells them.
    Lookalike { site: String },
}

/// The warning a link of a message needs before it opens, if any. `text`
/// is what the link shows, or "" when it shows no text of its own, as an
/// address written out in plain text.
pub fn warning(url: &str, text: &str) -> Option<LinkWarning> {
    let link = Url::parse(url).ok().filter(is_web)?;
    let target = unwrapped(&link);
    for url in [&link, target.as_ref()] {
        if let Some(Host::Domain(domain)) = url.host()
            && imitates(domain)
        {
            return Some(LinkWarning::Lookalike {
                site: site_name(url),
            });
        }
    }
    let shown = text_address(text)?;
    let (target_host, shown_host) = (target.host()?, shown.host()?);
    if same_site(&target_host, &shown_host) {
        return None;
    }
    Some(LinkWarning::Mismatch {
        text_site: site_name(&shown),
        text_url: shown.to_string(),
        link_site: site_name(&target),
        numeric: on_the_internet(&target_host),
    })
}

/// `url` as a link's tooltip and menus show it, which is how people
/// should read it: without a user name and password, which can make the
/// start of an address look like another site's, and with its site as
/// `site_name` writes it. Directional isolates in this label are for
/// display only. Copy and Open always use the underlying destination.
pub fn shown_address(url: &str) -> String {
    let Some(mut link) = Url::parse(url).ok().filter(is_web) else {
        return crate::display::address(url).into_owned();
    };
    // A web address with a host always takes these.
    let _ = link.set_username("");
    let _ = link.set_password(None);
    let shown = format!(
        "{}{}{}",
        &link[..Position::BeforeHost],
        site_name(&link),
        &link[Position::AfterHost..]
    );
    match crate::display::address(&shown) {
        std::borrow::Cow::Borrowed(_) => shown,
        std::borrow::Cow::Owned(label) => label,
    }
}

/// `address` as the reader shows it: its domain in the letters it was
/// registered in unless a label could pass for another, which shows in
/// ASCII (xn--…) using the same UTS #39 checks as `site_name`. Addresses
/// without a domain, or with a numeric literal or a domain IDNA rejects,
/// show as trimmed.
pub fn shown_email(address: &str) -> String {
    let trimmed = address.trim();
    let Some((local, domain)) = trimmed.rsplit_once('@') else {
        return trimmed.to_owned();
    };
    if local.is_empty() || domain.is_empty() || domain.starts_with('[') {
        return trimmed.to_owned();
    }
    let (domain_body, trailing_dot) = match domain.strip_suffix('.') {
        Some(rest) if !rest.is_empty() => (rest, "."),
        _ => (domain, ""),
    };
    let (shown, result) = Uts46::new().to_user_interface(
        domain_body.as_bytes(),
        AsciiDenyList::URL,
        Hyphens::Allow,
        |label, tld, _| reads_as_itself(label, tld),
    );
    if result.is_err() {
        return trimmed.to_owned();
    }
    format!("{local}@{shown}{trailing_dot}")
}

/// Whether `name`, as it was written, stands for a person. One that shows
/// nothing doesn't, and neither does one that reads as an email address: an
/// "@" inside it, in any of its widths, unless an ordinary space is on both
/// sides and the word after it has no dot. "Doe, Jane @ Berlin" is a name.
pub fn names_a_person(name: &str) -> bool {
    let shows_nothing = |text: &str| {
        text.chars().all(|c| {
            c.is_control()
                || crate::is_blank(c)
                || crate::shapes_words(c)
                || crate::mailto::is_invisible_format(c)
        })
    };
    let has_dot = |word: &str| word.contains(['.', '。', '．', '｡']);
    !shows_nothing(name)
        && name.match_indices(['@', '＠', '﹫']).all(|(start, sign)| {
            let (before, after) = (&name[..start], &name[start + sign.len()..]);
            before.is_empty()
                || after.is_empty()
                || (before.ends_with(' ')
                    && after.starts_with(' ')
                    && !after
                        .split(' ')
                        .find(|word| !shows_nothing(word))
                        .is_some_and(has_dot))
        })
}

/// `shown_email` for a line with little room, such as a menu's, which cuts a
/// text at its end. An address that takes more than `room` loses the end of
/// the part before the @ and then the start of its domain, so that the
/// registrable domain, which says where mail to it goes, always stays.
/// `room` counts as `letter_room` does.
pub fn shown_email_within(address: &str, room: usize) -> String {
    let shown = shown_email(address);
    let taken = |text: &str| text.chars().map(letter_room).sum::<usize>();
    if taken(&shown) <= room {
        return shown;
    }
    let Some((local, domain)) = shown.rsplit_once('@') else {
        return shown;
    };
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    let ascii = idna::domain_to_ascii(domain).unwrap_or_else(|_| domain.to_owned());
    let site = registrable(domain, &ascii);
    let cut = letter_room('…');
    let mut left = room.saturating_sub(cut + letter_room('@'));

    let mut domain = domain;
    let mut dots = "";
    if domain.len() > site.len() && taken(domain) > left {
        left = left.saturating_sub(cut);
        dots = "…";
        while domain.len() > site.len() && taken(domain) > left {
            domain = domain.split_once('.').map_or(site, |(_, rest)| rest);
        }
    }
    left = left.saturating_sub(taken(domain));
    let mut start = String::new();
    for letter in local.chars() {
        let Some(rest) = left.checked_sub(letter_room(letter)) else {
            break;
        };
        left = rest;
        start.push(letter);
    }
    if start.len() < local.len() {
        start.push('…');
    }
    format!("{start}@{dots}{domain}")
}

/// How much of a line a letter takes, at most: 3 for a common one, 2 for a
/// thin one, and 5 for a broad one and for any that isn't ASCII. One of them
/// is up to 0.22 of the text's size in the app's own font.
fn letter_room(letter: char) -> usize {
    match letter {
        'f' | 'i' | 'j' | 'l' | 'r' | 't' | '1' | '.' | '-' => 2,
        'm' | 'w' | '@' | 'A'..='Z' => 5,
        letter if letter.is_ascii() => 3,
        _ => 5,
    }
}

/// The longest site name shown whole, in characters. A longer one loses
/// its start, so that the end, which says whose site it is, stays in view
/// in a tooltip or a dialog, as the WHATWG URL Standard's rendering
/// section asks.
const LONGEST_SHOWN_SITE: usize = 64;

/// A web address's site: a name in the letters it was registered in, such
/// as bücher.de, unless its letters could pass for others, which show in
/// ASCII (xn--…), as browsers show them; or a numeric address.
fn site_name(url: &Url) -> String {
    let Some(Host::Domain(domain)) = url.host() else {
        return url.host_str().unwrap_or_default().to_owned();
    };
    let (name, _) = Uts46::new().to_user_interface(
        domain.as_bytes(),
        AsciiDenyList::URL,
        Hyphens::Allow,
        |label, tld, _| reads_as_itself(label, tld),
    );
    let length = name.chars().count();
    if length <= LONGEST_SHOWN_SITE {
        return name.into_owned();
    }
    // The registrable domain stays whole, however long.
    let site_length = registrable(&name, domain).chars().count();
    let kept = (LONGEST_SHOWN_SITE - 1).max(site_length);
    let tail = name.chars().skip(length.saturating_sub(kept));
    std::iter::once('…').chain(tail).collect()
}

/// The end of `name` that is its registrable domain. `domain` is the same
/// name in ASCII.
fn registrable<'a>(name: &'a str, domain: &str) -> &'a str {
    let site = psl::domain_str(domain).unwrap_or(domain);
    name.rmatch_indices('.')
        .nth(site.split('.').count() - 1)
        .map_or(name, |(dot, _)| &name[dot + 1..])
}

/// Whether a site's name has a label whose letters could pass for others,
/// which `site_name` shows in ASCII.
fn imitates(domain: &str) -> bool {
    let mut imitates = false;
    let _ = Uts46::new().to_user_interface(
        domain.as_bytes(),
        AsciiDenyList::URL,
        Hyphens::Allow,
        |label, tld, _| {
            let shows = reads_as_itself(label, tld);
            imitates |= !shows;
            shows
        },
    );
    imitates
}

/// Whether a label of a site's name, with letters other than ASCII ones,
/// can show in them. These are the checks of Unicode's security mechanisms
/// (UTS #39) that Firefox and Chrome make:
/// - its characters are ones identifiers may use, from one script, or
///   from the mixes of Latin with Chinese, Japanese or Korean scripts that
///   the standard calls highly restrictive;
/// - its digits are from one set;
/// - no mark repeats on a letter;
/// - it isn't all letters of another script that read as Latin ones, such
///   as Cyrillic "аррӏе", unless the top-level domain is in that script or
///   is a country's that writes in it.
fn reads_as_itself(label: &[char], tld: &[char]) -> bool {
    let label: String = label.iter().collect();
    let tld: String = tld.iter().collect();
    label
        .as_str()
        .check_restriction_level(RestrictionLevel::HighlyRestrictive)
        && !mixes_digits(&label)
        && !repeats_a_mark(&label)
        && !reads_as_latin(&label, &tld)
}

/// The zero of each set of decimal digits in Unicode 15.1, each set being
/// ten in a row. Sets added since are of scripts identifiers may not use.
const DIGIT_ZEROS: &[u32] = &[
    0x0030, 0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
    0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80,
    0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
    0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0,
    0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x11F50, 0x16A60,
    0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0, 0x1E4F0,
    0x1E950, 0x1FBF0,
];

/// The set a decimal digit is from, by its zero.
fn digit_set(c: char) -> Option<u32> {
    let code = u32::from(c);
    let after = DIGIT_ZEROS.partition_point(|&zero| zero <= code);
    let zero = DIGIT_ZEROS[after.checked_sub(1)?];
    (code - zero < 10).then_some(zero)
}

/// Whether digits of two sets mix, such as Arabic-Indic ١ and Extended
/// Arabic-Indic ۱, which look alike (UTS #39, 5.3).
fn mixes_digits(label: &str) -> bool {
    let mut sets = label.chars().filter_map(digit_set);
    sets.next()
        .is_some_and(|first| sets.any(|set| set != first))
}

/// Whether a mark follows itself, which shows as one (UTS #39, 5.4).
fn repeats_a_mark(label: &str) -> bool {
    let mut previous = None;
    label.chars().any(|c| {
        let repeats = previous == Some(c) && unicode_normalization::char::is_combining_mark(c);
        previous = Some(c);
        repeats
    })
}

/// Top-level domains of countries that write in Cyrillic, under which
/// Firefox shows Cyrillic names that read as Latin ones.
const CYRILLIC_COUNTRIES: &[&str] = &["bg", "by", "kz", "ru", "su", "ua", "uz"];

/// Whether a label is all letters of another script than Latin that read
/// as Latin ones, so that the whole name passes for an ASCII one, and the
/// top-level domain is neither in that script nor a country's that writes
/// in it.
fn reads_as_latin(label: &str, tld: &str) -> bool {
    if label.chars().any(|c| c.script() == Script::Latin)
        || !label.chars().all(ascii_lookalikes::reads_as_ascii)
    {
        return false;
    }
    let scripts = AugmentedScriptSet::for_str(label);
    let mut in_tld = AugmentedScriptSet::for_str(tld);
    in_tld.intersect_with(scripts);
    if !tld.is_ascii() && !in_tld.is_empty() {
        return false;
    }
    let tld = tld.to_ascii_lowercase();
    !(scripts.base.contains_script(Script::Cyrillic) && CYRILLIC_COUNTRIES.contains(&tld.as_str())
        || scripts.base.contains_script(Script::Thai) && tld == "th")
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host().is_some()
}

/// Top-level domains that are also common file extensions, such as .md
/// and .py, under which a link's text like "README.md" names a file and
/// not a site.
const FILE_EXTENSIONS: &[&str] = &[
    "ac", "ai", "am", "cc", "in", "md", "ml", "mov", "pl", "pm", "ps", "py", "rs", "sh", "so",
    "zip",
];

/// The web address a link's text shows, if it shows one. Like Thunderbird,
/// that's an http or https address, read without the spaces markup can put
/// between its parts and without the <> or "" around it that RFC 3986
/// (appendix C) suggests. Like FairEmail, it's also a site's name with no
/// scheme, such as www.example.com or example.com/account, on a known
/// public suffix that isn't also a file extension.
fn text_address(text: &str) -> Option<Url> {
    let text = text.trim();
    let text = text
        .strip_prefix('<')
        .and_then(|inner| inner.strip_suffix('>'))
        .or_else(|| {
            text.strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
        })
        .unwrap_or(text);
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }
    if let Ok(url) = Url::parse(&compact) {
        return (is_web(&url) && known_site(&url)).then_some(url);
    }
    if compact.len() != text.len() || compact.contains('@') {
        return None;
    }
    let url = Url::parse(&format!("https://{compact}")).ok()?;
    let Some(Host::Domain(domain)) = url.host() else {
        return None;
    };
    let suffix = psl::suffix_str(domain.trim_end_matches('.'))?;
    (url.username().is_empty()
        && url.password().is_none()
        && known_site(&url)
        && (domain.starts_with("www.") || url.path() != "/" || !FILE_EXTENSIONS.contains(&suffix)))
    .then_some(url)
}

/// Whether an address's site is a name on a known public suffix, with a
/// registrable domain under it, or a numeric address.
fn known_site(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.');
            psl::suffix(domain.as_bytes()).is_some_and(|suffix| suffix.is_known())
                && psl::domain(domain.as_bytes()).is_some()
        }
        Some(_) => true,
        None => false,
    }
}

/// Whether two addresses are on one site: the same host, or the same
/// registrable domain, such as www.example.com and mail.example.com, as
/// Thunderbird compares them. A host without one, such as localhost or a
/// numeric address, matches only itself.
pub(crate) fn same_site(a: &Host<&str>, b: &Host<&str>) -> bool {
    match (a, b) {
        (Host::Domain(a), Host::Domain(b)) => {
            let (a, b) = (a.trim_end_matches('.'), b.trim_end_matches('.'));
            a.eq_ignore_ascii_case(b)
                || psl::domain_str(a)
                    .zip(psl::domain_str(b))
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        }
        (a, b) => a == b,
    }
}

/// Whether a host is a numeric address on the internet, rather than one on
/// the user's own network.
fn on_the_internet(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(_) => false,
        Host::Ipv4(ip) => {
            !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified())
        }
        Host::Ipv6(ip) => {
            !(ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified())
        }
    }
}

/// Where a link goes, past the link checkers that a reader's own mail
/// service puts links through, which the sender didn't choose: Microsoft's
/// Safe Links, Proofpoint's URL Defense, Trend Micro's and Google's. Their
/// links all point at the checker, so comparing those with the text would
/// warn about every link. Anything else comes back as it is.
pub fn unwrapped(link: &Url) -> Cow<'_, Url> {
    let mut url = Cow::Borrowed(link);
    // A checker can wrap another's link, so look a few levels in.
    for _ in 0..3 {
        match checked_target(&url) {
            Some(target) => url = Cow::Owned(target),
            None => break,
        }
    }
    url
}

fn checked_target(url: &Url) -> Option<Url> {
    let Some(Host::Domain(host)) = url.host() else {
        return None;
    };
    let host = host.to_ascii_lowercase();
    let parameter = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let target = if host == "safelinks.protection.outlook.com"
        || host.ends_with(".safelinks.protection.outlook.com")
    {
        parameter("url")
    } else if host == "urldefense.com" {
        // https://urldefense.com/v3/__https://example.com/__;!!…
        let whole = url.as_str();
        let start = whole.find("/v3/__")? + "/v3/__".len();
        let end = start + whole[start..].find("__;")?;
        percent_encoding::percent_decode_str(&whole[start..end])
            .decode_utf8()
            .ok()
            .map(Cow::into_owned)
    } else if host == "urldefense.proofpoint.com" && url.path() == "/v2/url" {
        // u=https-3A__example.com_path: "_" for "/" and "-" for "%".
        parameter("u").and_then(|u| {
            let encoded = u.replace('_', "/").replace('-', "%");
            percent_encoding::percent_decode_str(&encoded)
                .decode_utf8()
                .ok()
                .map(Cow::into_owned)
        })
    } else if host == "smex-ctp.trendmicro.com" && url.path() == "/wis/clicktime/v1/query" {
        parameter("url")
    } else if google_search(&host) && url.path() == "/url" {
        parameter("q").or_else(|| parameter("url"))
    } else {
        None
    };
    Url::parse(&target?).ok().filter(is_web)
}

/// Whether a host is Google's search, such as www.google.com or
/// google.co.uk, whose /url page sends a link on.
fn google_search(host: &str) -> bool {
    let site = host.strip_prefix("www.").unwrap_or(host);
    psl::domain_str(site).is_some_and(|domain| domain == site)
        && site.split('.').next() == Some("google")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mismatch(text_site: &str, text_url: &str, link_site: &str) -> Option<LinkWarning> {
        Some(LinkWarning::Mismatch {
            text_site: text_site.into(),
            text_url: text_url.into(),
            link_site: link_site.into(),
            numeric: false,
        })
    }

    #[test]
    fn text_naming_another_site_warns_as_thunderbird_does() {
        assert_eq!(
            warning("https://evil.example/login", "https://www.paypal.com/"),
            mismatch("www.paypal.com", "https://www.paypal.com/", "evil.example")
        );
        // The same site, or another host of it, is fine.
        assert_eq!(
            warning(
                "https://www.paypal.com/signin?x=1",
                "https://www.paypal.com"
            ),
            None
        );
        assert_eq!(
            warning("https://mail.example.co.uk/a", "http://www.example.co.uk"),
            None
        );
        assert_eq!(
            warning("https://news.example.com/", "<https://example.com>"),
            None
        );
        // Text that isn't an address, or an address of another kind.
        assert_eq!(warning("https://evil.example/", "Sign in"), None);
        assert_eq!(warning("https://evil.example/", ""), None);
        assert_eq!(warning("https://evil.example/", "support@paypal.com"), None);
        assert_eq!(warning("https://evil.example/", "ftp://paypal.com/"), None);
        assert_eq!(warning("mailto:a@evil.example", "https://paypal.com"), None);
        // Text that only starts with an address reads as a longer one, on
        // no known suffix.
        assert_eq!(
            warning("https://evil.example/", "https://paypal.com is ours"),
            None
        );
    }

    #[test]
    fn markup_spaces_and_quotes_in_the_text_go_as_thunderbird_reads_it() {
        assert_eq!(
            warning("https://evil.example/", " \"https:// paypal.com\"\n"),
            mismatch("paypal.com", "https://paypal.com/", "evil.example")
        );
        // Words around an address make it no address.
        assert_eq!(
            warning("https://evil.example/", "Go to https://paypal.com"),
            None
        );
        assert_eq!(
            warning("https://evil.example/", "Go to www.paypal.com"),
            None
        );
    }

    #[test]
    fn a_site_name_without_a_scheme_counts_unless_it_names_a_file() {
        assert_eq!(
            warning("https://evil.example/", "www.paypal.com"),
            mismatch("www.paypal.com", "https://www.paypal.com/", "evil.example")
        );
        assert_eq!(
            warning("https://evil.example/", "PayPal.com/account"),
            mismatch("paypal.com", "https://paypal.com/account", "evil.example")
        );
        assert!(warning("https://evil.example/", "sparkasse.de").is_some());
        // GitHub lists a pull request's files as links like these.
        assert_eq!(
            warning("https://github.com/o/r/pull/1/files", "README.md"),
            None
        );
        assert_eq!(
            warning("https://github.com/o/r/pull/1/files", "setup.py"),
            None
        );
        assert_eq!(
            warning("https://github.com/o/r/pull/1/files", "src/main.rs"),
            None
        );
        // A file's name on no known suffix, or a version number. Some that
        // look like files are sites, as .final is a top-level domain.
        assert_eq!(warning("https://evil.example/", "report.pdf"), None);
        assert_eq!(warning("https://evil.example/", "3.5"), None);
        assert!(warning("https://evil.example/", "report.final").is_some());
        // But www. or a path makes it a site.
        assert!(warning("https://evil.example/", "www.allegro.pl").is_some());
        assert!(warning("https://evil.example/", "allegro.pl/konto").is_some());
    }

    #[test]
    fn a_numeric_address_on_the_internet_warns_more_strongly() {
        assert_eq!(
            warning("http://203.0.113.7/login", "https://www.paypal.com"),
            Some(LinkWarning::Mismatch {
                text_site: "www.paypal.com".into(),
                text_url: "https://www.paypal.com/".into(),
                link_site: "203.0.113.7".into(),
                numeric: true,
            })
        );
        // One on the user's own network is a plain mismatch.
        assert_eq!(
            warning("http://192.168.1.1/", "https://router.example.com"),
            mismatch(
                "router.example.com",
                "https://router.example.com/",
                "192.168.1.1"
            )
        );
        // Written in hex, it's still the same address.
        assert!(matches!(
            warning("http://0xCB.0.113.7/", "https://www.paypal.com"),
            Some(LinkWarning::Mismatch { numeric: true, .. })
        ));
        // Text and link at the same numeric address are fine.
        assert_eq!(warning("http://203.0.113.7/a", "http://203.0.113.7"), None);
        assert_eq!(warning("http://localhost:8080/", "http://localhost/"), None);
    }

    #[test]
    fn links_the_readers_mail_service_checks_compare_where_they_lead() {
        let safe = "https://nam12.safelinks.protection.outlook.com/?url=https%3A%2F%2Fwww.paypal.com%2Fsignin&data=05%7C02&reserved=0";
        assert_eq!(warning(safe, "https://www.paypal.com/signin"), None);
        let elsewhere = "https://eur01.safelinks.protection.outlook.com/?url=https%3A%2F%2Fevil.example%2F&data=1";
        assert_eq!(
            warning(elsewhere, "https://www.paypal.com"),
            mismatch("www.paypal.com", "https://www.paypal.com/", "evil.example")
        );
        let v3 = "https://urldefense.com/v3/__https://www.example.com/a__;!!ABC!def$";
        assert_eq!(warning(v3, "www.example.com"), None);
        let v2 = "https://urldefense.proofpoint.com/v2/url?u=https-3A__www.example.com_a&d=DwMF";
        assert_eq!(warning(v2, "https://www.example.com"), None);
        let google = "https://www.google.com/url?q=https://www.example.com/&sa=D";
        assert_eq!(warning(google, "https://example.com"), None);
        let trend = "https://smex-ctp.trendmicro.com/wis/clicktime/v1/query?url=https%3a%2f%2fwww.example.com&umid=1";
        assert_eq!(warning(trend, "www.example.com"), None);
        // Senders' own click counters are what Thunderbird's warning names.
        assert!(
            warning(
                "https://click.example-mail.com/r/abc",
                "https://www.example.com"
            )
            .is_some()
        );
        // Only the real checkers' hosts.
        assert!(
            warning(
                "https://safelinks.evil.example/?url=https://www.paypal.com",
                "https://www.paypal.com"
            )
            .is_some()
        );
    }

    #[test]
    fn site_names_that_pass_for_others_show_in_ascii_and_warn() {
        // Cyrillic letters that read as Latin, all of them.
        let apple = "https://xn--80ak6aa92e.com/";
        assert_eq!(shown_address(apple), apple);
        assert_eq!(
            warning(apple, ""),
            Some(LinkWarning::Lookalike {
                site: "xn--80ak6aa92e.com".into()
            })
        );
        // Under a Cyrillic country's domain they read as themselves.
        assert_eq!(
            shown_address("https://xn--80ak6aa92e.ru/"),
            "https://аррӏе.ru/"
        );
        assert_eq!(warning("https://xn--80ak6aa92e.ru/", ""), None);
        // Latin with one Cyrillic letter.
        let paypal = "https://xn--pypal-4ve.com/";
        assert_eq!(shown_address(paypal), paypal);
        assert!(matches!(
            warning(paypal, "Pay now"),
            Some(LinkWarning::Lookalike { .. })
        ));
        // Names in one script, or the mixes Japanese writes, show as themselves.
        assert_eq!(
            shown_address("https://xn--bcher-kva.de/x?y=1"),
            "https://bücher.de/x?y=1"
        );
        assert_eq!(
            warning("https://xn--bcher-kva.de/", "https://bücher.de"),
            None
        );
        assert_eq!(shown_address("https://xn--r8jz45g.jp/"), "https://例え.jp/");
        assert_eq!(shown_address("https://пример.рф/"), "https://пример.рф/");
        assert_eq!(warning("https://пример.рф/", ""), None);
        // A checked link to such a site warns too.
        let wrapped = "https://www.google.com/url?q=https://xn--80ak6aa92e.com/";
        assert!(matches!(
            warning(wrapped, ""),
            Some(LinkWarning::Lookalike { .. })
        ));
        // A long name keeps its end in view, as the address does.
        let long = format!("https://{}xn--80ak6aa92e.com/", "login.".repeat(12));
        let Some(LinkWarning::Lookalike { site }) = warning(&long, "") else {
            panic!("{long} should warn");
        };
        assert!(site.starts_with('…'), "{site}");
        assert!(site.ends_with(".login.xn--80ak6aa92e.com"), "{site}");
        assert_eq!(site.chars().count(), LONGEST_SHOWN_SITE);
    }

    #[test]
    fn digits_of_two_sets_and_repeated_marks_show_in_ascii() {
        assert!(mixes_digits("a\u{661}\u{6F1}"));
        assert!(!mixes_digits("\u{661}\u{662}"));
        assert!(!mixes_digits("abc123"));
        assert!(repeats_a_mark("e\u{301}\u{301}"));
        assert!(!repeats_a_mark("e\u{301}"));
        assert_eq!(digit_set('7'), Some(0x30));
        assert_eq!(digit_set('a'), None);
        assert_eq!(digit_set('\u{6F9}'), Some(0x6F0));
        assert_eq!(digit_set('\u{6FA}'), None);
    }

    #[test]
    fn rtl_sites_are_formatted_only_after_the_warning_compares_destinations() {
        let url = "https://مثال.مصر/a?b=1#c";
        assert_eq!(
            warning(url, "https://team.example.org/a?b=1"),
            mismatch(
                "team.example.org",
                "https://team.example.org/a?b=1",
                "مثال.مصر"
            )
        );
        let punycode = Url::parse(url).unwrap();
        assert_eq!(warning(punycode.as_str(), url), None);
        let shown = shown_address(punycode.as_str());
        assert!(shown.contains('\u{2066}'));
        assert_eq!(crate::mime::without_bidi_controls(&shown), url);
        assert_eq!(
            shown_address("mailto:ada\u{202e}@example.com"),
            "mailto:ada%E2%80%AE@example.com"
        );
    }

    #[test]
    fn shown_addresses_leave_out_credentials_and_keep_the_site_in_view() {
        assert_eq!(
            shown_address("https://www.paypal.com:secure@evil.example/x"),
            "https://evil.example/x"
        );
        assert_eq!(
            shown_address("http://203.0.113.7:8080/a"),
            "http://203.0.113.7:8080/a"
        );
        assert_eq!(
            shown_address("http://[2001:db8::1]/a"),
            "http://[2001:db8::1]/a"
        );
        assert_eq!(
            shown_address("mailto:a@example.com"),
            "mailto:a@example.com"
        );
        let long = format!(
            "https://accounts.paypal.com.{}.evil.example/a",
            "x".repeat(80)
        );
        let shown = shown_address(&long);
        assert!(shown.starts_with("https://…"), "{shown}");
        assert!(shown.ends_with("xxx.evil.example/a"), "{shown}");
        assert_eq!(
            shown
                .trim_start_matches("https://")
                .trim_end_matches("/a")
                .chars()
                .count(),
            LONGEST_SHOWN_SITE
        );
        // A registrable domain longer than that stays whole.
        let site = format!("{}.com", "y".repeat(63));
        assert_eq!(
            shown_address(&format!("https://www.{site}/")),
            format!("https://…{site}/")
        );
    }

    #[test]
    fn a_name_stands_for_a_person_unless_it_reads_as_an_address() {
        for (name, what) in [
            ("ada@example.com", "an address"),
            ("Support <ada＠example.com>", "a wide at sign"),
            ("ada﹫example", "a small at sign"),
            (
                "ada\u{200a}@\u{200a}example",
                "an at sign between other spaces",
            ),
            ("ada\u{a0}@\u{a0}example", "between no-break spaces"),
            ("Ada @Berlin", "a space before it only"),
            ("Ada@ Berlin", "a space after it only"),
            ("ada \u{200e}@ example", "a direction mark beside it"),
            ("ada @ example.com", "a dot in the word after it"),
            ("ada @  example.com", "two spaces before that word"),
            (
                "ada @ \u{200a}example.com",
                "another space before that word",
            ),
            (
                "ada @ \u{200b} example.com",
                "nothing to see before that word",
            ),
            ("ada @ example。com", "a wide dot in the word after it"),
            ("Ada @ Berlin ada@example.com", "a second at sign"),
            (
                "דנה dana@example.com",
                "a right-to-left name with an address",
            ),
            ("", "no name"),
            ("\u{200b} \u{2060}", "nothing to see"),
            ("\n\t\u{1b}", "controls alone"),
            ("\u{3164}\u{fe0f}", "blank letters"),
        ] {
            assert!(!names_a_person(name), "{what}: {name:?}");
        }
        for name in [
            "Ada",
            "@",
            "@ada",
            "Ada@",
            "Doe, Jane @ Berlin",
            "Jane @ Acme GmbH",
            "Dr. Jane @ Acme Inc.",
            "דנה @ חיפה",
        ] {
            assert!(names_a_person(name), "{name:?}");
        }
    }

    #[test]
    fn shown_emails_use_ascii_for_lookalike_domains() {
        // Cyrillic letters that read as Latin show in ASCII (xn--...).
        assert_eq!(
            shown_email("security@аррӏе.com"),
            "security@xn--80ak6aa92e.com"
        );
        assert_eq!(
            shown_email("security@xn--80ak6aa92e.com"),
            "security@xn--80ak6aa92e.com"
        );
        // Mixed Latin and Cyrillic label.
        assert_eq!(
            shown_email("billing@xn--pypal-4ve.com"),
            "billing@xn--pypal-4ve.com"
        );
        // Under a Cyrillic country's domain, or in one script, it stays readable.
        assert_eq!(shown_email("hi@xn--80ak6aa92e.ru"), "hi@аррӏе.ru");
        assert_eq!(shown_email("info@xn--bcher-kva.de"), "info@bücher.de");
        assert_eq!(shown_email("info@xn--r8jz45g.jp"), "info@例え.jp");
        assert_eq!(shown_email("info@пример.рф"), "info@пример.рф");
        // Trailing dot and surrounding whitespace are kept/trimmed properly.
        assert_eq!(
            shown_email("  help@аррӏе.com. "),
            "help@xn--80ak6aa92e.com."
        );
        // Local part casing is preserved; ASCII domains pass through.
        assert_eq!(shown_email("Alice@Example.com"), "Alice@example.com");
        // Non-domain forms stay as trimmed.
        assert_eq!(shown_email("not-an-email"), "not-an-email");
        assert_eq!(shown_email("alice@[203.0.113.7]"), "alice@[203.0.113.7]");
        assert_eq!(shown_email("alice@"), "alice@");
        assert_eq!(shown_email("@аррӏе.com"), "@аррӏе.com");
        // IDNA-invalid domains fall back without losing the address.
        assert_eq!(
            shown_email("alice@bad host.example"),
            "alice@bad host.example"
        );
        // Empty labels still keep lookalike labels in ASCII.
        let got = shown_email("help@аррӏе..com");
        assert_eq!(got, "help@xn--80ak6aa92e..com");
    }

    #[test]
    fn a_shortened_email_keeps_its_registrable_domain() {
        let long = "discussion-and-announcements";
        let cases: [(&str, usize, &str); 11] = [
            ("users@lists.example", 55, "users@lists.example"),
            ("users@lists.example", 54, "us…@lists.example"),
            ("help@аррӏе.com", 75, "help@xn--80ak6aa92e.com"),
            (&format!("{long}@аррӏе.com"), 75, "disc…@xn--80ak6aa92e.com"),
            (
                &format!("{long}@lists.example.co.uk"),
                75,
                "disc…@lists.example.co.uk",
            ),
            (
                "users@bank.example.com.login.community.lists.example.co.uk",
                75,
                "us…@…lists.example.co.uk",
            ),
            (
                &format!("{long}@www.{}.com", "y".repeat(40)),
                61,
                &format!("…@…{}.com", "y".repeat(40)),
            ),
            (&format!("{long}@example.com."), 61, "discu…@example.com"),
            (
                &format!("{long}@قائمة.مثال.إختبار"),
                80,
                "disc…@…مثال.إختبار",
            ),
            ("قائمة@example.com", 52, "ق…@example.com"),
            ("not-an-email", 3, "not-an-email"),
        ];
        for (address, room, shown) in cases {
            assert_eq!(shown_email_within(address, room), shown, "{address}");
        }
    }
}
