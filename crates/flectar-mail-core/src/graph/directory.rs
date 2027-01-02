//! Live lookups in the signed-in user's Microsoft 365 organization, or on the
//! LDAP server of an account that has none (directory_server.rs). Results
//! never enter the contact store, autocomplete history or device sync.
//! https://learn.microsoft.com/graph/api/user-list?view=graph-rest-1.0

mod photos;
#[cfg(test)]
mod tests;

use super::{graph_resource_url, send_error, throttled, transport};
use crate::{
    Core,
    carddav::vcard::usable_email,
    db::repo,
    error::{CoreError, Result},
    ldap,
    models::{AccountConfig, Provider},
    net::proxy::Owner,
    oauth::providers::MS_DIRECTORY_SCOPE,
};
use reqwest::StatusCode;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};
use url::Url;

/// A bounded suggestion list, never a download of the entire directory.
/// Also the maximum number of requests in a Graph JSON batch.
pub(crate) const LIMIT: usize = 20;
const MAX_PAGE: usize = 256 * 1024;

/// The opaque id is used only for the optional photo request.
pub struct Person {
    pub name: String,
    pub given: String,
    pub surname: String,
    pub email: String,
    pub job_title: String,
    pub department: String,
    id: Option<String>,
}

#[derive(PartialEq)]
struct OwnerIdentity {
    email: String,
    tenant: Option<String>,
}

impl From<AccountConfig> for OwnerIdentity {
    fn from(config: AccountConfig) -> Self {
        Self {
            email: config.email,
            tenant: config.settings.microsoft_tenant,
        }
    }
}

pub struct Matches {
    pub people: Vec<Person>,
    pub more: bool,
    account: i64,
    owner: OwnerIdentity,
}

#[derive(Deserialize)]
struct Page {
    value: Vec<User>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
}

impl From<ldap::Found> for Page {
    fn from(found: ldap::Found) -> Self {
        Self {
            value: found.people,
            // LDAP has no address for the rest.
            next: found.more.then(String::new),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct User {
    id: Option<String>,
    pub(crate) mail: Option<String>,
    pub(crate) display_name: Option<String>,
    pub(crate) given_name: Option<String>,
    pub(crate) surname: Option<String>,
    pub(crate) job_title: Option<String>,
    pub(crate) department: Option<String>,
}

fn unsafe_character(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn label(value: Option<String>) -> String {
    value
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|&c| !unsafe_character(c))
        .take(256)
        .collect()
}

impl Page {
    fn matches(self, account: i64, owner: OwnerIdentity) -> Matches {
        let more = self.next.is_some() || self.value.len() > LIMIT;
        let mut seen = HashSet::new();
        let people = self
            .value
            .into_iter()
            .take(LIMIT)
            .filter_map(|user| {
                // A UPN is a sign-in name, not necessarily a routable address.
                let email = user.mail?.trim().to_owned();
                if email.len() > 320
                    || !usable_email(&email)
                    || email.contains([',', ';', '<', '>', '"', '\\'])
                    || email.chars().any(unsafe_character)
                    || !seen.insert(email.to_lowercase())
                {
                    return None;
                }
                Some(Person {
                    name: label(user.display_name),
                    given: label(user.given_name),
                    surname: label(user.surname),
                    email,
                    job_title: label(user.job_title),
                    department: label(user.department),
                    id: user.id.filter(|s| {
                        !s.is_empty()
                            && s.len() <= 128
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    }),
                })
            })
            .collect();
        Matches {
            people,
            more,
            account,
            owner,
        }
    }
}

/// Never turn a blank or pasted list of recipients into a directory search.
pub fn searchable(text: &str) -> bool {
    let text = text.trim();
    text.len() <= 512
        && (2..=128).contains(&text.chars().count())
        && !text.contains([',', ';', '<', '>', '"'])
        && !text.contains(unsafe_character)
}

fn search_url(query: &str) -> Result<Url> {
    let mut url = graph_resource_url(&["users"])?;
    // Escape the OData literal first, then encode the whole parameter once.
    let prefix = query.trim().replace('\'', "''");
    let filter = ["displayName", "givenName", "surname", "mail"]
        .map(|field| format!("startswith({field},'{prefix}')"))
        .join(" or ");
    url.query_pairs_mut()
        .append_pair("$filter", &filter)
        // Graph may return null for attributes outside the basic grant.
        .append_pair(
            "$select",
            "id,displayName,givenName,surname,mail,jobTitle,department",
        )
        .append_pair("$top", &LIMIT.to_string());
    Ok(url)
}

#[derive(Default)]
pub(crate) struct Directory {
    // All windows on the same account share one Retry-After deadline.
    accounts: Mutex<HashMap<i64, Arc<Mutex<Gate>>>>,
}

#[derive(Default)]
struct Gate {
    backoff: Option<(Instant, Duration)>,
}

impl Gate {
    fn check(&self) -> Result<()> {
        if let Some((at, delay)) = self.backoff
            && let Some(left) = delay.checked_sub(at.elapsed())
            && let Some(error) = throttled(429, Some(left), "")
        {
            return Err(error);
        }
        Ok(())
    }

    fn pause(&mut self, delay: Option<Duration>) {
        self.backoff = Some((Instant::now(), delay.unwrap_or(Duration::from_secs(60))));
    }
}

impl Directory {
    async fn gate(&self, account: i64) -> tokio::sync::OwnedMutexGuard<Gate> {
        let gate = self
            .accounts
            .lock()
            .await
            .entry(account)
            .or_default()
            .clone();
        gate.lock_owned().await
    }
}

pub(crate) fn unavailable() -> CoreError {
    CoreError::Other("Company directory search is unavailable for this account".into())
}

fn invalid() -> CoreError {
    CoreError::Network("Microsoft Graph returned an invalid directory response".into())
}

fn eligible(conn: &rusqlite::Connection, account: i64) -> Result<AccountConfig> {
    repo::accounts::get_config(conn, account)?
        .filter(AccountConfig::can_search_company_directory)
        .ok_or_else(unavailable)
}

impl Core {
    /// Only this explicit action may ask for consent. Probe with no search
    /// text and only an id before recording the opt-in on this device.
    pub async fn set_company_directory(
        &self,
        account: i64,
        enabled: bool,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<()> {
        let owner = if enabled {
            let config = self.db.read(move |c| eligible(c, account)).await?;
            self.directory.gate(account).await.check()?;
            self.graph_token_with_consent(account, MS_DIRECTORY_SCOPE, open_url)
                .await?;
            let mut gate = self.directory.gate(account).await;
            let mut url = graph_resource_url(&["users"])?;
            url.query_pairs_mut()
                .append_pair("$top", "1")
                .append_pair("$select", "id");
            let data = self
                .directory_request(account, &mut gate, url, None)
                .await?;
            serde_json::from_slice::<Page>(&data).map_err(|_| invalid())?;
            Some(OwnerIdentity::from(config))
        } else {
            None
        };
        let _guard = self.directory.gate(account).await;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = eligible(&tx, account)?;
                if owner.is_some_and(|old| {
                    old.email != config.email
                        || (old.tenant.is_some() && old.tenant != config.settings.microsoft_tenant)
                }) {
                    return Err(unavailable());
                }
                config.settings.company_directory = enabled;
                repo::accounts::set_settings(&tx, account, &config.settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        if !enabled {
            self.tokens.forget_graph_directory(account).await;
        }
        Ok(())
    }

    async fn directory_owner(&self, account: i64) -> Result<OwnerIdentity> {
        self.directory_account(account).await.map(Into::into)
    }

    /// The account, while the search of its directory is on.
    async fn directory_account(&self, account: i64) -> Result<AccountConfig> {
        self.db
            .read(move |c| {
                repo::accounts::get_config(c, account)?
                    .filter(|config| {
                        config.settings.company_directory && config.can_have_company_directory()
                    })
                    .ok_or_else(unavailable)
            })
            .await
    }

    /// The caller debounces changes and discards results for obsolete inputs.
    pub async fn search_company_directory(&self, account: i64, query: &str) -> Result<Matches> {
        if !searchable(query) {
            return Err(unavailable());
        }
        let mut gate = self.directory.gate(account).await;
        let config = self.directory_account(account).await?;
        let page: Page = if config.can_use_directory_server() {
            self.search_directory_server(&config, query.trim())
                .await?
                .into()
        } else {
            let data = self
                .directory_request(account, &mut gate, search_url(query)?, None)
                .await?;
            serde_json::from_slice(&data).map_err(|_| invalid())?
        };
        let owner = OwnerIdentity::from(config);
        if self.directory_owner(account).await? != owner {
            return Err(unavailable());
        }
        Ok(page.matches(account, owner))
    }

    async fn directory_request(
        &self,
        account: i64,
        gate: &mut Gate,
        url: Url,
        batch: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        gate.check()?;
        for attempt in 0..=1 {
            let token = self
                .tokens
                .access_token_for_scope(account, Provider::Microsoft, MS_DIRECTORY_SCOPE)
                .await?;
            let (target, http) = transport(Owner::Account(account), url.clone(), &token)?;
            let request = match batch {
                Some(body) => http
                    .post(target)
                    .header("Content-Type", "application/json")
                    .body(body.to_vec()),
                None => http.get(target),
            };
            let response = request
                .bearer_auth(&token)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(send_error)?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                self.tokens.invalidate_rejected(account, &token).await;
                if attempt == 0 {
                    continue;
                }
                return Err(CoreError::NeedsReauth);
            }
            if status == StatusCode::FORBIDDEN {
                return Err(CoreError::Auth(
                    "Microsoft denied company directory access".into(),
                ));
            }
            let retry = crate::net::retry_after::of(response.headers());
            if let Some(error) = throttled(status.as_u16(), retry, "") {
                gate.pause(retry);
                return Err(error);
            }
            // URLs and error bodies can include private search text.
            if !status.is_success() {
                return Err(CoreError::Network(format!(
                    "Microsoft directory request failed (HTTP {})",
                    status.as_u16()
                )));
            }
            let max = if batch.is_some() {
                photos::MAX_BATCH
            } else {
                MAX_PAGE
            };
            let data = crate::http_body::bytes(response, max, "Microsoft directory").await?;
            return Ok(data);
        }
        Err(CoreError::NeedsReauth)
    }
}
