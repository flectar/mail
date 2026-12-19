//! How an Exchange server asks a client to sign in: the challenges of its
//! WWW-Authenticate headers (RFC 9110 11.6.1), and the way of signing in
//! this client picks from them.

use hyper::HeaderMap;
use hyper::header::WWW_AUTHENTICATE;

/// A way of signing in that the server offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scheme {
    /// Kerberos under the Negotiate scheme (RFC 4559): a ticket for the
    /// server, which Windows clients offer first.
    Kerberos,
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
            Self::Kerberos | Self::Negotiate => "Negotiate",
            Self::Basic => "Basic",
        }
    }
}

/// One challenge of a WWW-Authenticate header: its scheme, and the token
/// that follows, as an NTLM challenge has, or its auth-params, as a Bearer
/// challenge has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Challenge {
    pub(super) scheme: String,
    pub(super) token: Option<String>,
    /// Its auth-params, with their names in lower case and their values
    /// unquoted.
    pub(super) params: Vec<(String, String)>,
}

impl Challenge {
    /// The value of its auth-param `name`, whose case doesn't matter.
    pub(super) fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(param, _)| param.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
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

/// The way of signing in to use from what the server offers: Kerberos
/// under Negotiate when `kerberos` says the client can try it, then NTLM,
/// under its own name or Negotiate's, and Basic only when the server offers
/// neither.
pub(super) fn choose(offered: &[Challenge], kerberos: bool) -> Option<Scheme> {
    let offers = |name: &str| {
        offered
            .iter()
            .any(|challenge| challenge.scheme.eq_ignore_ascii_case(name))
    };
    [
        Scheme::Kerberos,
        Scheme::Ntlm,
        Scheme::Negotiate,
        Scheme::Basic,
    ]
    .into_iter()
    .filter(|scheme| kerberos || *scheme != Scheme::Kerberos)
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

/// The challenge of the scheme `name`, as `Bearer`, if one was offered.
pub(super) fn offered<'a>(offered: &'a [Challenge], name: &str) -> Option<&'a Challenge> {
    offered
        .iter()
        .find(|challenge| challenge.scheme.eq_ignore_ascii_case(name))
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
    let mut challenges: Vec<Challenge> = Vec::new();
    for element in split_outside_quotes(value) {
        let element = element.trim_matches([' ', '\t']);
        if element.is_empty() {
            continue;
        }
        if let Some(param) = auth_param(element) {
            if let Some(challenge) = challenges.last_mut() {
                challenge.params.push(param);
            }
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
        let mut challenge = Challenge {
            scheme: scheme.to_owned(),
            token: None,
            params: Vec::new(),
        };
        match auth_param(rest) {
            Some(param) => challenge.params.push(param),
            None => challenge.token = is_token68(rest).then(|| rest.to_owned()),
        }
        challenges.push(challenge);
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

/// `text` as an auth-param, `name=value` with the value a token or a
/// quoted string: the name in lower case and the value unquoted. A token68
/// ending in `=` padding isn't one.
fn auth_param(text: &str) -> Option<(String, String)> {
    let (name, value) = text.split_once('=')?;
    let name = name.trim_end_matches([' ', '\t']);
    let value = value.trim_start_matches([' ', '\t']);
    if !is_token(name) {
        return None;
    }
    let value = if is_token(value) {
        value.to_owned()
    } else {
        unquote(value)?
    };
    Some((name.to_ascii_lowercase(), value))
}

/// The text of the RFC 9110 quoted-string `text`, with its quoted pairs
/// undone.
fn unquote(text: &str) -> Option<String> {
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut value = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => value.push(characters.next()?),
            '"' => return None,
            character => value.push(character),
        }
    }
    Some(value)
}

/// An RFC 9110 token.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// An RFC 9110 token68, such as base64 with its padding.
pub(super) fn is_token68(text: &str) -> bool {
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
            params: Vec::new(),
        }
    }

    fn with_params(scheme: &str, params: &[(&str, &str)]) -> Challenge {
        Challenge {
            params: params
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
            ..challenge(scheme, None)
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
            with_params(
                "Basic",
                &[
                    ("realm", r#"mail.example.com, "main" site"#),
                    ("charset", "UTF-8"),
                ],
            ),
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
            [
                with_params("Basic", &[("realm", "simple")]),
                with_params(
                    "Newauth",
                    &[
                        ("realm", "apps"),
                        ("type", "1"),
                        ("title", r#"Login to "apps""#)
                    ]
                ),
            ]
        );
    }

    #[test]
    fn reads_the_bearer_challenge_exchange_sends() {
        // As Microsoft documents it for Exchange with hybrid modern
        // authentication, and Exchange with AD FS names its sign-in page
        // the same way.
        let mut headers = HeaderMap::new();
        for value in [
            "Negotiate",
            "NTLM",
            r#"Bearer client_id="00000002-0000-0ff1-ce00-000000000000", trusted_issuers="00000001-0000-0000-c000-000000000000@5de110f8-2e0f-4d45-891d-bcf2218e253d,00000004-0000-0ff1-ce00-000000000000@contoso.com", token_types="app_asserted_user_v1 service_asserted_app_v1", authorization_uri="https://adfs.contoso.com/adfs/oauth2/authorize""#,
        ] {
            headers.append(WWW_AUTHENTICATE, value.parse().unwrap());
        }
        let offered = challenges(&headers);
        let bearer = super::offered(&offered, "bearer").unwrap();
        assert_eq!(
            bearer.param("Authorization_URI"),
            Some("https://adfs.contoso.com/adfs/oauth2/authorize")
        );
        assert_eq!(
            bearer.param("token_types"),
            Some("app_asserted_user_v1 service_asserted_app_v1")
        );
        assert_eq!(bearer.params.len(), 4);
        assert_eq!(choose(&offered, false), Some(Scheme::Ntlm));
        // A broken quoted string is no auth-param.
        assert_eq!(parse(r#"Bearer realm="x\"#), [challenge("Bearer", None)]);
        assert_eq!(super::offered(&offered, "Kerberos"), None);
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
                with_params("Basic", &[("realm", "x")]),
            ]
        );
        // An auth-param is no token.
        assert_eq!(
            parse("Bearer realm=x"),
            [with_params("Bearer", &[("realm", "x")])]
        );
        assert_eq!(
            parse("Bearer realm = \"x\""),
            [with_params("Bearer", &[("realm", "x")])]
        );
    }

    #[test]
    fn picks_ntlm_over_negotiate_and_basic_only_alone() {
        let offer = |names: &[&str]| -> Vec<Challenge> {
            names.iter().map(|name| challenge(name, None)).collect()
        };
        assert_eq!(
            choose(&offer(&["Negotiate", "NTLM", "Basic"]), false),
            Some(Scheme::Ntlm)
        );
        assert_eq!(
            choose(&offer(&["basic", "negotiate"]), false),
            Some(Scheme::Negotiate)
        );
        assert_eq!(choose(&offer(&["Basic"]), false), Some(Scheme::Basic));
        assert_eq!(choose(&offer(&["Bearer", "Kerberos"]), false), None);
        assert_eq!(
            names(&offer(&["Bearer", "bearer", "Kerberos"])),
            "Bearer, Kerberos"
        );
    }

    #[test]
    fn picks_kerberos_first_when_negotiate_is_offered_and_it_can() {
        let offer = |names: &[&str]| -> Vec<Challenge> {
            names.iter().map(|name| challenge(name, None)).collect()
        };
        assert_eq!(
            choose(&offer(&["NTLM", "Negotiate", "Basic"]), true),
            Some(Scheme::Kerberos)
        );
        assert_eq!(choose(&offer(&["negotiate"]), true), Some(Scheme::Kerberos));
        // A ticket goes only under Negotiate (RFC 4559), so a bare
        // Kerberos challenge isn't one this client answers.
        assert_eq!(choose(&offer(&["NTLM", "Basic"]), true), Some(Scheme::Ntlm));
        assert_eq!(choose(&offer(&["Kerberos"]), true), None);
        assert_eq!(Scheme::Kerberos.name(), "Negotiate");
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
