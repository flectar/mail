//! Graph v1.0 contacts. Only continuation URLs come from outside the client.
//! They must identify the same collection, even on the last page.
use super::{invalid, mapping};
use crate::error::{CoreError, Result};
use crate::graph::{
    MAX_GRAPH_RESPONSE_BODY_BYTES, graph_resource_url, resource_key, send_error, throttled,
    transport, validated_graph_url,
};
use crate::models::Provider;
use crate::net::proxy::Owner;
use crate::oauth::{providers::MS_CONTACTS_SCOPE, tokens::TokenProvider};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use url::Url;

// Bound the whole round as well as each response. Never reconcile a partial list.
const MAX_PAGES: usize = 2_000;
const MAX_RECORDS: usize = 100_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct Client<'a> {
    account: i64,
    tokens: &'a TokenProvider,
    token: String,
    remaining: usize,
    bytes: usize,
    records: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Collection<'a> {
    Folders,
    Contacts(Option<&'a str>),
}

impl Collection<'_> {
    pub fn url(self) -> Result<Url> {
        match self {
            Self::Folders => graph_resource_url(&["me", "contactFolders"]),
            Self::Contacts(None) => graph_resource_url(&["me", "contacts"]),
            Self::Contacts(Some(id)) => {
                graph_resource_url(&["me", "contactFolders", id, "contacts"])
            }
        }
    }

    fn initial(self) -> Result<Url> {
        let mut url = self.url()?;
        url.path_segments_mut().unwrap().push("delta");
        url.query_pairs_mut().append_pair(
            "$select",
            match self {
                Self::Folders => "id,displayName",
                Self::Contacts(_) => mapping::FIELDS,
            },
        );
        Ok(url)
    }

    pub(super) fn cursor(self, link: &str) -> Result<Url> {
        let url = validated_graph_url(link)?;
        let bad = || invalid("contacts delta URL");
        let path: Vec<_> = url
            .path()
            .strip_prefix("/v1.0/")
            .ok_or_else(bad)?
            .split('/')
            .collect();
        let parts = match path.as_slice() {
            [me, rest @ ..] if me.eq_ignore_ascii_case("me") => rest,
            // Graph canonicalizes /me to the user's directory ID.
            _ => {
                resource_key(&path, "users")
                    .filter(|(id, _)| !id.is_empty())
                    .ok_or_else(bad)?
                    .1
            }
        };
        let (rest, name) = match self {
            Self::Folders => (parts, "contactFolders"),
            Self::Contacts(None) => (parts, "contacts"),
            Self::Contacts(Some(id)) => {
                let (key, rest) = resource_key(parts, "contactFolders").ok_or_else(bad)?;
                if key != id {
                    return Err(bad());
                }
                (rest, "contacts")
            }
        };
        if !matches!(rest, [resource,op] if resource.eq_ignore_ascii_case(name)
            && (op.eq_ignore_ascii_case("delta") || op.eq_ignore_ascii_case("delta()")))
        {
            return Err(bad());
        }
        Ok(url)
    }
}

#[derive(Deserialize)]
struct Page {
    value: Vec<Value>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    delta: Option<String>,
}

pub(super) struct Changes {
    pub full: bool,
    pub cursor: String,
    pub items: BTreeMap<String, Option<Value>>,
}

pub(super) struct Reply {
    pub status: StatusCode,
    pub value: Value,
}

impl Reply {
    pub fn success(self) -> Result<Value> {
        if self.status.is_success() {
            Ok(self.value)
        } else {
            Err(refused(self.status))
        }
    }

    fn expired(&self) -> bool {
        self.status == StatusCode::GONE
            || (matches!(self.status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
                && self.value["error"]["code"].as_str().is_some_and(|code| {
                    code.eq_ignore_ascii_case("SyncStateNotFound")
                        || code.eq_ignore_ascii_case("ErrorInvalidSyncStateData")
                }))
    }
}

pub(super) fn refused(status: StatusCode) -> CoreError {
    CoreError::Network(format!(
        "Microsoft Graph contacts request failed (HTTP {})",
        status.as_u16()
    ))
}

pub(super) fn id_of(item: &Value) -> Result<&str> {
    item["id"]
        .as_str()
        .filter(|s| {
            !matches!(*s, "" | "." | "..") && s.len() <= 4096 && !s.contains(char::is_control)
        })
        .ok_or_else(|| invalid("contact or folder ID"))
}

impl<'a> Client<'a> {
    pub fn new(account: i64, tokens: &'a TokenProvider, token: String) -> Self {
        Self {
            account,
            tokens,
            token,
            remaining: MAX_PAGES,
            bytes: 0,
            records: 0,
        }
    }

    pub async fn request(
        &mut self,
        method: Method,
        url: Url,
        data: Option<&Value>,
        etag: Option<&str>,
    ) -> Result<Reply> {
        for attempt in 0..=1 {
            let (target, http) = transport(Owner::Account(self.account), url.clone(), &self.token)?;
            let mut request = http
                .request(method.clone(), target)
                .bearer_auth(&self.token)
                .header("Prefer", r#"IdType="ImmutableId", odata.maxpagesize=100"#);
            if let Some(tag) = etag {
                request = request.header(reqwest::header::IF_MATCH, tag);
            }
            if let Some(data) = data {
                request = request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(data.to_string());
            }
            let response = request.send().await.map_err(|error| {
                // A failed connection means no POST went out. A timeout once
                // connected is ambiguous and must keep the recovery marker.
                if method == Method::POST && error.is_timeout() && !error.is_connect() {
                    CoreError::Network("Outlook did not confirm the new contact in time".into())
                } else {
                    send_error(error)
                }
            })?;
            let status = response.status();
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                self.tokens
                    .invalidate_rejected(self.account, &self.token)
                    .await;
            }
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                self.token = self
                    .tokens
                    .access_token_for_scope(self.account, Provider::Microsoft, MS_CONTACTS_SCOPE)
                    .await?;
                continue;
            }
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                return Err(CoreError::NeedsReauth);
            }
            // No response excerpts in logs or settings. The body can include
            // personal notes and the request URL can include a delta token.
            if let Some(limit) = throttled(
                status.as_u16(),
                crate::net::retry_after::of(response.headers()),
                "",
            ) {
                return Err(limit);
            }
            let bytes =
                crate::http_body::bytes(response, MAX_GRAPH_RESPONSE_BODY_BYTES, "Graph contacts")
                    .await
                    .map_err(|error| {
                        if method == Method::POST && matches!(error, CoreError::Offline) {
                            CoreError::Network(
                                "Outlook did not finish confirming the contact".into(),
                            )
                        } else {
                            error
                        }
                    })?;
            self.bytes += bytes.len();
            if self.bytes > MAX_BYTES {
                return Err(invalid("contacts sync size"));
            }
            let value = if status == StatusCode::NO_CONTENT {
                Value::Null
            } else if status.is_success() {
                serde_json::from_slice(&bytes).map_err(|_| invalid("contacts response"))?
            } else {
                serde_json::from_slice(&bytes).unwrap_or_default()
            };
            return Ok(Reply { status, value });
        }
        Err(CoreError::NeedsReauth)
    }

    pub async fn probe(&mut self) -> Result<()> {
        let mut url = Collection::Contacts(None).url()?;
        url.query_pairs_mut()
            .append_pair("$top", "1")
            .append_pair("$select", "id");
        let value = self
            .request(Method::GET, url, None, None)
            .await?
            .success()?;
        value["value"]
            .as_array()
            .ok_or_else(|| invalid("contacts list"))?;
        Ok(())
    }

    /// A 410 invalidates the whole round, including any earlier pages.
    /// https://learn.microsoft.com/graph/api/contact-delta
    pub async fn delta(
        &mut self,
        collection: Collection<'_>,
        saved: Option<&str>,
    ) -> Result<Changes> {
        let mut full = saved.is_none();
        let mut url = match saved {
            Some(link) => collection.cursor(link)?,
            None => collection.initial()?,
        };
        let mut followed = HashSet::new();
        let mut items = BTreeMap::new();
        loop {
            if self.remaining == 0 || !followed.insert(url.clone()) {
                return Err(invalid("contacts pagination sequence"));
            }
            self.remaining -= 1;
            let response = self.request(Method::GET, url, None, None).await?;
            if !full && response.expired() {
                items.clear();
                followed.clear();
                full = true;
                url = collection.initial()?;
                continue;
            }
            let page: Page = serde_json::from_value(response.success()?)
                .map_err(|_| invalid("contacts page"))?;
            self.records += page.value.len();
            if self.records > MAX_RECORDS {
                return Err(invalid("contacts count"));
            }
            for item in page.value {
                let id = id_of(&item)?.to_owned();
                let change = match item.get("@removed") {
                    None => Some(item),
                    Some(Value::Object(_)) => None,
                    _ => return Err(invalid("contacts removal")),
                };
                items.insert(id, change);
            }
            match (page.next, page.delta) {
                (Some(next), None) => url = collection.cursor(&next)?,
                (None, Some(cursor)) => {
                    collection.cursor(&cursor)?;
                    return Ok(Changes {
                        full,
                        cursor,
                        items,
                    });
                }
                _ => return Err(invalid("contacts page cursor")),
            }
        }
    }

    pub async fn get(&mut self, url: &Url, id: &str) -> Result<Option<Value>> {
        let mut url = url.clone();
        url.query_pairs_mut()
            .append_pair("$select", mapping::FIELDS);
        let reply = self.request(Method::GET, url, None, None).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let value = reply.success()?;
        if id_of(&value)? != id {
            return Err(invalid("contact identity"));
        }
        if !mapping::complete(&value) {
            return Err(invalid("contact properties"));
        }
        Ok(Some(value))
    }
}
