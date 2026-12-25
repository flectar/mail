//! Optimistic writes to Graph. PATCH and DELETE are version-bound. POST
//! has no client-assigned id, so use a single named property with a random
//! value and reconcile an uncertain outcome before sending any more changes.
use super::{
    Sync,
    client::{Collection, id_of, refused},
    invalid, item_url, mapping,
    store::{self, Creation, Upload},
};
use crate::carddav::vcard;
use crate::db::repo::{carddav, carddav::PendingUpload};
use crate::error::{CoreError, Result};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use url::Url;

// One stable property definition per mailbox. Never allocate a named
// property per contact (Exchange has a finite named property quota).
const CREATE_KEY: &str =
    "String {61d9c892-09f4-4a80-8202-33120c7f55b1} Name FlectarContactCreation";

impl Sync<'_> {
    async fn save(
        &mut self,
        object: i64,
        revision: i64,
        mut value: Value,
        folder: Option<&str>,
    ) -> Result<()> {
        let id = id_of(&value)?.to_owned();
        if !mapping::complete(&value) {
            value = self
                .client
                .get(&item_url(folder, &id)?, &id)
                .await?
                .ok_or_else(|| invalid("saved contact"))?;
        }
        let remote = self.remote(&id, &value)?;
        self.write(move |conn, _| store::saved(conn, object, revision, &id, &remote))
            .await?;
        self.changed = true;
        Ok(())
    }

    pub(super) async fn recover(&mut self, creation: Creation) -> Result<()> {
        let mut url = Collection::Contacts(creation.folder.as_deref()).url()?;
        let marker = creation.marker.replace('\'', "''");
        let filter = format!(
            "singleValueExtendedProperties/any(ep: ep/id eq '{CREATE_KEY}' and ep/value eq '{marker}')"
        );
        url.query_pairs_mut()
            .append_pair("$filter", &filter)
            .append_pair("$top", "2")
            .append_pair("$select", mapping::FIELDS);
        let matches = self
            .client
            .request(Method::GET, url, None, None)
            .await?
            .success()?;
        let values = matches["value"]
            .as_array()
            .ok_or_else(|| invalid("contact creation lookup"))?;
        if let [value] = values.as_slice()
            && matches.get("@odata.nextLink").is_none()
        {
            return self
                .save(
                    creation.object,
                    creation.revision,
                    value.clone(),
                    creation.folder.as_deref(),
                )
                .await;
        }
        // A missing result cannot prove that the server didn't commit.
        // Leave the marker in place and keep syncing unrelated contacts.
        self.write(move |conn, _| store::uncertain(conn, creation.object))
            .await?;
        self.changed = true;
        Ok(())
    }

    async fn reject(&mut self, change: &PendingUpload, reason: Option<&'static str>) -> Result<()> {
        let (object, revision) = (change.id, change.revision);
        self.write(move |conn, _| store::rejected(conn, object, revision, reason))
            .await?;
        self.changed = true;
        Ok(())
    }

    async fn create(&mut self, upload: Upload, mut patch: Value) -> Result<()> {
        let url = Collection::Contacts(upload.folder.as_deref()).url()?;
        let change = upload.change;
        let marker = vcard::new_uid();
        patch["singleValueExtendedProperties"] = json!([{"id":CREATE_KEY,"value":marker}]);
        let create = Creation {
            object: change.id,
            revision: change.revision,
            marker,
            folder: upload.folder.clone(),
        };
        let session = self.session.clone();
        if !self
            .db
            .write_durable(move |tx| store::begin_create(tx, &session, &create))
            .await?
        {
            return Ok(());
        }
        let reply = match self
            .client
            .request(Method::POST, url, Some(&patch), None)
            .await
        {
            Ok(reply) => reply,
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::RateLimited {
                    kind: crate::error::LimitKind::Requests,
                    ..
                }
                | CoreError::Offline),
            ) => {
                self.reject(&change, None).await?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if reply.status.is_client_error() && reply.status != StatusCode::REQUEST_TIMEOUT {
            if matches!(
                reply.status,
                StatusCode::BAD_REQUEST
                    | StatusCode::UNPROCESSABLE_ENTITY
                    | StatusCode::PAYLOAD_TOO_LARGE
            ) {
                return self
                    .reject(
                        &change,
                        Some(
                            "Outlook could not save this contact. Review its fields and try again.",
                        ),
                    )
                    .await;
            }
            self.reject(&change, None).await?;
            return Err(refused(reply.status));
        }
        let value = reply.success()?;
        self.save(change.id, change.revision, value, upload.folder.as_deref())
            .await
    }

    async fn reconcile(&mut self, change: PendingUpload, value: Option<Value>) -> Result<()> {
        let remote = value.map(|v| self.remote(&change.href, &v)).transpose()?;
        self.write(move |conn, session| match remote {
            None => carddav::remove_remote(conn, change.addressbook_id, &change.href),
            Some(remote) => store::receive(
                conn,
                session.account,
                change.addressbook_id,
                &change.href,
                &remote,
            )
            .map(drop),
        })
        .await?;
        self.changed = true;
        Ok(())
    }

    async fn modify(
        &mut self,
        change: PendingUpload,
        folder: Option<&str>,
        url: Url,
        patch: Option<Value>,
    ) -> Result<()> {
        let method = if change.deleted {
            Method::DELETE
        } else {
            Method::PATCH
        };
        let reply = self
            .client
            .request(method, url.clone(), patch.as_ref(), change.etag.as_deref())
            .await?;
        match reply.status {
            StatusCode::NOT_FOUND => self.reconcile(change, None).await,
            StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED => {
                let latest = self.client.get(&url, &change.href).await?;
                self.reconcile(change, latest).await
            }
            StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::PAYLOAD_TOO_LARGE => {
                self.reject(
                    &change,
                    Some("Outlook refused this change. Review the contact and try again."),
                )
                .await
            }
            _ => {
                let value = reply.success()?;
                if change.deleted {
                    return self.reconcile(change, None).await;
                }
                if id_of(&value)? != change.href {
                    return Err(invalid("updated contact identity"));
                }
                self.save(change.id, change.revision, value, folder).await
            }
        }
    }

    pub(super) async fn upload(&mut self, upload: Upload) -> Result<()> {
        let change = &upload.change;
        if !change.remote_exists && change.deleted {
            let object = change.id;
            self.write(move |conn, _| carddav::forget_object(conn, object))
                .await?;
            self.changed = true;
            return Ok(());
        }
        // A preflight GET protects unsupported fields and avoids a stale
        // write even when a server fails to enforce If-Match.
        let mut target = None;
        let mut current = Value::Null;
        if change.remote_exists {
            let url = item_url(upload.folder.as_deref(), &change.href)?;
            let Some(value) = self.client.get(&url, &change.href).await? else {
                return self.reconcile(upload.change, None).await;
            };
            if change.etag.as_deref() != Some(&mapping::version(&value)?) {
                return self.reconcile(upload.change, Some(value)).await;
            }
            if change.deleted {
                return self
                    .modify(upload.change, upload.folder.as_deref(), url, None)
                    .await;
            }
            current = value;
            target = Some(url);
        }
        let document = change
            .document
            .as_deref()
            .ok_or_else(|| invalid("pending contact"))?;
        let record = vcard::parse(document)?;
        let patch = match mapping::patch(&record, &current, change.name_changes) {
            Ok(patch) => patch,
            Err(reason) => return self.reject(change, Some(reason)).await,
        };
        if let Some(url) = target {
            if patch == json!({}) {
                return self
                    .save(
                        change.id,
                        change.revision,
                        current,
                        upload.folder.as_deref(),
                    )
                    .await;
            }
            self.modify(upload.change, upload.folder.as_deref(), url, Some(patch))
                .await
        } else {
            self.create(upload, patch).await
        }
    }
}
