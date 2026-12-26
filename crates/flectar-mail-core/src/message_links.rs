//! Links in received mail (#257): the query parameters that marketing and
//! analytics tools add to a link to track its clicks, which links open and
//! copy without.

use std::borrow::Cow;

/// Query parameters that only track a click: click identifiers, campaign
/// labels and the recipient ids mailing tools add. Each is on the lists of
/// at least two of the browsers and privacy tools that remove them by
/// default, and none is one those tools found sites to need.
const TRACKING_PARAMETERS: &[&str] = &[
    // Ad clicks: Google, Meta, Microsoft, X, TikTok, Yandex, Adobe and
    // others.
    "dclid",
    "ef_id",
    "fbclid",
    "gad_campaignid",
    "gad_source",
    "gbraid",
    "gclid",
    "gclsrc",
    "msclkid",
    "rb_clickid",
    "s_cid",
    "srsltid",
    "ttclid",
    "twclid",
    "wbraid",
    "wickedid",
    "yclid",
    "ysclid",
    "_openstat",
    // Analytics: Google, Matomo, AT Internet, Webtrends, Branch and others.
    "_branch_match_id",
    "_ga",
    "_gl",
    "at_campaign",
    "at_campaign_type",
    "at_creation",
    "at_emailtype",
    "at_link",
    "at_link_id",
    "at_link_origin",
    "at_link_type",
    "at_medium",
    "at_ptr_name",
    "at_recipient_id",
    "at_recipient_list",
    "at_send_date",
    "cmpid",
    "ga_campaign",
    "ga_content",
    "ga_medium",
    "ga_place",
    "ga_source",
    "ga_term",
    "gs_l",
    "guccounter",
    "guce_referrer",
    "guce_referrer_sig",
    "hmb_campaign",
    "hmb_medium",
    "hmb_source",
    "itm_campaign",
    "itm_medium",
    "itm_source",
    "mtm_campaign",
    "mtm_cid",
    "mtm_content",
    "mtm_group",
    "mtm_keyword",
    "mtm_kwd",
    "mtm_medium",
    "mtm_placement",
    "mtm_source",
    "piwik_campaign",
    "piwik_keyword",
    "piwik_kwd",
    "pk_campaign",
    "pk_cid",
    "pk_content",
    "pk_cpn",
    "pk_keyword",
    "pk_kwd",
    "pk_medium",
    "pk_source",
    "tw_adid",
    "tw_campaign",
    "tw_content",
    "tw_kwdid",
    "tw_source",
    "tw_term",
    "wt_mc",
    // Facebook sharing.
    "action_object_map",
    "action_ref_map",
    "action_type_map",
    "fb_action_ids",
    "fb_action_types",
    "fb_ref",
    "fb_source",
    // Who clicked, as mailing and marketing tools add it: HubSpot,
    // Mailchimp, Marketo, Olytics, Drip, Vero and MailerLite.
    "__hsfp",
    "__hssc",
    "__hstc",
    "__s",
    "_hsenc",
    "_hsmi",
    "hsa_acc",
    "hsa_ad",
    "hsa_cam",
    "hsa_grp",
    "hsa_kw",
    "hsa_la",
    "hsa_mt",
    "hsa_net",
    "hsa_ol",
    "hsa_src",
    "hsa_tgt",
    "hsa_ver",
    "hsctatracking",
    "mc_cid",
    "mc_eid",
    "mkt_tok",
    "ml_subscriber",
    "ml_subscriber_hash",
    "oly_anon_id",
    "oly_enc_id",
    "vero_conv",
    "vero_id",
];

/// Name prefixes of campaign labels: Google Analytics' utm_source,
/// utm_medium and the rest.
const TRACKING_PREFIXES: &[&str] = &["utm_"];

/// Sites whose links are left as they are, with the sites under them:
/// - security services that wrap a link and sign it, which a change would
///   break: Proofpoint's URL Defense and Microsoft's Safe Links;
/// - sites that need a parameter on the lists: Google's ad redirects, which
///   pass the click on, and sites browsers found broken without theirs.
const UNTOUCHED_HOSTS: &[&str] = &[
    "urldefense.com",
    "urldefense.proofpoint.com",
    "safelinks.protection.outlook.com",
    "googleadservices.com",
    "axs.com",
    "humana.com",
    "centerwellpharmacy.com",
    "go365.com",
    "firebaseappdistribution.googleapis.com",
    "sendgb.com",
    "onet.pl",
];

/// Words in a link to a page that needs its recipient ids: unsubscribing,
/// or the message in a browser. Marketo's `mkt_tok` names who to take off
/// the list there, and HubSpot's `_hsenc` whose preferences to show.
const UNTOUCHED_PAGES: &[&str] = &["unsubscribe", "emailwebview", "optout", "opt-out"];

/// `url` without its tracking parameters. Only a web link's query changes:
/// what it keeps stays as it was, in order and byte for byte, and its path,
/// its fragment and any link inside it are left alone, as are links to
/// unsubscribe and links a security service wraps. A link with nothing to
/// take out comes back as it is.
pub fn without_tracking(url: &str) -> Cow<'_, str> {
    let (address, fragment) = url.split_at(url.find('#').unwrap_or(url.len()));
    let Some((before, query)) = address.split_once('?') else {
        return Cow::Borrowed(url);
    };
    if !is_web_link(before) || !query.split('&').any(is_tracking) || leave_alone(url) {
        return Cow::Borrowed(url);
    }
    let kept = query
        .split('&')
        .filter(|parameter| !is_tracking(parameter))
        .collect::<Vec<_>>()
        .join("&");
    let mut clean = String::with_capacity(url.len());
    clean.push_str(before);
    if !kept.is_empty() {
        clean.push('?');
        clean.push_str(&kept);
    }
    clean.push_str(fragment);
    Cow::Owned(clean)
}

/// Whether the part of a link before its query is a web address with a
/// host: http or https.
fn is_web_link(before_query: &str) -> bool {
    let Some((scheme, rest)) = before_query.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !rest.is_empty()
}

fn leave_alone(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if UNTOUCHED_PAGES.iter().any(|word| lower.contains(word)) {
        return true;
    }
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_none_or(|host| {
            UNTOUCHED_HOSTS
                .iter()
                .any(|untouched| on_site(&host, untouched))
        })
}

/// Whether `host` is `site` or a host under it.
fn on_site(host: &str, site: &str) -> bool {
    host.strip_suffix(site)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Whether one `name=value` piece of a query is a tracking parameter. Names
/// match as they read, percent-encoded or not, without regard to case.
fn is_tracking(parameter: &str) -> bool {
    let name = parameter
        .split_once('=')
        .map_or(parameter, |(name, _)| name);
    let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
    TRACKING_PARAMETERS
        .iter()
        .any(|tracking| name.eq_ignore_ascii_case(tracking))
        || TRACKING_PREFIXES.iter().any(|prefix| {
            name.len() > prefix.len()
                && name
                    .get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracking_parameters_go_and_the_rest_stays_as_it_was() {
        assert_eq!(
            without_tracking(
                "https://shop.example/item?id=42&utm_source=news&utm_medium=email&color=dark%20blue"
            ),
            "https://shop.example/item?id=42&color=dark%20blue"
        );
        assert_eq!(
            without_tracking("https://example.com/?fbclid=abc&gclid=def"),
            "https://example.com/"
        );
        // Names match without regard to case, values keep theirs.
        assert_eq!(
            without_tracking("https://example.com/a?UTM_Source=x&Ref=Mail&MC_EID=1"),
            "https://example.com/a?Ref=Mail"
        );
        // An encoded name is the same name.
        assert_eq!(
            without_tracking("https://example.com/?%75tm_source=x&%66bclid=y&q=%41"),
            "https://example.com/?q=%41"
        );
        // Only the query changes, never the fragment or a link inside a
        // value.
        assert_eq!(
            without_tracking("https://example.com/p?utm_campaign=x&page=2#utm_source=y"),
            "https://example.com/p?page=2#utm_source=y"
        );
        assert_eq!(
            without_tracking(
                "https://example.com/go?to=https%3A%2F%2Fshop.example%2F%3Futm_source%3Dx&gclid=1"
            ),
            "https://example.com/go?to=https%3A%2F%2Fshop.example%2F%3Futm_source%3Dx"
        );
        // A parameter without a value goes too, and the rest of the query
        // keeps its order, repeats and empty pieces.
        assert_eq!(
            without_tracking("https://example.com/?fbclid&q=1&&q=2&_hsenc=a&q=1"),
            "https://example.com/?q=1&&q=2&q=1"
        );
        assert_eq!(
            without_tracking("http://Example.COM:8080/a/b?gad_source=1#top"),
            "http://Example.COM:8080/a/b#top"
        );
    }

    #[test]
    fn links_without_tracking_are_returned_as_they_are() {
        for url in [
            "https://example.com/",
            "https://example.com/?q=rust&&page=2",
            "https://example.com/search?utm=1&utm_=2&my_utm_source=3&ref=mail&lid=4",
            "https://example.com/?elqTrackId=1&_kx=2",
            "https://example.com/#utm_source=fragment",
            "https://example.com/#top?utm_source=fragment",
            "https://example.com/utm_source=path/?q=1",
            "mailto:someone@example.com?subject=utm_source",
            "tel:+15551234567",
            "ftp://example.com/?utm_source=x",
            "https:///?utm_source=x",
            "not a link?utm_source=x",
        ] {
            assert!(
                matches!(without_tracking(url), Cow::Borrowed(same) if same == url),
                "{url}"
            );
        }
    }

    #[test]
    fn unsubscribe_pages_and_wrapped_links_are_left_alone() {
        for url in [
            "https://example.com/UnsubscribePage.html?mkt_unsubscribe=1&mkt_tok=abc",
            "https://example.com/email/emailWebview?mkt_tok=abc",
            "https://hs.example/hs/manage-preferences/unsubscribe?_hsenc=x&utm_source=y",
            "https://list.example/opt-out?utm_source=x&id=1",
            "https://urldefense.com/v3/__https://example.com/?utm_source=x__;!!abc$",
            "https://urldefense.proofpoint.com/v2/url?u=https-3A__example.com&utm_source=x",
            "https://eur01.safelinks.protection.outlook.com/?url=https%3A%2F%2Fexample.com&utm_source=x",
            "https://www.googleadservices.com/pagead/aclk?gclid=x&adurl=https://example.com",
            "https://wiadomosci.onet.pl/kraj?utm_campaign=x",
        ] {
            assert_eq!(without_tracking(url), url);
        }
        // Elsewhere Marketo's token is a recipient id like the others, and a
        // site's name only counts as a whole label.
        assert_eq!(
            without_tracking("https://example.com/offer?mkt_tok=abc&x=1"),
            "https://example.com/offer?x=1"
        );
        assert_eq!(
            without_tracking("https://notonet.pl/?utm_source=x"),
            "https://notonet.pl/"
        );
    }
}
