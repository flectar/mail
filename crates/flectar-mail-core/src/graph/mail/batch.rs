//! Requests that go out together ("Combine multiple HTTP requests using JSON
//! batching", Microsoft Graph documentation).

use super::{Mail, PREFER, PREFER_MINIMAL, Payload, invalid, only_this_failed, refused};
use crate::error::{CoreError, Result};
use crate::http_body;
use crate::net::retry_after;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

/// The most requests that go out together.
pub(crate) const BATCH_MOST: usize = 20;

/// A request that can go out with others.
pub(super) struct Request {
    method: Method,
    url: Url,
    /// What it changes of a message, if it does.
    change: Option<Value>,
}

impl Request {
    pub(super) fn new(method: Method, url: Url) -> Self {
        Self {
            method,
            url,
            change: None,
        }
    }

    pub(super) fn change(method: Method, url: Url, change: Value) -> Self {
        Self {
            method,
            url,
            change: Some(change),
        }
    }

    /// How a batch has it, as the one with this `id`.
    fn part(&self, id: usize) -> Value {
        let path = self.url.path();
        let mut url = path.strip_prefix("/v1.0").unwrap_or(path).to_owned();
        if let Some(query) = self.url.query() {
            url += "?";
            url += query;
        }
        // The headers of the batch don't count for what is in it.
        let mut part = json!({
            "id": id.to_string(),
            "method": self.method.as_str(),
            "url": url,
            "headers": {"Prefer": PREFER},
        });
        if let Some(change) = &self.change {
            part["headers"] = json!({
                "Prefer": PREFER_MINIMAL,
                "Content-Type": "application/json",
            });
            part["body"] = change.clone();
        }
        part
    }
}

/// What Graph answered to a request.
pub(crate) struct Answer {
    pub(super) status: StatusCode,
    pub(super) body: Value,
}

impl Answer {
    /// The body, if the request went through.
    pub(super) fn success(self) -> Result<Value> {
        if self.status.is_success() {
            Ok(self.body)
        } else {
            Err(refused(self.status))
        }
    }

    /// Whether nothing follows the changes in it.
    pub(crate) fn is_whole(&self) -> bool {
        self.body.get("@odata.nextLink").is_none()
    }
}

#[derive(Deserialize)]
struct Answers {
    responses: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    id: String,
    status: u16,
    #[serde(default)]
    headers: Value,
    #[serde(default)]
    body: Value,
}

impl Part {
    fn retry_after(&self) -> Option<std::time::Duration> {
        let headers = self.headers.as_object()?;
        let (_, wait) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Retry-After"))?;
        retry_after::parse(wait.as_str()?, chrono::Utc::now())
    }
}

impl Mail {
    /// Makes `requests`, at most [`BATCH_MOST`], in any order, and returns
    /// how each went, in theirs. One alone goes out as it is.
    pub(super) async fn together(&self, requests: Vec<Request>) -> Result<Vec<Result<Answer>>> {
        let asked = requests.len();
        if asked == 0 {
            return Ok(Vec::new());
        }
        let token = self.token().await?;
        let (method, url, body) = if asked == 1 {
            let Request {
                method,
                url,
                change,
            } = requests.into_iter().next().expect("one request");
            (method, url, change.map(Payload::Change))
        } else {
            let url = super::graph_resource_url(&["$batch"])?;
            let parts = requests.iter().enumerate();
            let parts = parts.map(|(id, request)| request.part(id));
            let batch = json!({"requests": parts.collect::<Vec<_>>()});
            (Method::POST, url, Some(Payload::Json(batch)))
        };
        let response = self.response(method, url, body, None).await?;
        let status = response.status();
        let limit = super::MAX_GRAPH_RESPONSE_BODY_BYTES;
        let body = http_body::bytes(response, limit, "Graph mail").await?;
        crate::sync::progress::moved();
        if asked == 1 {
            let body = serde_json::from_slice(&body).unwrap_or_default();
            return Ok(vec![Ok(Answer { status, body })]);
        }
        if status.is_server_error() {
            return Err(refused(status));
        }
        if status != StatusCode::OK {
            // It may be over one of them. The next try has fewer.
            return Err(CoreError::Exchange(format!(
                "Microsoft Graph request failed ({status})"
            )));
        }
        let Answers { responses } =
            serde_json::from_slice(&body).map_err(|_| invalid("batch response"))?;
        // Those that met a limit go again together, after the longest wait.
        let wait = responses.iter().filter_map(Part::retry_after).max();
        let mut answers = Vec::from_iter((0..asked).map(|_| Err(invalid("batch response"))));
        let mut rejected = false;
        for part in responses {
            let status = StatusCode::from_u16(part.status).map_err(|_| invalid("status"))?;
            let id = part.id.parse::<usize>().ok();
            let Some(answer) = id.and_then(|id| answers.get_mut(id)) else {
                return Err(invalid("batch response"));
            };
            *answer = if let Some(limit) = super::throttled(part.status, wait, "") {
                Err(limit)
            } else if status == StatusCode::UNAUTHORIZED {
                rejected = true;
                Err(CoreError::Exchange("Microsoft rejected the sign-in".into()))
            } else {
                Ok(Answer {
                    status,
                    body: part.body,
                })
            };
        }
        if rejected {
            // The next try gets a new one.
            self.tokens.invalidate_rejected(self.owner, &token).await;
        }
        Ok(answers)
    }

    /// Reads each of `urls`, in batches, and returns how each went. What a
    /// batch doesn't bring for another reason than its being gone, or a limit,
    /// is asked for alone.
    pub(super) async fn read_together(&self, urls: Vec<Url>) -> Result<Vec<Result<Value>>> {
        let mut values = Vec::with_capacity(urls.len());
        for batch in urls.chunks(BATCH_MOST) {
            let requests = batch
                .iter()
                .map(|url| Request::new(Method::GET, url.clone()));
            let answers = match batch.len() {
                1 => vec![Err(invalid("batch"))],
                _ => match self.together(requests.collect()).await {
                    Ok(answers) => answers,
                    Err(error) if only_this_failed(&error).is_some() => {
                        Vec::from_iter(batch.iter().map(|_| Err(invalid("batch"))))
                    }
                    Err(error) => return Err(error),
                },
            };
            let limited = answers
                .iter()
                .any(|answer| matches!(answer, Err(CoreError::RateLimited { .. })));
            for (url, answer) in batch.iter().zip(answers) {
                values.push(match answer {
                    Ok(answer)
                        if limited
                            || answer.status.is_success()
                            || answer.status == StatusCode::NOT_FOUND =>
                    {
                        answer.success()
                    }
                    Err(error) if limited => Err(error),
                    _ => match self.get(url.clone()).await {
                        Err(error) if only_this_failed(&error).is_none() => return Err(error),
                        value => value,
                    },
                });
            }
            if limited {
                break;
            }
        }
        Ok(values)
    }
}
