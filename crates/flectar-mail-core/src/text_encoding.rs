//! Reading a message whose text names the wrong encoding, or none.

use crate::error::{CoreError, Result};
use crate::{Core, InlineImageLimits, mime};

const CONTENT_TYPE: &[u8] = b"content-type:";

impl Core {
    /// The text and the HTML of a message read again from its original, in
    /// `charset` whatever encoding it names, or as it says without one.
    /// Nothing is stored.
    pub async fn body_in_encoding(
        &self,
        message_id: i64,
        charset: Option<String>,
    ) -> Result<(Option<String>, Option<String>)> {
        let raw = self.message_original(message_id).await?;
        let body = tokio::task::spawn_blocking(move || match charset {
            Some(charset) => mime::parse_message(&with_charset(&raw, &charset)),
            None => mime::parse_message(&raw),
        })
        .await
        .map_err(|error| CoreError::Other(error.to_string()))??;
        let html = match body.html {
            Some(html) => {
                let limits = InlineImageLimits::READER;
                Some(self.inline_cid_images(message_id, html, limits).await.html)
            }
            None => None,
        };
        Ok((body.text, html))
    }
}

/// `raw` with `charset` as the encoding of every text part.
fn with_charset(raw: &[u8], charset: &str) -> Vec<u8> {
    let mut lines = raw.split_inclusive(|byte| *byte == b'\n').peekable();
    let mut read = Vec::with_capacity(raw.len() + 64);
    let named = raw
        .split_inclusive(|byte| *byte == b'\n')
        .take_while(|line| !line.trim_ascii().is_empty())
        .any(is_content_type);
    if !named {
        let header = format!("Content-Type: text/plain; charset={charset}\r\n");
        read.extend_from_slice(header.as_bytes());
    }
    while let Some(line) = lines.next() {
        if !is_content_type(line) {
            read.extend_from_slice(line);
            continue;
        }
        let mut field = line.to_vec();
        while let Some(folded) = lines.next_if(|line| matches!(line.first(), Some(b' ' | b'\t'))) {
            field.extend_from_slice(folded);
        }
        let value = String::from_utf8_lossy(&field[CONTENT_TYPE.len()..]);
        let mut parameters = value.trim().split(';');
        let media_type = parameters.next().unwrap_or_default();
        if !media_type.to_ascii_lowercase().starts_with("text/") {
            read.extend_from_slice(&field);
            continue;
        }
        let mut header = format!("Content-Type: {media_type}; charset={charset}");
        for parameter in parameters {
            let name = parameter.trim_start().to_ascii_lowercase();
            if !name.is_empty() && !name.starts_with("charset") {
                header.push(';');
                header.push_str(parameter);
            }
        }
        header.push_str("\r\n");
        read.extend_from_slice(header.as_bytes());
    }
    read
}

fn is_content_type(line: &[u8]) -> bool {
    line.get(..CONTENT_TYPE.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(CONTENT_TYPE))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "zażółć" in Windows-1250.
    const WORD: &[u8] = b"za\xbf\xf3\xb3\xe6";

    fn read(headers: &str) -> crate::mime::ParsedBody {
        let raw = [headers.as_bytes(), b"\r\n", WORD, b"\r\n"].concat();
        mime::parse_message(&with_charset(&raw, "windows-1250")).unwrap()
    }

    #[test]
    fn text_reads_in_the_chosen_encoding_whatever_it_names() {
        for headers in [
            "Subject: a\r\nContent-Type: text/plain; charset=iso-8859-1; format=flowed\r\n",
            "Subject: a\r\ncontent-type: text/plain;\r\n\tcharset=\"utf-8\"\r\n",
            "Subject: a\r\nContent-Type: text/plain\r\n",
            "Subject: a\r\n",
        ] {
            let text = read(headers).text.unwrap();
            assert_eq!(text.trim(), "zażółć", "{headers}");
        }
    }

    #[test]
    fn each_text_part_changes_and_files_stay() {
        let raw = [
            b"Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\n\
              Content-Type: text/html; charset=utf-8\r\n\r\n<p>"
                .as_slice(),
            WORD,
            b"</p>\r\n--b\r\nContent-Type: application/pdf; name=\"charset.pdf\"\r\n\r\n\
              %PDF\r\n--b--\r\n",
        ]
        .concat();
        let body = mime::parse_message(&with_charset(&raw, "windows-1250")).unwrap();
        assert!(body.html.unwrap().contains("zażółć"));
        assert_eq!(body.attachments.len(), 1);
        assert_eq!(body.attachments[0].filename.as_deref(), Some("charset.pdf"));
    }
}
