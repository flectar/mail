//! Autodiscover's plain XML (POX) requests and answers, as Outlook sends
//! and reads them ([MS-OXDSCLI] 2.2.3 and 2.2.4).
//!
//! [MS-OXDSCLI]: https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-oxdscli/

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

/// The deepest nesting read before an answer counts as malformed.
const MAX_DEPTH: usize = 64;

/// The request for `address`'s settings in the Outlook schema, the one
/// whose answers name the web services (MS-OXDSCLI 2.2.3, the example of
/// 4.1).
pub(super) fn request(address: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006">"#,
            "<Request>",
            "<EMailAddress>{address}</EMailAddress>",
            "<AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema>",
            "</Request>",
            "</Autodiscover>",
        ),
        address = quick_xml::escape::escape(address),
    )
}

/// What an answer says.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// The mailbox's settings.
    Settings(Settings),
    /// Ask again for this address (Action redirectAddr).
    RedirectAddr(String),
    /// Ask again at this address (Action redirectUrl).
    RedirectUrl(String),
    /// The server couldn't answer (MS-OXDSCLI 2.2.4.1.1.3).
    Error {
        code: String,
        message: Option<String>,
    },
}

/// The settings an answer gives.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) display_name: Option<String>,
    /// The mailbox's primary address, its AutoDiscoverSMTPAddress.
    pub(super) address: Option<String>,
    /// Each Protocol's Type and EwsUrl, in the answer's order.
    pub(super) ews_urls: Vec<(String, String)>,
}

impl Settings {
    /// The web services' https address: the external one (EXPR) first,
    /// then the internal one (EXCH), as the EWS Managed API takes them,
    /// since the app may be outside the organization's network.
    pub(super) fn ews_url(&self) -> Option<&str> {
        ["EXPR", "EXCH"].into_iter().find_map(|kind| {
            self.ews_urls.iter().find_map(|(found, url)| {
                (found.eq_ignore_ascii_case(kind)
                    && url::Url::parse(url).is_ok_and(|url| url.scheme() == "https"))
                .then_some(url.as_str())
            })
        })
    }
}

/// What a scan collects.
#[derive(Default)]
struct Scan {
    action: Option<String>,
    redirect_addr: Option<String>,
    redirect_url: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
    settings: Settings,
    /// The Type and EwsUrl of the Protocol the scan is in.
    protocol: Option<(Option<String>, Option<String>)>,
}

/// Read an answer. Names are matched without their namespaces, which the
/// answer's two schemas share. `None` for malformed XML or another
/// document.
pub(super) fn parse(body: &str) -> Option<Answer> {
    let mut reader = Reader::from_str(body);
    let mut scan = Scan::default();
    let mut path: Vec<String> = Vec::new();
    let mut text = String::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(element) => {
                if path.len() >= MAX_DEPTH {
                    return None;
                }
                let name = local_name(&element);
                if path.is_empty() && name != "Autodiscover" {
                    return None;
                }
                path.push(name);
                if within(&path, &["Account", "Protocol"]) {
                    scan.protocol = Some((None, None));
                }
                text.clear();
            }
            Event::Text(content) => text.push_str(&content.xml10_content()),
            Event::GeneralRef(reference) => {
                if let Some(character) = reference.resolve_char_ref().ok()? {
                    text.push(character);
                } else {
                    text.push_str(quick_xml::escape::resolve_predefined_entity(&reference)?);
                }
            }
            Event::CData(content) => text.push_str(&content.xml10_content()),
            Event::End(_) => {
                let value = Some(text.trim().to_owned()).filter(|value| !value.is_empty());
                if within(&path, &["User", "DisplayName"]) {
                    scan.settings.display_name = value;
                } else if within(&path, &["User", "AutoDiscoverSMTPAddress"]) {
                    scan.settings.address = value;
                } else if within(&path, &["Account", "Action"]) {
                    scan.action = value;
                } else if within(&path, &["Account", "RedirectAddr"]) {
                    scan.redirect_addr = value;
                } else if within(&path, &["Account", "RedirectUrl"]) {
                    scan.redirect_url = value;
                } else if within(&path, &["Account", "Protocol", "Type"]) {
                    if let Some((kind, _)) = scan.protocol.as_mut() {
                        *kind = value;
                    }
                } else if within(&path, &["Account", "Protocol", "EwsUrl"]) {
                    if let Some((_, url)) = scan.protocol.as_mut() {
                        *url = value;
                    }
                } else if within(&path, &["Account", "Protocol"]) {
                    if let Some((Some(kind), Some(url))) = scan.protocol.take() {
                        scan.settings.ews_urls.push((kind, url));
                    }
                } else if within(&path, &["Error", "ErrorCode"]) {
                    scan.error_code = value;
                } else if within(&path, &["Error", "Message"]) {
                    scan.error_message = value;
                }
                path.pop()?;
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !path.is_empty() {
        return None;
    }
    if let Some(code) = scan.error_code {
        return Some(Answer::Error {
            code,
            message: scan.error_message,
        });
    }
    match scan.action.as_deref() {
        Some(action) if action.eq_ignore_ascii_case("redirectAddr") => {
            scan.redirect_addr.map(Answer::RedirectAddr)
        }
        Some(action) if action.eq_ignore_ascii_case("redirectUrl") => {
            scan.redirect_url.map(Answer::RedirectUrl)
        }
        Some(action) if !action.eq_ignore_ascii_case("settings") => None,
        _ => Some(Answer::Settings(scan.settings)),
    }
}

/// Whether `path` is `Autodiscover`, `Response` and then `rest`.
fn within(path: &[String], rest: &[&str]) -> bool {
    path.len() == rest.len() + 2
        && path[1] == "Response"
        && path[2..]
            .iter()
            .zip(rest)
            .all(|(name, wanted)| name == wanted)
}

fn local_name(element: &BytesStart<'_>) -> String {
    element.local_name().into_inner().to_owned()
}

/// The settings example of MS-OXDSCLI 4.3, shortened, with an internal
/// EwsUrl that differs from the external one.
#[cfg(test)]
pub(super) const SETTINGS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
  <Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a">
    <User>
      <DisplayName>User Display Name</DisplayName>
      <LegacyDN>/o=microsoft/ou=Contoso/cn=Recipients/cn=486021</LegacyDN>
      <AutoDiscoverSMTPAddress>user@Contoso.com</AutoDiscoverSMTPAddress>
      <DeploymentId>30c3a927-42aa-5de8-91e3-8e5b4655ed00</DeploymentId>
    </User>
    <Account>
      <AccountType>email</AccountType>
      <Action>settings</Action>
      <Protocol>
        <Type>EXCH</Type>
        <Server>ExchangeServer.Contoso.com</Server>
        <ASUrl>https://mail.Contoso.com/ews/exchange.asmx</ASUrl>
        <EwsUrl>https://internal.Contoso.com/ews/exchange.asmx</EwsUrl>
        <OOFUrl>https://mail.Contoso.com/ews/exchange.asmx</OOFUrl>
      </Protocol>
      <Protocol>
        <Type>EXPR</Type>
        <Server>RPCHTTPServer.Contoso.com</Server>
        <SSL>On</SSL>
        <AuthPackage>Ntlm</AuthPackage>
        <EcpUrl-um>?p=customize/voicemail.aspx&amp;exsvurl=1</EcpUrl-um>
        <EwsUrl>https://mail.Contoso.com/ews/exchange.asmx</EwsUrl>
      </Protocol>
      <Protocol>
        <Type>WEB</Type>
        <External>
          <OWAUrl AuthenticationMethod="Fba">https://mail.Contoso.com/owa</OWAUrl>
          <Protocol>
            <Type>EXPR</Type>
            <ASUrl>https://mail.Contoso.com/ews/exchange.asmx</ASUrl>
          </Protocol>
        </External>
      </Protocol>
    </Account>
  </Response>
</Autodiscover>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_names_the_address_in_the_outlook_schema() {
        assert_eq!(
            request("ana&bo@example.com"),
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006">"#,
                "<Request><EMailAddress>ana&amp;bo@example.com</EMailAddress>",
                "<AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema>",
                "</Request></Autodiscover>",
            )
        );
    }

    #[test]
    fn settings_give_the_external_web_services_first() {
        let Some(Answer::Settings(settings)) = parse(SETTINGS) else {
            panic!("no settings");
        };
        assert_eq!(settings.display_name.as_deref(), Some("User Display Name"));
        assert_eq!(settings.address.as_deref(), Some("user@Contoso.com"));
        // Only the Account's own protocols count, not those within WEB.
        assert_eq!(
            settings.ews_urls,
            [
                (
                    "EXCH".to_owned(),
                    "https://internal.Contoso.com/ews/exchange.asmx".to_owned()
                ),
                (
                    "EXPR".to_owned(),
                    "https://mail.Contoso.com/ews/exchange.asmx".to_owned()
                ),
            ]
        );
        assert_eq!(
            settings.ews_url(),
            Some("https://mail.Contoso.com/ews/exchange.asmx")
        );
        // Without an external address, the internal one.
        let internal = SETTINGS.replace(
            "<EwsUrl>https://mail.Contoso.com/ews/exchange.asmx</EwsUrl>",
            "",
        );
        let Some(Answer::Settings(settings)) = parse(&internal) else {
            panic!("no settings");
        };
        assert_eq!(
            settings.ews_url(),
            Some("https://internal.Contoso.com/ews/exchange.asmx")
        );
        // An address without TLS isn't taken.
        let plain = internal.replace("https://internal.", "http://internal.");
        let Some(Answer::Settings(settings)) = parse(&plain) else {
            panic!("no settings");
        };
        assert_eq!(settings.ews_url(), None);
    }

    #[test]
    fn a_byte_order_mark_and_prefixes_are_read_through() {
        let marked = format!(
            "\u{feff}{}",
            SETTINGS
                .replace("<Autodiscover ", "<a:Autodiscover xmlns:a=\"urn:a\" ")
                .replace("</Autodiscover>", "</a:Autodiscover>")
        );
        let Some(Answer::Settings(settings)) = parse(&marked) else {
            panic!("no settings");
        };
        assert_eq!(
            settings.ews_url(),
            Some("https://mail.Contoso.com/ews/exchange.asmx")
        );
    }

    #[test]
    fn redirects_name_an_address_or_a_url() {
        // MS-OXDSCLI 4.2.
        let address = r#"<?xml version="1.0" encoding="utf-8"?>
<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
  <Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a">
    <Account>
      <Action>redirectAddr</Action>
      <RedirectAddr>user@subdomain.contoso.com</RedirectAddr>
    </Account>
  </Response>
</Autodiscover>"#;
        assert_eq!(
            parse(address),
            Some(Answer::RedirectAddr("user@subdomain.contoso.com".into()))
        );
        let url = address
            .replace("redirectAddr</Action>", "redirectUrl</Action>")
            .replace(
                "<RedirectAddr>user@subdomain.contoso.com</RedirectAddr>",
                "<RedirectUrl>https://autodiscover.contoso.net/autodiscover/autodiscover.xml</RedirectUrl>",
            );
        assert_eq!(
            parse(&url),
            Some(Answer::RedirectUrl(
                "https://autodiscover.contoso.net/autodiscover/autodiscover.xml".into()
            ))
        );
        // A redirect without its target isn't an answer.
        let empty = address.replace(
            "<RedirectAddr>user@subdomain.contoso.com</RedirectAddr>",
            "<RedirectAddr/>",
        );
        assert_eq!(parse(&empty), None);
    }

    #[test]
    fn errors_give_their_code_and_message() {
        // MS-OXDSCLI 4.5.
        let error = r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
  <Response>
    <Error Time="17:40:40.6157343" Id="3191339394">
      <ErrorCode>500</ErrorCode>
      <Message>The email address cannot be found.</Message>
      <DebugData />
    </Error>
  </Response>
</Autodiscover>"#;
        assert_eq!(
            parse(error),
            Some(Answer::Error {
                code: "500".into(),
                message: Some("The email address cannot be found.".into()),
            })
        );
    }

    #[test]
    fn other_documents_are_no_answer() {
        assert_eq!(parse("<html><body>Sign in</body></html>"), None);
        assert_eq!(parse("not xml <"), None);
        assert_eq!(parse("<Autodiscover><Response>"), None);
        let deep = format!("<Autodiscover>{}", "<a>".repeat(MAX_DEPTH));
        assert_eq!(parse(&deep), None);
        let unknown = SETTINGS.replace(">settings</Action>", ">mobileSync</Action>");
        assert_eq!(parse(&unknown), None);
    }
}
