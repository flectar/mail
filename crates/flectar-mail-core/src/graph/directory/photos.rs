//! Optional directory thumbnails, requested only for a visible result page.
//! Graph batches can return individual failures even with an HTTP 200.
//! https://learn.microsoft.com/graph/json-batching
use super::{Core, Gate, Matches, Result, graph_resource_url, invalid, unavailable};
use base64::{Engine, engine::general_purpose};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) const MAX_BATCH: usize = 2 * 1024 * 1024;
const MAX_PHOTO: usize = 128 * 1024;

impl Core {
    /// Returns (row, encoded image bytes) in arbitrary order. A missing or
    /// unreadable photo does not prevent showing the other people.
    pub async fn company_directory_photos(
        &self,
        results: &Matches,
    ) -> Result<Vec<(usize, Vec<u8>)>> {
        let requests: Vec<_> = results
            .people
            .iter()
            .take(super::LIMIT)
            .enumerate()
            .filter_map(|(index, person)| {
                let id = person.id.as_deref()?;
                Some(json!({
                    "id": index.to_string(),
                    "method": "GET",
                    "url": format!("/users/{id}/photos/48x48/$value")
                }))
            })
            .collect();
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let account = results.account;
        let mut gate = self.directory.gate(account).await;
        if self.directory_owner(account).await? != results.owner {
            return Err(unavailable());
        }
        let body = serde_json::to_vec(&json!({"requests":requests}))?;
        let data = self
            .directory_request(
                account,
                &mut gate,
                graph_resource_url(&["$batch"])?,
                Some(&body),
            )
            .await?;
        decode(&data, &mut gate, results)
    }
}

fn decode(data: &[u8], gate: &mut Gate, results: &Matches) -> Result<Vec<(usize, Vec<u8>)>> {
    let batch: Value = serde_json::from_slice(data).map_err(|_| invalid())?;
    let responses = batch["responses"].as_array().ok_or_else(invalid)?;
    let mut images = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut retry = None;
    for response in responses.iter().take(super::LIMIT) {
        let status = response["status"].as_u64();
        if matches!(status, Some(429 | 503 | 509)) {
            let wait = response["headers"]
                .as_object()
                .and_then(|h| {
                    h.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                })
                .and_then(|(_, v)| v.as_str())
                .and_then(|s| crate::net::retry_after::parse(s, chrono::Utc::now()))
                .unwrap_or(Duration::from_secs(60));
            retry = Some(wait.max(retry.unwrap_or_default()));
            continue;
        }
        let Some(index) = response["id"]
            .as_str()
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        if status != Some(200)
            || results
                .people
                .get(index)
                .and_then(|p| p.id.as_ref())
                .is_none()
            || !seen.insert(index)
        {
            continue;
        }
        let Some(base64) = response["body"]
            .as_str()
            .filter(|s| s.len() <= MAX_PHOTO * 4 / 3 + 4)
        else {
            continue;
        };
        // Graph may use either alphabet for binary batch responses.
        let encoded = base64.trim_end_matches('=');
        if let Ok(bytes) = general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(encoded))
            && !bytes.is_empty()
            && bytes.len() <= MAX_PHOTO
        {
            images.push((index, bytes));
        }
    }
    if retry.is_some() {
        gate.pause(retry);
    }
    Ok(images)
}
