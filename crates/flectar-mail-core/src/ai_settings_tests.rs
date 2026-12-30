use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::translate::test_server::{ok, server};
use serde_json::json;
use std::sync::Arc;

async fn core(directory: &tempfile::TempDir) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
        .await
        .unwrap()
}

#[tokio::test]
async fn models_are_listed_with_the_typed_key_before_it_is_saved() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let (url, requests) =
        server(|_, _| ok(json!({ "data": [{ "id": "large" }, { "id": "small" }] }))).await;

    // Nothing saved yet: Settings can't save a server before a model is
    // chosen, so the key the user typed has to list them.
    let models = core
        .ai_list_models(url.clone(), " typed-key \n".into())
        .await
        .unwrap();
    assert_eq!(models, ["large", "small"]);

    // Without a typed key, the saved one goes.
    core.set_ai_key("saved-key".into()).await.unwrap();
    core.ai_list_models(url.clone(), String::new())
        .await
        .unwrap();
    // A typed key comes before the saved one.
    core.ai_list_models(url, "new-key".into()).await.unwrap();

    let requests = requests.lock().unwrap();
    let sent: Vec<_> = requests
        .iter()
        .map(|request| {
            assert_eq!(request.target, "/models");
            request.headers.get("authorization").cloned()
        })
        .collect();
    assert_eq!(
        sent,
        [
            Some("Bearer typed-key".to_owned()),
            Some("Bearer saved-key".to_owned()),
            Some("Bearer new-key".to_owned()),
        ]
    );
}

#[tokio::test]
async fn models_are_listed_without_a_key_when_none_is_typed_or_saved() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let (url, requests) = server(|_, _| ok(json!({ "data": [{ "id": "local" }] }))).await;

    let models = core.ai_list_models(url, "   ".into()).await.unwrap();

    assert_eq!(models, ["local"]);
    assert_eq!(
        requests.lock().unwrap()[0].headers.get("authorization"),
        None
    );
}
