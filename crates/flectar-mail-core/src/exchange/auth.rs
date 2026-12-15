//! How an Exchange server asks a client to sign in: the challenges of its
//! WWW-Authenticate headers (RFC 9110 11.6.1), and the way of signing in
//! this client picks from them.

use hyper::HeaderMap;
use hyper::header::WWW_AUTHENTICATE;

/// A way of signing in that the server offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scheme {
    /// NTLM, signing in each connection once.
    Ntlm,
    /// NTLM's messages under the Negotiate scheme, for servers that offer
    /// only Negotiate. Windows clients send NTLM's messages bare there too
    /// when NTLM is the one they prefer (MS-SPNG 3.1.5.1, note 8).
    Negotiate,
    /// The user name and password in every request, which HTTPS protects.
    Basic,
}

impl Scheme {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Ntlm => "NTLM",
            Self::Negotiate => "Negotiate",
            Self::Basic => "Basic",
        }
    }
}

/// One challenge of a WWW-Authenticate header: its scheme, and the token
/// that follows, as an NTLM challenge has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Challenge {
    pub(super) scheme: String,
    pub(super) token: Option<String>,
}

/// The challenges of every WWW-Authenticate header of a response. Servers
/// send each scheme in a header of its own, or several in one header, and
/// both happen.
pub(super) fn challenges(headers: &HeaderMap) -> Vec<Challenge> {
    headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(parse)
        .collect()
}

/// The way of signing in to use from what the server offers: NTLM first,
/// under its own name or Negotiate's, and Basic only when the server offers
/// neither.
pub(super) fn choose(offered: &[Challenge]) -> Option<Scheme> {
    let offers = |name: &str| {
        offered
            .iter()
            .any(|challenge| challenge.scheme.eq_ignore_ascii_case(name))
    };
    [Scheme::Ntlm, Scheme::Negotiate, Scheme::Basic]
        .into_iter()
        .find(|scheme| offers(scheme.name()))
}

/// The names of the schemes offered, for a message.
pub(super) fn names(offered: &[Challenge]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for challenge in offered {
        if !names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&challenge.scheme))
        {
            names.push(&challenge.scheme);
        }
    }
    names.join(", ")
}

/// The token of the challenge for `scheme`, as in `NTLM TlRMTVNT...`.
pub(super) fn token(offered: &[Challenge], scheme: Scheme) -> Option<&str> {
    offered
        .iter()
        .filter(|challenge| challenge.scheme.eq_ignore_ascii_case(scheme.name()))
        .find_map(|challenge| challenge.token.as_deref())
}

/// The challenges of one header value. A challenge is a scheme followed by
/// a token68 or by auth-params, and the commas between challenges also
/// separate auth-params, so an element that is an auth-param belongs to the
/// challenge before it.
fn parse(value: &str) -> Vec<Challenge> {
    let mut challenges = Vec::new();
    for element in split_outside_quotes(value) {
        let element = element.trim_matches([' ', '\t']);
        if element.is_empty() || is_auth_param(element) {
            continue;
        }
        let (scheme, rest) = element
            .split_once([' ', '\t'])
            .map_or((element, ""), |(scheme, rest)| {
                (scheme, rest.trim_matches([' ', '\t']))
            });
        if !is_token(scheme) {
            continue;
        }
        let token = is_token68(rest).then(|| rest.to_owned());
        challenges.push(Challenge {
            scheme: scheme.to_owned(),
            token,
        });
    }
    challenges
}

/// The parts of `value` between commas outside quoted strings.
fn split_outside_quotes(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (at, character) in value.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&value[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

/// Whether `text` is `name=value`, with the value a token or a quoted
/// string. A token68 ending in `=` padding isn't one.
fn is_auth_param(text: &str) -> bool {
    let Some((name, value)) = text.split_once('=') else {
        return false;
    };
    let value = value.trim_start_matches([' ', '\t']);
    is_token(name.trim_end_matches([' ', '\t']))
        && (is_token(value) || (value.len() >= 2 && value.starts_with('"') && value.ends_with('"')))
}

/// An RFC 9110 token.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// An RFC 9110 token68, such as base64 with its padding.
fn is_token68(text: &str) -> bool {
    let body = text.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge(scheme: &str, token: Option<&str>) -> Challenge {
        Challenge {
            scheme: scheme.into(),
            token: token.map(Into::into),
        }
    }

    #[test]
    fn reads_challenges_from_separate_and_shared_headers() {
        let mut headers = HeaderMap::new();
        for value in [
            "Negotiate",
            "NTLM",
            r#"Basic realm="mail.example.com, \"main\" site", charset="UTF-8""#,
        ] {
            headers.append(WWW_AUTHENTICATE, value.parse().unwrap());
        }
        let expected = vec![
            challenge("Negotiate", None),
            challenge("NTLM", None),
            challenge("Basic", None),
        ];
        assert_eq!(challenges(&headers), expected);

        let mut shared = HeaderMap::new();
        shared.insert(
            WWW_AUTHENTICATE,
            r#"Negotiate, NTLM,Basic realm="mail.example.com, \"main\" site", charset=UTF-8"#
                .parse()
                .unwrap(),
        );
        assert_eq!(challenges(&shared), expected);

        // The example of RFC 9110 11.6.1.
        assert_eq!(
            parse(
                r#"Basic realm="simple", Newauth realm="apps", type=1, title="Login to \"apps\"""#
            ),
            [challenge("Basic", None), challenge("Newauth", None)]
        );
    }

    #[test]
    fn keeps_tokens_with_their_padding() {
        assert_eq!(
            parse("NTLM TlRMTVNTUAACAAAADAAMADgAAAA1gpni=="),
            [challenge(
                "NTLM",
                Some("TlRMTVNTUAACAAAADAAMADgAAAA1gpni==")
            )]
        );
        assert_eq!(
            parse("Negotiate oYG3MIG0oAMKAQGh=, Basic realm=x"),
            [
                challenge("Negotiate", Some("oYG3MIG0oAMKAQGh=")),
                challenge("Basic", None),
            ]
        );
        // An auth-param is no token.
        assert_eq!(parse("Bearer realm=x"), [challenge("Bearer", None)]);
        assert_eq!(parse("Bearer realm = \"x\""), [challenge("Bearer", None)]);
    }

    #[test]
    fn picks_ntlm_over_negotiate_and_basic_only_alone() {
        let offer = |names: &[&str]| -> Vec<Challenge> {
            names.iter().map(|name| challenge(name, None)).collect()
        };
        assert_eq!(
            choose(&offer(&["Negotiate", "NTLM", "Basic"])),
            Some(Scheme::Ntlm)
        );
        assert_eq!(
            choose(&offer(&["basic", "negotiate"])),
            Some(Scheme::Negotiate)
        );
        assert_eq!(choose(&offer(&["Basic"])), Some(Scheme::Basic));
        assert_eq!(choose(&offer(&["Bearer", "Kerberos"])), None);
        assert_eq!(
            names(&offer(&["Bearer", "bearer", "Kerberos"])),
            "Bearer, Kerberos"
        );
    }

    #[test]
    fn finds_the_token_of_the_scheme_in_use() {
        let offered = [
            challenge("Negotiate", Some("abc")),
            challenge("NTLM", Some("def")),
        ];
        assert_eq!(token(&offered, Scheme::Ntlm), Some("def"));
        assert_eq!(token(&offered, Scheme::Negotiate), Some("abc"));
        assert_eq!(token(&[challenge("NTLM", None)], Scheme::Ntlm), None);
    }
}
