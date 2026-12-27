//! Attachments too large for sendMail. Create a draft from the composer's
//! MIME without the ordinary files, attach those files in order, then send
//! that draft. See https://learn.microsoft.com/graph/outlook-large-attachments

use super::delta::id_of;
use super::{
    BeforeSend, MAX_MIME, Mail, Method, Payload, Result, StatusCode, Url, Value, decode, invalid,
    refused, throttled, too_large, transport_error,
};
use crate::mime::{OutgoingAttachment, OutgoingMessage, build_message, build_message_owned};
use crate::net::timeouts;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};

// Sequential ranges under 4 MB. Only the server's final 201 completes a file.
const CHUNK: usize = 2 * 1024 * 1024;
const SESSION_MIN: usize = 3 * 1024 * 1024;

pub(crate) struct Upload {
    draft: Vec<u8>,
    files: Vec<OutgoingAttachment>,
    original: [u8; 32],
}

/// Only the composer can separate attachments safely. Never take apart a
/// signed/encrypted message or arbitrary MIME received from another device.
pub(crate) fn prepare(out: OutgoingMessage<'_>) -> Result<(String, Vec<u8>, Option<Upload>)> {
    if out.attachments.is_empty() {
        let (id, raw) = build_message_owned(out)?;
        return Ok((id, raw, None));
    }
    let (id, raw) = build_message(&out)?;
    if raw.len() <= MAX_MIME {
        return Ok((id, raw, None));
    }

    // Keep calendar parts in the MIME: the builder also makes the inline
    // invitation from them. Inline images stay with their HTML body.
    let (calendar, files): (Vec<_>, Vec<_>) = out.attachments.into_iter().partition(|file| {
        file.mime_type
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/calendar"))
    });
    let body = OutgoingMessage {
        attachments: calendar,
        message_id: Some(&id),
        ..out
    };
    let (_, draft) = build_message_owned(body)?;
    if draft.len() > MAX_MIME || files.is_empty() {
        // SMTP may still accept the original. Mail::send checks the direct
        // limit before requesting a Graph token.
        return Ok((id, raw, None));
    }
    let original = Sha256::digest(&raw).into();
    Ok((
        id,
        raw,
        Some(Upload {
            draft,
            files,
            original,
        }),
    ))
}

/// The URL includes a short-lived secret. Use it unchanged, with the
/// account's proxy, no cookies, no redirects and no Graph bearer token.
fn upload_url(link: &str) -> Result<Url> {
    let bad = || invalid("attachment upload URL");
    let url = Url::parse(link).map_err(|_| bad())?;
    if link.len() > super::super::MAX_GRAPH_PAGINATION_URL_BYTES
        || url.scheme() != "https"
        || url.host_str() != Some("outlook.office.com")
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with("/api/")
    {
        return Err(bad());
    }
    Ok(url)
}

impl Mail {
    pub(crate) async fn create_upload_draft(&self, raw: &[u8], upload: &Upload) -> Result<String> {
        // The queue may have protected the message after building it. Never
        // fall back to uploading the unprotected parts of such a message.
        if <[u8; 32]>::from(Sha256::digest(raw)) != upload.original {
            return Err(too_large());
        }
        let response = self
            .response(
                Method::POST,
                self.endpoint(&["messages"])?,
                Some(Payload::Mime(&upload.draft)),
                None,
            )
            .await?;
        if response.status() != StatusCode::CREATED {
            return Err(refused(response.status()));
        }
        let draft: Value = decode(response).await?;
        if draft["isDraft"] != true {
            return Err(invalid("upload draft"));
        }
        Ok(id_of(&draft)?.to_owned())
    }

    pub(crate) async fn upload_and_send(
        &self,
        id: &str,
        upload: &Upload,
        before: BeforeSend<'_>,
    ) -> Result<()> {
        for file in &upload.files {
            if file.bytes.len() < SESSION_MIN {
                let body = json!({
                    "@odata.type":"#microsoft.graph.fileAttachment",
                    "name": file.filename, "contentType":file.mime_type,
                    "contentBytes":STANDARD.encode(&file.bytes),
                });
                let url = self.endpoint(&["messages", id, "attachments"])?;
                let response = self.request(Method::POST, url, Some(body)).await?;
                if response.status() != StatusCode::CREATED {
                    return Err(invalid("attachment response"));
                }
            } else {
                self.upload_file(id, file).await?;
            }
        }
        self.submit(self.endpoint(&["messages", id, "send"])?, None, before)
            .await
    }

    async fn upload_file(&self, draft: &str, file: &OutgoingAttachment) -> Result<()> {
        let url = self.endpoint(&["messages", draft, "attachments", "createUploadSession"])?;
        let total = file.bytes.len();
        let body = json!({"AttachmentItem":{
            "attachmentType":"file","name":file.filename,"contentType":file.mime_type,"size":total
        }});
        let response = self.request(Method::POST, url, Some(body)).await?;
        let session: Value = decode(response).await?;
        let url = upload_url(session["uploadUrl"].as_str().unwrap_or_default())?;
        #[cfg(not(test))]
        let http = super::super::graph_http_client(self.route)?;
        #[cfg(test)]
        let (url, http) = super::transport(self.route, url, &self.token().await?)?;
        let mut start = 0;
        for chunk in file.bytes.chunks(CHUNK) {
            let next = start + chunk.len();
            let response = http
                .put(url.clone())
                .timeout(timeouts::for_size(
                    timeouts::scaled(self.wait),
                    chunk.len() as u64,
                ))
                .header("Content-Type", "application/octet-stream")
                .header(
                    "Content-Range",
                    format!("bytes {start}-{}/{total}", next - 1),
                )
                .body(chunk.to_vec())
                .send()
                .await
                .map_err(transport_error)?;
            let status = response.status();
            if let Some(limit) = throttled(
                status.as_u16(),
                crate::net::retry_after::of(response.headers()),
                "",
            ) {
                return Err(limit);
            }
            if !status.is_success() {
                return Err(refused(status));
            }
            if next == total && status == StatusCode::CREATED {
                return Ok(());
            }
            if status != StatusCode::OK || next == total {
                return Err(invalid("upload completion"));
            }
            let progress: Value = decode(response).await?;
            let expected = progress["nextExpectedRanges"][0]
                .as_str()
                .and_then(|value| value.trim_end_matches('-').parse::<usize>().ok());
            if expected != Some(next) {
                return Err(invalid("upload range"));
            }
            start = next;
        }
        Err(invalid("attachment length"))
    }
}
