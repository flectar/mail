//! SOAP envelopes of Exchange Web Services, and what an answer says went
//! wrong.

use super::xml::MAX_DEPTH;
use crate::error::{CoreError, LimitKind};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::time::Duration;

/// The schema version requests ask for. Exchange 2013 SP1 is the newest
/// value the RequestServerVersion element documents, and every supported
/// Exchange Server takes it.
const SERVER_VERSION: &str = "Exchange2013_SP1";

/// The code of a [`Problem`] with an answer that doesn't hold what it
/// should, which no EWS response code names.
pub(crate) const MALFORMED: &str = "Malformed";

/// The code of a [`Problem`] with an item larger than this app reads, which
/// no EWS response code names either.
pub(crate) const TOO_LARGE: &str = "TooLarge";

/// The code of a [`Problem`] with an item for which the request fails as a
/// whole, which no EWS response code names either.
pub(crate) const FAILED: &str = "Failed";

/// A GetFolder request for the inbox's id: the lightest request that needs
/// a signed-in user with a mailbox.
pub(super) const GET_INBOX: &str = concat!(
    "<m:GetFolder>",
    "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
    r#"<m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds>"#,
    "</m:GetFolder>",
);

/// [`GET_INBOX`] for the inbox of the mailbox at `address`, which only a
/// sign-in that may open that mailbox gets.
pub(super) fn get_inbox_of(address: &str) -> String {
    format!(
        concat!(
            "<m:GetFolder>",
            "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
            r#"<m:FolderIds><t:DistinguishedFolderId Id="inbox">"#,
            "<t:Mailbox><t:EmailAddress>{address}</t:EmailAddress></t:Mailbox>",
            "</t:DistinguishedFolderId></m:FolderIds>",
            "</m:GetFolder>",
        ),
        address = super::xml::escape(address),
    )
}

/// The envelope of a request whose SOAP body is `operation`.
pub(super) fn envelope(operation: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/""#,
            r#" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#,
            r#" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages">"#,
            r#"<soap:Header><t:RequestServerVersion Version="{version}"/></soap:Header>"#,
            "<soap:Body>{operation}</soap:Body></soap:Envelope>",
        ),
        version = SERVER_VERSION,
        operation = operation,
    )
}

/// What went wrong with a request, as a SOAP fault or a response message
/// says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    /// The EWS response code, such as `ErrorServerBusy`.
    pub(super) code: Option<String>,
    /// The server's words.
    pub(super) text: Option<String>,
    /// The code and words of the problem behind an
    /// ErrorInternalServerError, its InnerErrorResponseCode and
    /// InnerErrorMessageText.
    pub(super) inner_code: Option<String>,
    pub(super) inner_text: Option<String>,
    /// How long the server asks clients to wait, its BackOffMilliseconds.
    pub(super) back_off: Option<Duration>,
}

impl Problem {
    /// An answer that doesn't hold what it should: `what` names the gap.
    pub(super) fn malformed(what: &str) -> Self {
        Self {
            code: Some(MALFORMED.to_owned()),
            text: Some(format!("the answer has {what}")),
            ..Self::default()
        }
    }

    /// An item larger than this app reads.
    pub(super) fn too_large() -> Self {
        Self {
            code: Some(TOO_LARGE.to_owned()),
            text: Some("the item is too large".to_owned()),
            ..Self::default()
        }
    }

    /// An item for which the request fails, with the `error` it fails with.
    pub(super) fn failed(error: String) -> Self {
        Self {
            code: Some(FAILED.to_owned()),
            text: Some(error),
            ..Self::default()
        }
    }

    /// The EWS response code, such as `ErrorItemNotFound`: the one behind
    /// an internal server error, when it names one.
    pub(crate) fn code(&self) -> &str {
        self.inner_code
            .as_deref()
            .or(self.code.as_deref())
            .unwrap_or_default()
    }

    /// The error for the app. A busy server, and a user over the number
    /// of requests at once their throttling policy allows, ask to wait.
    /// The problem behind an internal server error counts in its place, as
    /// a busy server may answer with one (status 200 and
    /// ErrorInternalServerError around ErrorServerBusy).
    pub(super) fn into_error(self, server: &str) -> CoreError {
        let code = self.inner_code.or(self.code);
        let text = self.inner_text.or(self.text);
        let kind = match code.as_deref() {
            Some("ErrorServerBusy") => Some(LimitKind::Requests),
            Some("ErrorExceededConnectionCount") => Some(LimitKind::Connections),
            _ => None,
        };
        let detail = match (text, code) {
            // This one names the server already.
            (Some(error), Some(code)) if code == FAILED => return CoreError::Exchange(error),
            (Some(text), Some(code)) => format!("{text} ({code})"),
            (Some(text), None) => text,
            (None, Some(code)) => code,
            (None, None) => "the request failed".to_owned(),
        };
        match kind {
            Some(kind) => CoreError::RateLimited {
                service: server.to_owned(),
                kind,
                retry_after: self.back_off,
                detail,
            },
            None => CoreError::Exchange(format!("{server}: {detail}")),
        }
    }
}

/// The server's own words in an error made here from one of its answers, or
/// `Some(None)` when the answer had none. `None` for what is no answer of a
/// server. EWS's codes all start with Error, unlike those for what the app
/// itself says.
pub(crate) fn server_words(reason: &str) -> Option<Option<&str>> {
    if reason.contains(super::UNAVAILABLE) {
        return Some(None);
    }
    let is_code = |code: &str| {
        code.starts_with("Error") && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    let (_, detail) = reason.split_once(": ")?;
    let coded = detail
        .strip_suffix(')')
        .and_then(|detail| detail.rsplit_once(" ("));
    match coded {
        Some((words, code)) if is_code(code) => {
            let words = words.trim();
            // Some servers give the code in place of words.
            Some((!words.is_empty() && words != code).then_some(words))
        }
        _ => is_code(detail).then_some(None),
    }
}

/// The problem a SOAP fault reports, as EWS answers a failed request with
/// status 500. `None` when `body` isn't a fault.
pub(super) fn fault(body: &str) -> Option<Problem> {
    let scan = scan(body)?;
    scan.fault
}

/// How the first response message of an answer went: `Ok` for success
/// (or a warning), or what went wrong. `None` when the answer has no
/// response message, as when it isn't from EWS at all.
pub(super) fn first_response(body: &str) -> Option<Result<(), Problem>> {
    let scan = scan(body)?;
    if let Some(fault) = scan.fault {
        return Some(Err(fault));
    }
    let (class, problem) = scan.first?;
    Some(if class == "Error" {
        Err(problem)
    } else {
        Ok(())
    })
}

#[derive(Default)]
struct Scan {
    fault: Option<Problem>,
    /// The ResponseClass of the first response message and its problem.
    first: Option<(String, Problem)>,
}

/// Where the scan is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Within {
    Fault,
    /// The first response message, opened at this depth.
    First(usize),
    Elsewhere,
}

/// Read what this layer needs from an answer: a fault's code, text and
/// back-off, and the first response message's class, code, text, inner
/// problem and back-off. Names are matched without prefixes, as servers
/// choose their own. `None` for malformed XML.
fn scan(body: &str) -> Option<Scan> {
    let mut reader = Reader::from_str(body);
    let mut scan = Scan::default();
    let mut path: Vec<String> = Vec::new();
    let mut within = Within::Elsewhere;
    // The Name of the MessageXml Value the scan is in.
    let mut value_name: Option<String> = None;
    let mut text = String::new();
    loop {
        let event = reader.read_event().ok()?;
        match event {
            Event::Start(element) => {
                if path.len() >= MAX_DEPTH {
                    return None;
                }
                let name = local_name(&element);
                match name.as_str() {
                    "Fault" if scan.fault.is_none() => {
                        scan.fault = Some(Problem::default());
                        within = Within::Fault;
                    }
                    _ if name.ends_with("ResponseMessage")
                        && scan.first.is_none()
                        && within == Within::Elsewhere =>
                    {
                        if let Some(class) = attribute(&element, "ResponseClass") {
                            scan.first = Some((class, Problem::default()));
                            within = Within::First(path.len());
                        }
                    }
                    "Value" => value_name = attribute(&element, "Name"),
                    _ => {}
                }
                path.push(name);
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
                let name = path.pop()?;
                let value = text.trim();
                let problem = match within {
                    Within::Fault => scan.fault.as_mut(),
                    Within::First(_) => scan.first.as_mut().map(|(_, problem)| problem),
                    Within::Elsewhere => None,
                };
                if let Some(problem) = problem {
                    match name.as_str() {
                        "faultstring" | "MessageText" if !value.is_empty() => {
                            problem.text = Some(value.to_owned());
                        }
                        "ResponseCode" if !value.is_empty() => {
                            problem.code = Some(value.to_owned());
                        }
                        "Value" if !value.is_empty() => match value_name.as_deref() {
                            Some("BackOffMilliseconds") => {
                                problem.back_off = value.parse().ok().map(Duration::from_millis);
                            }
                            Some("InnerErrorResponseCode") => {
                                problem.inner_code = Some(value.to_owned());
                            }
                            Some("InnerErrorMessageText") => {
                                problem.inner_text = Some(value.to_owned());
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                if name == "Value" {
                    value_name = None;
                }
                match within {
                    Within::Fault if name == "Fault" => within = Within::Elsewhere,
                    Within::First(depth) if path.len() == depth => within = Within::Elsewhere,
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    path.is_empty().then_some(scan)
}

fn local_name(element: &BytesStart<'_>) -> String {
    element.local_name().into_inner().to_owned()
}

fn attribute(element: &BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.local_name().into_inner() == name)
        .and_then(|attribute| {
            attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
        })
        .map(|value| value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::test_server::SERVER_BUSY;

    #[test]
    fn requests_ask_for_exchange_2013_sp1_schemas() {
        let envelope = envelope(GET_INBOX);
        assert!(envelope.contains(r#"<t:RequestServerVersion Version="Exchange2013_SP1"/>"#));
        assert!(envelope.contains("<soap:Body><m:GetFolder>"));
        // The envelope is well-formed XML.
        assert!(scan(&envelope).is_some());
    }

    #[test]
    fn a_busy_server_asks_to_wait_as_long_as_it_says() {
        let problem = fault(SERVER_BUSY).unwrap();
        assert_eq!(problem.code.as_deref(), Some("ErrorServerBusy"));
        assert_eq!(problem.back_off, Some(Duration::from_millis(297_749)));
        match problem.into_error("mail.example.com") {
            CoreError::RateLimited {
                service,
                kind,
                retry_after,
                detail,
            } => {
                assert_eq!(service, "mail.example.com");
                assert_eq!(kind, LimitKind::Requests);
                assert_eq!(retry_after, Some(Duration::from_millis(297_749)));
                assert!(detail.starts_with("The server cannot service this request"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reads_the_first_response_message() {
        // As in the GetFolder examples of the EWS reference.
        let success = r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">
  <soap:Header><t:ServerVersionInfo MajorVersion="15" MinorVersion="2" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" /></soap:Header>
  <soap:Body>
    <GetFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns="http://schemas.microsoft.com/exchange/services/2006/messages">
      <m:ResponseMessages>
        <m:GetFolderResponseMessage ResponseClass="Success">
          <m:ResponseCode>NoError</m:ResponseCode>
          <m:Folders><t:Folder xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><t:FolderId Id="AQApA=" ChangeKey="AQAAAB" /></t:Folder></m:Folders>
        </m:GetFolderResponseMessage>
      </m:ResponseMessages>
    </GetFolderResponse>
  </soap:Body>
</soap:Envelope>"#;
        assert_eq!(first_response(success), Some(Ok(())));

        let error = r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">
  <soap:Body>
    <GetFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages">
      <m:ResponseMessages>
        <m:GetFolderResponseMessage ResponseClass="Error">
          <m:MessageText>Id is malformed &amp; can&apos;t be used.</m:MessageText>
          <m:ResponseCode>ErrorInvalidIdMalformed</m:ResponseCode>
          <m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>
          <m:Folders />
        </m:GetFolderResponseMessage>
        <m:GetFolderResponseMessage ResponseClass="Error">
          <m:ResponseCode>ErrorItemNotFound</m:ResponseCode>
        </m:GetFolderResponseMessage>
      </m:ResponseMessages>
    </GetFolderResponse>
  </soap:Body>
</soap:Envelope>"#;
        let problem = first_response(error).unwrap().unwrap_err();
        assert_eq!(problem.code.as_deref(), Some("ErrorInvalidIdMalformed"));
        assert_eq!(
            problem.text.as_deref(),
            Some("Id is malformed & can't be used.")
        );
        let CoreError::Exchange(message) = problem.into_error("mail.example.com") else {
            panic!("not an Exchange error");
        };
        assert_eq!(
            message,
            "mail.example.com: Id is malformed & can't be used. (ErrorInvalidIdMalformed)"
        );
    }

    #[test]
    fn a_busy_server_behind_an_internal_server_error_asks_to_wait() {
        // Status 200 and ErrorInternalServerError around ErrorServerBusy,
        // as Microsoft's EWS throttling documentation describes, with the
        // inner problem in MessageXml as Exchange reports it.
        let busy = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
  <s:Body>
    <m:GetFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
      <m:ResponseMessages>
        <m:GetFolderResponseMessage ResponseClass="Error">
          <m:MessageText>An internal server error occurred. The operation failed.</m:MessageText>
          <m:ResponseCode>ErrorInternalServerError</m:ResponseCode>
          <m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>
          <m:MessageXml>
            <t:Value Name="InnerErrorMessageText">The server cannot service this request right now. Try again later.</t:Value>
            <t:Value Name="InnerErrorResponseCode">ErrorServerBusy</t:Value>
            <t:Value Name="InnerErrorDescriptiveLinkKey">0</t:Value>
          </m:MessageXml>
        </m:GetFolderResponseMessage>
      </m:ResponseMessages>
    </m:GetFolderResponse>
  </s:Body>
</s:Envelope>"#;
        let problem = first_response(busy).unwrap().unwrap_err();
        assert_eq!(problem.code.as_deref(), Some("ErrorInternalServerError"));
        assert_eq!(problem.inner_code.as_deref(), Some("ErrorServerBusy"));
        match problem.into_error("mail.example.com") {
            CoreError::RateLimited {
                kind,
                retry_after,
                detail,
                ..
            } => {
                assert_eq!(kind, LimitKind::Requests);
                assert_eq!(retry_after, None);
                assert_eq!(
                    detail,
                    "The server cannot service this request right now. Try again later. (ErrorServerBusy)"
                );
            }
            other => panic!("{other:?}"),
        }
        // Another inner problem names itself.
        let quota = busy
            .replace(">ErrorServerBusy<", ">ErrorQuotaExceeded<")
            .replace(
                "The server cannot service this request right now. Try again later.",
                "The mailbox is over its quota.",
            );
        let CoreError::Exchange(message) = first_response(&quota)
            .unwrap()
            .unwrap_err()
            .into_error("mail.example.com")
        else {
            panic!("not an Exchange error");
        };
        assert_eq!(
            message,
            "mail.example.com: The mailbox is over its quota. (ErrorQuotaExceeded)"
        );
    }

    #[test]
    fn other_answers_are_no_response() {
        assert_eq!(first_response("<html><body>Sign in</body></html>"), None);
        assert_eq!(first_response("not xml <"), None);
        assert_eq!(fault("<html><body>Error</body></html>"), None);
        let deep = "<a>".repeat(MAX_DEPTH + 1);
        assert!(scan(&deep).is_none());
    }
}
