use super::*;
use crate::translate::Slot;
use crate::translate::test_server::{Request, ok, server};
use std::sync::Arc;

fn pieces(texts: &[&str]) -> Vec<Piece> {
    texts
        .iter()
        .enumerate()
        .map(|(index, text)| Piece {
            text: (*text).to_owned(),
            tagged: text.contains('<'),
            slot: Slot::Run(index),
        })
        .collect()
}

impl Service {
    /// A translation nothing is there of yet.
    async fn translate(
        &self,
        pieces: &[Piece],
        target: &str,
        target_name: &str,
        context: &str,
    ) -> Result<Translated, TranslationError> {
        self.translate_rest(pieces, target, target_name, context, &Progress::default())
            .await
    }
}

#[test]
fn free_keys_go_to_the_free_api() {
    let Service::DeepL { base, .. } = Service::deepl("abc:fx".into()) else {
        unreachable!()
    };
    assert_eq!(base, "https://api-free.deepl.com");
    let Service::DeepL { base, .. } = Service::deepl("abc".into()) else {
        unreachable!()
    };
    assert_eq!(base, "https://api.deepl.com");
}

#[tokio::test]
async fn deepl_gets_the_key_in_its_header_the_subject_as_context_and_tags_as_xml() {
    let (origin, requests) = server(|_, request| {
        let texts = request.json()["text"].as_array().unwrap().clone();
        ok(json!({ "translations": texts.iter().map(|text| json!({
            "detected_source_language": "DE",
            "text": text.as_str().unwrap().to_uppercase(),
        })).collect::<Vec<_>>() }))
    })
    .await;
    let service = Service::DeepL {
        key: "secret".into(),
        base: origin,
    };
    let many: Vec<String> = (0..60).map(|n| format!("Satz <g1>{n}</g1>")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let out = service
        .translate(&pieces(&many), "en-GB", "English", "Rechnung")
        .await
        .unwrap();
    assert_eq!(out.texts[59], "SATZ <G1>59</G1>");
    assert_eq!(out.source.as_deref(), Some("de"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "50 texts a request at most");
    let first = &requests[0];
    assert_eq!(first.method, "POST");
    assert_eq!(first.target, "/v2/translate");
    assert_eq!(first.headers["authorization"], "DeepL-Auth-Key secret");
    let body = first.json();
    assert_eq!(body["text"].as_array().unwrap().len(), 50);
    assert_eq!(body["target_lang"], "en-GB");
    assert_eq!(body["tag_handling"], "xml");
    assert_eq!(body["tag_handling_version"], "v2");
    assert_eq!(body["context"], "Rechnung");
    assert!(body.get("source_lang").is_none());
}

#[tokio::test]
async fn deepl_errors_say_what_happened() {
    for (status, body, error) in [
        (
            403,
            json!({"message": "Forbidden"}),
            TranslationError::KeyRefused,
        ),
        (
            456,
            json!({"message": "Quota exceeded"}),
            TranslationError::QuotaUsed,
        ),
        (
            400,
            json!({"message": "Value for 'target_lang' not supported."}),
            TranslationError::Service("Value for 'target_lang' not supported.".into()),
        ),
        (
            400,
            json!({"error": {"message": "Bad request"}}),
            TranslationError::Service("Bad request".into()),
        ),
    ] {
        let (origin, _) = server(move |_, _| (status, Vec::new(), body.to_string())).await;
        let service = Service::DeepL {
            key: "k".into(),
            base: origin,
        };
        let got = service
            .translate(&pieces(&["Hallo"]), "en", "English", "")
            .await;
        assert_eq!(got.unwrap_err(), error);
    }
}

#[tokio::test]
async fn busy_services_are_asked_again() {
    let (origin, requests) = server(|n, _| match n {
        0 => (429, vec![("Retry-After", "0".to_owned())], "{}".to_owned()),
        1 => (503, vec![("Retry-After", "0".to_owned())], "{}".to_owned()),
        _ => ok(json!({ "translations": [{ "text": "Hello" }] })),
    })
    .await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    let out = service
        .translate(&pieces(&["Hallo"]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, ["Hello"]);
    assert_eq!(requests.lock().unwrap().len(), 3);

    let (origin, requests) =
        server(|_, _| (429, vec![("Retry-After", "0".to_owned())], "{}".to_owned())).await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    let got = service
        .translate(&pieces(&["Hallo"]), "en", "English", "")
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);
    assert_eq!(requests.lock().unwrap().len(), 1 + RETRIES as usize);
}

#[tokio::test]
async fn deepl_languages_come_from_the_v3_list_or_else_v2() {
    let (origin, _) = server(|_, request| {
        assert_eq!(request.target, "/v3/languages?resource=translate_text");
        ok(json!([
            { "lang": "de", "name": "German", "usable_as_source": true, "usable_as_target": true },
            { "lang": "en-GB", "name": "English (British)", "usable_as_target": true },
            { "lang": "xx", "name": "Source only", "usable_as_target": false },
        ]))
    })
    .await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    let targets = service.targets().await.unwrap();
    let codes: Vec<&str> = targets.iter().map(|target| target.code.as_str()).collect();
    assert_eq!(codes, ["de", "en-GB"]);

    let (origin, _) = server(|_, request| {
        if request.target.starts_with("/v3/") {
            (404, Vec::new(), "{}".to_owned())
        } else {
            ok(json!([{ "language": "PT-BR", "name": "Portuguese (Brazilian)" }]))
        }
    })
    .await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    assert_eq!(service.targets().await.unwrap()[0].code, "PT-BR");
}

#[tokio::test]
async fn libretranslate_gets_plain_text_with_the_key_in_the_body() {
    let (origin, requests) = server(|_, request| {
        if request.target == "/frontend/settings" {
            return ok(json!({ "charLimit": 30, "keyRequired": true }));
        }
        let q = request.json()["q"].as_array().unwrap().clone();
        ok(json!({
            "translatedText": q.iter().map(|text| text.as_str().unwrap().to_uppercase()).collect::<Vec<_>>(),
            "detectedLanguage": q.iter().map(|_| json!({"confidence": 90, "language": "fr"})).collect::<Vec<_>>(),
        }))
    })
    .await;
    let service = Service::LibreTranslate {
        url: origin,
        key: "abc".into(),
    };
    assert!(!service.keeps_tags());
    let long = "Une phrase assez longue. Et une deuxième phrase ici.";
    let out = service
        .translate(&pieces(&["Tom &amp; Jerry", long]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(
        out.texts,
        [
            "TOM &amp; JERRY",
            "UNE PHRASE ASSEZ LONGUE. ET UNE DEUXIÈME PHRASE ICI."
        ]
    );
    assert_eq!(out.source.as_deref(), Some("fr"));
    let requests = requests.lock().unwrap();
    let body = requests[1].json();
    assert_eq!(body["source"], "auto");
    assert_eq!(body["target"], "en");
    assert_eq!(body["format"], "text");
    assert_eq!(body["api_key"], "abc");
    assert_eq!(
        body["q"],
        json!([
            "Tom & Jerry",
            "Une phrase assez longue.",
            "Et une deuxième phrase ici."
        ])
    );
}

#[tokio::test]
async fn libretranslate_asking_for_a_key_is_a_refused_key() {
    let (origin, _) = server(|_, request| {
        if request.target == "/translate" {
            (
                400,
                Vec::new(),
                json!({"error": "Visit https://portal.libretranslate.com to get an API key"})
                    .to_string(),
            )
        } else {
            (404, Vec::new(), "{}".to_owned())
        }
    })
    .await;
    let service = Service::LibreTranslate {
        url: origin,
        key: String::new(),
    };
    let got = service
        .translate(&pieces(&["Bonjour"]), "en", "English", "")
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::KeyRefused);
}

#[tokio::test]
async fn a_model_gets_json_with_ids_and_its_missing_answers_are_asked_again() {
    let (origin, requests) = server(|n, request| {
        let body = request.json();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let texts = user["texts"].as_array().unwrap();
        // The first answer leaves out the second text, and thinks aloud first.
        let answer: Vec<Value> = texts
            .iter()
            .filter(|item| n > 0 || item["id"] != 2)
            .map(|item| json!({ "id": item["id"], "text": item["text"].as_str().unwrap().to_uppercase() }))
            .collect();
        let content = format!("<think>easy</think>{}", json!({ "texts": answer }));
        ok(json!({ "choices": [{ "message": { "content": content } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "small".into(),
        key: "token".into(),
    };
    let out = service
        .translate(
            &pieces(&["Hallo <g1>du</g1>", "Zwei", "Drei"]),
            "en",
            "English",
            "Betreff",
        )
        .await
        .unwrap();
    assert_eq!(out.texts, ["HALLO <G1>DU</G1>", "ZWEI", "DREI"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].target, "/chat/completions");
    assert_eq!(requests[0].headers["authorization"], "Bearer token");
    let first = requests[0].json();
    assert_eq!(first["model"], "small");
    assert_eq!(first["response_format"]["type"], "json_object");
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("into English")
    );
    let user: Value =
        serde_json::from_str(first["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(user["subject"], "Betreff");
    // Only the missing text is asked for again.
    let again: Value = serde_json::from_str(
        requests[1].json()["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again["texts"], json!([{ "id": 1, "text": "Zwei" }]));
}

#[tokio::test]
async fn a_model_server_without_json_mode_is_asked_without_it() {
    let (origin, requests) = server(|_, request| {
        let body = request.json();
        if body.get("response_format").is_some() {
            return (400, Vec::new(), json!({"error": {"message": "response_format is not supported"}}).to_string());
        }
        ok(json!({ "choices": [{ "message": { "content": "{\"texts\":[{\"id\":\"1\",\"text\":\"Hi\"}]}" } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "m".into(),
        key: String::new(),
    };
    let out = service
        .translate(&pieces(&["Hallo"]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, ["Hi"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].headers.contains_key("authorization"));
}

/// OpenAI's newer models refuse `max_tokens` and any temperature but their
/// own, one after the other. What they refused isn't sent again, not even
/// for the next message. Their limit has room for their hidden thoughts.
#[tokio::test]
async fn a_model_that_refuses_max_tokens_and_temperature_is_asked_without_them() {
    let (origin, requests) = server(|_, request| {
        let body = request.json();
        let refused = |message: &str| {
            let error = json!({ "error": { "message": message } });
            (400, Vec::new(), error.to_string())
        };
        if body.get("max_tokens").is_some() {
            return refused(
                "Unsupported parameter: 'max_tokens' is not supported with this model. \
                 Use 'max_completion_tokens' instead.",
            );
        }
        if body.get("temperature").is_some() {
            return refused(
                "Unsupported value: 'temperature' does not support 0 with this model. \
                 Only the default (1) value is supported.",
            );
        }
        ok(json!({ "choices": [{ "message": { "content": "{\"texts\":[{\"id\":1,\"text\":\"Hi\"}]}" } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "new".into(),
        key: "token".into(),
    };
    for text in ["Hallo", "Servus"] {
        let out = service
            .translate(&pieces(&[text]), "en", "English", "")
            .await
            .unwrap();
        assert_eq!(out.texts, ["Hi"]);
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let first = requests[0].json();
    assert_eq!(first["temperature"], 0);
    assert_eq!(first["max_tokens"], 1024);
    assert!(first.get("max_completion_tokens").is_none());
    for request in &requests[2..] {
        let body = request.json();
        // The same room for the answer, and more for the hidden reasoning.
        assert_eq!(body["max_completion_tokens"], 1024 + 25_000);
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("temperature").is_none());
        // JSON mode stays on.
        assert_eq!(body["response_format"]["type"], "json_object");
    }
}

/// A stand-in for a model server that takes no request with a field that
/// `refused` names, and says so as OpenAI does.
async fn picky(
    refused: impl Fn(usize) -> &'static [(&'static str, &'static str)] + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    server(move |n, request| {
        let body = request.json();
        let name = refused(n).iter().find(|(name, _)| body.get(name).is_some());
        if let Some((name, message)) = name {
            let error = json!({ "message": message, "type": "invalid_request_error", "param": name });
            return (400, Vec::new(), json!({ "error": error }).to_string());
        }
        ok(json!({ "choices": [{ "message": { "content": "{\"texts\":[{\"id\":1,\"text\":\"Hi\"}]}" } }] }))
    })
    .await
}

const NO_MAX_TOKENS: (&str, &str) = ("max_tokens", "Use 'max_completion_tokens' instead.");
const NO_COMPLETION_TOKENS: (&str, &str) = ("max_completion_tokens", "Unknown field.");
const NO_TEMPERATURE: (&str, &str) = ("temperature", "Only the default (1) is supported.");
const NO_JSON_MODE: (&str, &str) = ("response_format", "Not supported.");

fn model(url: &str, model: &str) -> Service {
    Service::Model {
        url: url.to_owned(),
        model: model.to_owned(),
        key: String::new(),
    }
}

async fn hello(service: &Service) -> Result<Vec<String>, TranslationError> {
    let pieces = pieces(&["Hallo"]);
    let translated = service.translate(&pieces, "en", "English", "").await?;
    Ok(translated.texts)
}

/// Mistral's server, for one, refuses fields it doesn't know.
#[tokio::test]
async fn a_server_that_only_knows_max_tokens_is_asked_once() {
    let (origin, requests) = picky(|_| &[NO_COMPLETION_TOKENS]).await;
    assert_eq!(hello(&model(&origin, "old")).await.unwrap(), ["Hi"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].json()["max_tokens"], 1024);
    assert_eq!(requests[0].json()["temperature"], 0);
}

#[tokio::test]
async fn a_model_that_also_refuses_json_mode_is_asked_without_all_three() {
    let (origin, requests) = picky(|_| &[NO_TEMPERATURE, NO_JSON_MODE, NO_MAX_TOKENS]).await;
    assert_eq!(hello(&model(&origin, "three")).await.unwrap(), ["Hi"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let last = requests[3].json();
    assert!(last.get("temperature").is_none());
    assert!(last.get("response_format").is_none());
    assert!(last.get("max_tokens").is_none());
}

/// An error that names everything there is, whatever it is asked.
#[tokio::test]
async fn a_model_that_refuses_every_request_is_asked_five_times() {
    let message = "No response_format, max_completion_tokens or temperature will do.";
    let (origin, requests) = server(move |_, _| {
        let error = json!({ "error": { "message": message } });
        (400, Vec::new(), error.to_string())
    })
    .await;
    let got = hello(&model(&origin, "never")).await;
    assert_eq!(got.unwrap_err(), TranslationError::Service(message.into()));
    assert_eq!(requests.lock().unwrap().len(), 5);
}

/// A server whose largest limit has no room for hidden thoughts gets the limit
/// of the answer alone, the next time at once.
#[tokio::test]
async fn a_server_with_a_lower_limit_is_asked_without_the_room() {
    let (origin, requests) = server(|_, request| {
        let body = request.json();
        let limit = body["max_completion_tokens"].as_u64();
        let message = match limit {
            None => "Use 'max_completion_tokens' instead.",
            Some(16_385..) => "max_completion_tokens is too large. At most 16384 are supported.",
            Some(_) => {
                return ok(json!({ "choices": [{ "message": { "content": "{\"texts\":[{\"id\":1,\"text\":\"Hi\"}]}" } }] }));
            }
        };
        let error = json!({ "error": { "message": message } });
        (400, Vec::new(), error.to_string())
    })
    .await;
    let service = model(&origin, "low");
    for _ in 0..2 {
        assert_eq!(hello(&service).await.unwrap(), ["Hi"]);
    }
    let requests = requests.lock().unwrap();
    let limits: Vec<Value> = requests
        .iter()
        .map(|request| request.json()["max_completion_tokens"].clone())
        .collect();
    assert_eq!(json!(limits), json!([null, 26_024, 1024, 1024]));
    assert_eq!(requests[3].json()["temperature"], 0);
}

/// What one model refuses says nothing about the others of its server.
#[tokio::test]
async fn another_model_of_the_server_is_asked_the_usual_way() {
    let (origin, requests) = picky(|n| if n < 2 { &[NO_MAX_TOKENS] } else { &[] }).await;
    for name in ["thinks", "answers"] {
        assert_eq!(hello(&model(&origin, name)).await.unwrap(), ["Hi"]);
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].json()["max_tokens"], 1024);
}

/// A server may put another model behind a name. The one try that fails
/// then doesn't make the next ones fail too.
#[tokio::test]
async fn what_a_model_refused_is_forgotten_once_it_refuses_the_rest() {
    let (origin, requests) = picky(|n| match n {
        0 | 1 => &[NO_MAX_TOKENS],
        _ => &[NO_COMPLETION_TOKENS],
    })
    .await;
    let service = model(&origin, "alias");
    assert_eq!(hello(&service).await.unwrap(), ["Hi"]);
    let refused = TranslationError::Service("Unknown field.".into());
    assert_eq!(hello(&service).await.unwrap_err(), refused);
    assert_eq!(hello(&service).await.unwrap(), ["Hi"]);
    assert_eq!(requests.lock().unwrap().len(), 5);
}

/// A server that refuses the limit under either name isn't asked for ever.
#[tokio::test]
async fn a_model_that_refuses_both_token_limits_is_asked_three_times() {
    let message = "'max_tokens' or 'max_completion_tokens' is too large";
    let (origin, requests) = server(move |_, _| {
        let error = json!({ "error": { "message": message } });
        (400, Vec::new(), error.to_string())
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "m".into(),
        key: String::new(),
    };
    let got = service
        .translate(&pieces(&["Hallo"]), "en", "English", "")
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::Service(message.into()));
    assert_eq!(requests.lock().unwrap().len(), 3);
}

/// Missing pieces are retried in halves instead of the same batch again,
/// so a model that answers only two entries per request still makes
/// progress in a bounded number of requests.
#[tokio::test]
async fn missing_pieces_are_tried_again_in_halves() {
    let (origin, requests) = server(|_, request| {
        let body = request.json();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let texts = user["texts"].as_array().unwrap();
        // Always answer only the first two ids asked for.
        let answer: Vec<Value> = texts
            .iter()
            .take(2)
            .map(|item| json!({ "id": item["id"], "text": item["text"].as_str().unwrap().to_uppercase() }))
            .collect();
        ok(json!({ "choices": [{ "message": { "content": json!({ "texts": answer }).to_string() } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "small".into(),
        key: String::new(),
    };
    let words = [
        "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight",
    ];
    let out = service
        .translate(&pieces(&words), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(
        out.texts,
        [
            "ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN", "EIGHT"
        ]
    );
    // 8 at once, then 4, 2, 1: at most seven requests for eight pieces
    // (the exact split order is a stack, but no request repeats a whole
    // group that just came back short).
    let requests = requests.lock().unwrap();
    let sizes: Vec<usize> = requests
        .iter()
        .map(|request| {
            let user: Value =
                serde_json::from_str(request.json()["messages"][1]["content"].as_str().unwrap())
                    .unwrap();
            user["texts"].as_array().unwrap().len()
        })
        .collect();
    assert_eq!(sizes[0], 8);
    assert!(sizes.iter().skip(1).all(|&n| n <= 4), "{sizes:?}");
    assert!(requests.len() <= 8, "{sizes:?}");
}

/// A model that closes the texts array after the first entry, as
/// IndexTranslate-2B on index-translate.bilibili.com does in JSON mode, but
/// writes every entry when asked without response_format. The answers it
/// gives are valid JSON only because the remaining entries become top-level
/// keys; those entries still have to count.
#[tokio::test]
async fn a_model_that_puts_entries_outside_the_array_is_read_without_json_mode() {
    let (origin, requests) = server(|_, request| {
        let body = request.json();
        let json_mode = body.get("response_format").is_some();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let upper = |item: &Value| {
            json!({ "id": item["id"], "text": item["text"].as_str().unwrap().to_uppercase() })
        };
        let texts = user["texts"].as_array().unwrap();
        let content = if json_mode {
            // {"texts":[one],"id":2,"text":"TWO"}
            let answer = upper(&texts[0]);
            format!(
                "{{\"texts\":[{}],\"id\":{},\"text\":\"{}\"}}",
                answer,
                texts[1]["id"],
                texts[1]["text"].as_str().unwrap().to_uppercase()
            )
        } else {
            // {"texts":[one]},{"id":2,"text":"TWO"}]}: an extra brace per entry.
            let entries: Vec<String> = texts.iter().map(|item| upper(item).to_string()).collect();
            format!("{{\"texts\":[{}]}}", entries.join("},"))
        };
        ok(json!({ "choices": [{ "message": { "content": content } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "Index-Translate-2B".into(),
        key: String::new(),
    };
    let out = service
        .translate(
            &pieces(&["Hallo", "Zwei", "Drei", "Vier"]),
            "en",
            "English",
            "",
        )
        .await
        .unwrap();
    assert_eq!(out.texts, ["HALLO", "ZWEI", "DREI", "VIER"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one answer in JSON mode and one without");
    let first = requests[0].json();
    assert_eq!(first["response_format"]["type"], "json_object");
    let second = requests[1].json();
    assert!(second.get("response_format").is_none());
    // Only for the two texts the first answer lacks.
    let again: Value =
        serde_json::from_str(second["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        again["texts"],
        json!([{ "id": 1, "text": "Drei" }, { "id": 2, "text": "Vier" }])
    );
}

fn small_model(url: String) -> Service {
    Service::Model {
        url,
        model: "small".into(),
        key: String::new(),
    }
}

/// An answer to a model request, with this content.
fn says(content: &str) -> crate::translate::test_server::Answer {
    ok(json!({ "choices": [{ "message": { "content": content } }] }))
}

/// The proper answer to a model request, in upper case.
fn shouted(asked: &[(u64, String)]) -> Value {
    let texts: Vec<Value> = asked
        .iter()
        .map(|(id, text)| json!({ "id": id, "text": text.to_uppercase() }))
        .collect();
    json!({ "texts": texts })
}

/// Lets `progress` look as it will after `minutes`.
fn later(progress: &Progress, minutes: u64) {
    progress.so_far().since -= Duration::from_secs(minutes * 60);
}

/// 100 texts, which go to a model in three requests.
fn hundred() -> Vec<Piece> {
    let texts: Vec<String> = (0..100).map(|n| format!("Satz {n}")).collect();
    pieces(&texts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// A server that has every entry in the wrong place still sent them all.
#[tokio::test]
async fn a_damaged_answer_with_every_entry_is_not_paid_for_again() {
    let (origin, requests) = server(|_, request| {
        // {"texts":[]} and then every entry after it.
        let entries = shouted(&model_answers(request))["texts"].to_string();
        says(&format!("{{\"texts\":[]}} {entries}"))
    })
    .await;
    let out = small_model(origin)
        .translate(&hundred(), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts[99], "SATZ 99");
    let requests = requests.lock().unwrap();
    // Three requests for the message, and only the first in JSON mode: the
    // rest of the message doesn't take the same detour.
    let json_mode: Vec<bool> = requests
        .iter()
        .map(|request| request.json().get("response_format").is_some())
        .collect();
    assert_eq!(json_mode, [true, false, false]);
}

/// Every answer takes four minutes here and brings something, so the message
/// is translated however long it takes in all.
#[tokio::test]
async fn a_slow_model_that_gets_on_may_take_its_time() {
    let progress = std::sync::Arc::new(Progress::default());
    let clock = std::sync::Arc::clone(&progress);
    let (origin, requests) = server(move |_, request| {
        later(&clock, 4);
        let asked = model_answers(request);
        let half = &asked[..asked.len().div_ceil(2)];
        says(&shouted(half).to_string())
    })
    .await;
    let out = small_model(origin)
        .translate_rest(&hundred(), "en", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    assert!(requests.lock().unwrap().len() > 20);
}

/// A model that writes nothing useful is left alone after a while, and the
/// next try asks only for what it didn't get to.
#[tokio::test]
async fn a_model_that_gets_nowhere_is_left_alone_and_what_it_did_is_kept() {
    let progress = std::sync::Arc::new(Progress::default());
    let clock = std::sync::Arc::clone(&progress);
    let works = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let works_now = std::sync::Arc::clone(&works);
    let (origin, requests) = server(move |n, request| {
        later(&clock, 4);
        if n == 0 || works_now.load(std::sync::atomic::Ordering::Relaxed) {
            says(&shouted(&model_answers(request)).to_string())
        } else {
            says("I cannot translate this.")
        }
    })
    .await;
    let service = small_model(origin);
    let got = service
        .translate_rest(&hundred(), "en", "English", "", &progress)
        .await
        .unwrap();
    // What is there shows, and the rest is known to be missing.
    assert_eq!(got.texts[39], "SATZ 39");
    assert_eq!(got.texts[40], "");
    assert_eq!(
        got.left_out.iter().filter(|left_out| **left_out).count(),
        60
    );
    // One that brought 40 texts, and two that brought nothing in 8 minutes.
    assert_eq!(requests.lock().unwrap().len(), 3);

    works.store(true, std::sync::atomic::Ordering::Relaxed);
    progress.begin();
    let out = service
        .translate_rest(&hundred(), "en", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    let requests = requests.lock().unwrap();
    let again: Vec<String> = requests[3..]
        .iter()
        .flat_map(model_answers)
        .map(|(_, text)| text)
        .collect();
    let rest: Vec<String> = (40..100).map(|n| format!("Satz {n}")).collect();
    assert_eq!(again, rest);
}

/// Nothing at all came: there is nothing to show.
#[tokio::test]
async fn a_model_that_brings_nothing_is_busy() {
    let progress = std::sync::Arc::new(Progress::default());
    let clock = std::sync::Arc::clone(&progress);
    let (origin, _) = server(move |_, _| {
        later(&clock, 4);
        says("I cannot translate this.")
    })
    .await;
    let got = small_model(origin)
        .translate_rest(&hundred(), "en", "English", "", &progress)
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);
}

/// An empty translation is none: it is asked for again.
#[tokio::test]
async fn an_empty_translation_is_asked_for_again() {
    let (origin, requests) = server(|n, request| {
        let mut answer = shouted(&model_answers(request));
        if n == 0 {
            answer["texts"][1]["text"] = json!("");
        }
        says(&answer.to_string())
    })
    .await;
    let out = small_model(origin)
        .translate(&pieces(&["Hallo", "Zwei"]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, ["HALLO", "ZWEI"]);
    assert_eq!(requests.lock().unwrap().len(), 2);
}

/// It answers the connection but not in time: it is there, only too slow.
#[tokio::test]
async fn a_service_that_does_not_answer_in_time_is_busy() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let short = Duration::from_millis(50);
    let got = send(url::Url::parse(&url).unwrap(), Auth::None, None, short).await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);

    // Nobody listens there.
    let (port, _port_in_use) = crate::net::closed_loopback_port();
    let url = format!("http://127.0.0.1:{port}/");
    let long = Duration::from_secs(30);
    let got = send(url::Url::parse(&url).unwrap(), Auth::None, None, long).await;
    assert_eq!(got.unwrap_err(), TranslationError::Unreachable);
}

/// Asked again sooner than it said, it would only say so again.
#[tokio::test]
async fn a_service_that_asks_for_a_long_wait_is_busy_at_once() {
    for wait in ["31", "Fri, 31 Dec 2100 23:59:59 GMT"] {
        let (origin, requests) =
            server(move |_, _| (503, vec![("Retry-After", wait.to_owned())], "{}".to_owned()))
                .await;
        let service = Service::DeepL {
            key: "k".into(),
            base: origin,
        };
        let got = service
            .translate(&pieces(&["Hallo"]), "en", "English", "")
            .await;
        assert_eq!(got.unwrap_err(), TranslationError::TooMany, "{wait}");
        assert_eq!(requests.lock().unwrap().len(), 1, "{wait}");
    }
}

/// A gateway gave up on the model, which may have done the work: it isn't
/// asked for the same again, and on the next try for less at once.
#[tokio::test]
async fn a_model_too_slow_for_its_gateway_gets_smaller_requests() {
    let (origin, requests) = server(|n, request| {
        if n == 0 {
            return (504, Vec::new(), "{}".to_owned());
        }
        says(&shouted(&model_answers(request)).to_string())
    })
    .await;
    let service = small_model(origin);
    let texts: Vec<String> = (0..10)
        .map(|n| format!("Satz {n} {}", "x".repeat(280)))
        .collect();
    let texts = pieces(&texts.iter().map(String::as_str).collect::<Vec<_>>());
    let progress = Progress::default();
    let got = service
        .translate_rest(&texts, "en", "English", "", &progress)
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);
    assert_eq!(requests.lock().unwrap().len(), 1);
    let out = service
        .translate_rest(&texts, "en", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    let sizes: Vec<usize> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| model_answers(request).len())
        .collect();
    assert_eq!(sizes, [10, 5, 5]);
}

/// Whether each request asked for JSON mode, and for how many texts.
fn asked_for(requests: &Mutex<Vec<crate::translate::test_server::Request>>) -> Vec<(bool, usize)> {
    let requests = requests.lock().unwrap();
    let asked = requests.iter().map(|request| {
        let json_mode = request.json().get("response_format").is_some();
        (json_mode, model_answers(request).len())
    });
    asked.collect()
}

/// `count` texts of 100 bytes.
fn hundred_bytes_each(count: usize) -> Vec<Piece> {
    let texts: Vec<String> = (0..count).map(|n| format!("Satz {n:095}")).collect();
    pieces(&texts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The last texts of a message never come in JSON mode, though they are few.
/// Without it they come at once, and what is left goes the same way.
#[tokio::test]
async fn a_small_request_stuck_in_json_mode_is_asked_again_without_it() {
    let (origin, requests) = server(|_, request| {
        if request.json().get("response_format").is_some() {
            return (504, Vec::new(), "{}".to_owned());
        }
        says(&shouted(&model_answers(request)).to_string())
    })
    .await;
    let service = small_model(origin);
    let progress = Progress::default();
    let few = hundred_bytes_each(MODEL_BYTES_SMALL / 100);
    let out = service
        .translate_rest(&few, "en", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    assert_eq!(asked_for(&requests), [(true, 7), (false, 7)]);
    let more = hundred_bytes_each(50);
    let out = service
        .translate_rest(&more, "en", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    // As large as before, since the size wasn't what held it up.
    assert_eq!(
        asked_for(&requests)[2..],
        [(false, MODEL_BYTES / 100), (false, 13)]
    );
}

/// The model is slow and not stuck. It is asked twice in the first try, and
/// from then on once.
#[tokio::test]
async fn a_small_request_too_slow_without_json_mode_too_ends_the_try() {
    let (origin, requests) = server(|_, _| (524, Vec::new(), "{}".to_owned())).await;
    let service = small_model(origin);
    let progress = Progress::default();
    let few = hundred_bytes_each(5);
    for tries in 1..=2 {
        let got = service
            .translate_rest(&few, "en", "English", "", &progress)
            .await;
        assert_eq!(got.unwrap_err(), TranslationError::TooMany);
        assert_eq!(requests.lock().unwrap().len(), 1 + tries);
        assert_eq!(progress.so_far().model_bytes, MODEL_BYTES >> tries);
    }
    assert_eq!(asked_for(&requests), [(true, 5), (false, 5), (false, 5)]);
}

/// A gateway may wait so long that the try is over when it gives up.
#[tokio::test]
async fn a_small_request_that_used_up_the_time_is_not_asked_again() {
    let progress = std::sync::Arc::new(Progress::default());
    let clock = std::sync::Arc::clone(&progress);
    let (origin, requests) = server(move |_, _| {
        clock.wait_out();
        (504, Vec::new(), "{}".to_owned())
    })
    .await;
    let got = small_model(origin)
        .translate_rest(&hundred_bytes_each(5), "en", "English", "", &progress)
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);
    assert_eq!(asked_for(&requests), [(true, 5)]);
}

/// The model may still be busy with a large request.
#[tokio::test]
async fn a_large_request_that_took_too_long_is_not_asked_twice() {
    let (origin, requests) = server(|_, _| (504, Vec::new(), "{}".to_owned())).await;
    let service = small_model(origin);
    let many = hundred_bytes_each(MODEL_BYTES_SMALL / 100 + 1);
    let got = service.translate(&many, "en", "English", "").await;
    assert_eq!(got.unwrap_err(), TranslationError::TooMany);
    assert_eq!(asked_for(&requests), [(true, 8)]);
}

/// A paragraph that came whole isn't cut for the smaller requests after it,
/// which would ask for all of it again.
#[tokio::test]
async fn a_paragraph_translated_before_a_slow_request_is_not_asked_for_again() {
    let (origin, requests) = server(|n, request| {
        if n == 1 {
            return (524, Vec::new(), "{}".to_owned());
        }
        says(&shouted(&model_answers(request)).to_string())
    })
    .await;
    let service = small_model(origin);
    let first = "Ein Satz steht hier. ".repeat(95);
    let second = "Noch ein Satz. ".repeat(80);
    let (first, second) = (first.trim(), second.trim());
    assert!(first.len() > MODEL_BYTES / 2 && first.len() + second.len() > MODEL_BYTES);
    let texts = pieces(&[first, second]);
    let progress = Progress::default();
    let translate = || service.translate_rest(&texts, "en", "English", "", &progress);
    assert_eq!(translate().await.unwrap_err(), TranslationError::TooMany);
    let out = translate().await.unwrap();
    assert_eq!(out.texts, [first.to_uppercase(), second.to_uppercase()]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(model_answers(&requests[2]), [(1, second.to_owned())]);
}

/// Two readers may translate the same message at once.
#[tokio::test]
async fn two_translations_of_the_same_ask_for_each_text_once() {
    let (origin, requests) =
        server(|_, request| says(&shouted(&model_answers(request)).to_string())).await;
    let service = small_model(origin);
    let (texts, progress) = (hundred(), Progress::default());
    let translate = || service.translate_rest(&texts, "en", "English", "", &progress);
    let (one, other) = tokio::join!(translate(), translate());
    assert_eq!(one.unwrap().texts, other.unwrap().texts);
    assert_eq!(requests.lock().unwrap().len(), 3);
}

/// DeepL bills every text it is sent.
#[tokio::test]
async fn deepl_is_asked_only_for_the_rest_after_an_error() {
    let (origin, requests) = server(|n, request| {
        if n == 1 {
            return (456, Vec::new(), "{}".to_owned());
        }
        let texts = request.json()["text"].as_array().unwrap().clone();
        // Most of the rest alone would be Dutch.
        let language = |at: usize| if n == 0 || at >= 30 { "DE" } else { "NL" };
        let texts = texts.iter().enumerate().map(|(at, text)| {
            json!({
                "detected_source_language": language(at),
                "text": text.as_str().unwrap().to_uppercase(),
            })
        });
        ok(json!({ "translations": texts.collect::<Vec<_>>() }))
    })
    .await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    let progress = Progress::default();
    let got = service
        .translate_rest(&hundred(), "en-GB", "English", "", &progress)
        .await;
    assert_eq!(got.unwrap_err(), TranslationError::QuotaUsed);
    let out = service
        .translate_rest(&hundred(), "en-GB", "English", "", &progress)
        .await
        .unwrap();
    assert!(out.texts.iter().all(|text| text.starts_with("SATZ")));
    assert_eq!(out.source.as_deref(), Some("de"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].json()["text"][0], "Satz 50");
}

#[test]
fn model_answers_are_found_inside_or_outside_the_array() {
    let inside = r#"{"texts":[{"id":1,"text":"Hallo"},{"id":2,"text":"Zwei"}]}"#;
    assert_eq!(
        answer_entries(inside, 2),
        [(1, "Hallo".to_owned()), (2, "Zwei".to_owned())]
    );
    // The array closes after one item and the next item is at the top. Such
    // an answer is valid JSON, so the usual parse finds only the first.
    let outside = r#"{"texts":[{"id":1,"text":"Hallo"}],"id":2,"text":"Zwei \u00e9"}"#;
    assert_eq!(
        answer_entries(outside, 2),
        [(1, "Hallo".to_owned()), (2, "Zwei é".to_owned())]
    );
    // An extra brace after every entry makes the answer invalid JSON.
    let braces = r#"{"texts":[{"id":1,"text":"Hallo"}},{"id":2,"text":"Zwei \"zwei\""}]}"#;
    assert_eq!(
        answer_entries(braces, 2),
        [(1, "Hallo".to_owned()), (2, "Zwei \"zwei\"".to_owned())]
    );
    // An escaped quote or backslash before the closing quote, and braces or
    // an id/text pair told inside the translation, stay part of that text.
    let tricky = r#"{"texts":[{"id":1,"text":"Use {\"id\": 2, \"text\": \"Ha\"} \\ ok"}]}"#;
    assert_eq!(
        answer_entries(tricky, 2),
        [(1, "Use {\"id\": 2, \"text\": \"Ha\"} \\ ok".to_owned())]
    );
    // An entry written twice counts once, and stray JSON outside the answer
    // is left out; entries in a different order keep their ids.
    let mixed = r#"{"texts":[{"id":2,"text":"Zwei"}]} {"id":1,"text":"Hallo"} {"id":2,"text":"Zwei"} {"id":"x","text":"No"} {"text":"x","id":1}"#;
    assert_eq!(
        answer_entries(mixed, 2),
        [(2, "Zwei".to_owned()), (1, "Hallo".to_owned())]
    );
    assert!(answer_entries("I cannot translate this.", 2).is_empty());
}

/// A text cut short without a word is worse than one that is asked for
/// again.
#[test]
fn a_model_text_counts_only_when_it_is_whole() {
    let two = (2, "Zwei".to_owned());
    let second = r#"{"id":2,"text":"Zwei"}]}"#;
    for (first, why) in [
        (
            r#"{"id":1,"text":"Klick auf "Bezahlen" bis Freitag."}"#,
            "quotes that aren't escaped",
        ),
        (r#"{"id":1,"text":"Taste "}" drücken"}"#, "a quoted brace"),
        (
            r#"{"id":1,"text":"Taste "} drücken"}"#,
            "a quote before a brace",
        ),
        (r#"{"id":1,"text":"Ein 27" Monitor"}"#, "an inch mark"),
        (r#"{"id":1,"text":"Falsch \d"}"#, "an unknown escape"),
    ] {
        let answer = format!("{{\"texts\":[{first},{second}");
        assert_eq!(
            answer_entries(&answer, 2),
            std::slice::from_ref(&two),
            "{why}"
        );
    }
    let cut_off = r#"{"texts":[{"id":2,"text":"Zwei"},{"id":1,"text":"Hal"#;
    assert_eq!(answer_entries(cut_off, 2), std::slice::from_ref(&two));
    // Line breaks as they are, and an entry that ends without its brace.
    let raw = "{\"texts\":[{\"id\":1,\"text\":\"Eins\n\tzwei\", \"id\":2,\"text\":\"Zwei\"}]}";
    assert_eq!(
        answer_entries(raw, 2),
        [(1, "Eins\n\tzwei".to_owned()), two]
    );
}

/// Index-Translate-2B ends some Chinese entries with ” in place of the
/// closing quote.
#[test]
fn a_model_text_may_end_with_a_curly_quote() {
    let read = |answer: &str, count| -> Vec<String> {
        let mut entries = answer_entries(answer, count);
        entries.sort();
        let ids: Vec<usize> = entries.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, (1..=count).collect::<Vec<_>>(), "{answer}");
        entries.into_iter().map(|(_, text)| text).collect()
    };
    // Only the first ends as it should. The fourth ends with a quotation.
    let answer = r#"{"texts": [{"id": 1, "text": "关于“服务通知”"}, {"id": 2, "text": "服务将短暂中断。”}, {"id": 3, "text": "请保存<g1>您的工作</g1>。”},
        {"id": 4, "text": "他说：“明天见。””}, {"id": 5, "text": "谢谢。”}]}"#;
    assert_eq!(
        read(answer, 5),
        [
            "关于“服务通知”",
            "服务将短暂中断。",
            "请保存<g1>您的工作</g1>。",
            "他说：“明天见。”",
            "谢谢。"
        ]
    );
    // Whatever closes the entry, and a last one in a code block.
    for after in ["}", "}}", "}]}", "}\n  ]\n}\n```"] {
        let answer = format!(r#"{{"texts": [{{"id": 1, "text": "谢谢。”{after}"#);
        assert_eq!(read(&answer, 1), ["谢谢。"], "{after}");
    }
    let beside = r#"{"texts":[], "id":1,"text":"谢谢。”, "id":2,"text":"再见。”}"#;
    assert_eq!(read(beside, 2), ["谢谢。", "再见。"]);
    // A quotation inside the sentence, or at its end, keeps its ”.
    for (written, text) in [
        ("点击“付款”按钮。", "点击“付款”按钮。"),
        ("他说：“明天见。", "他说：“明天见。”"),
        ("„Ja“, sagte sie.", "„Ja“, sagte sie."),
        ("Powiedział „tak", "Powiedział „tak”"),
        ("Hon sade ”ja", "Hon sade ”ja”"),
        (r#"第一行\n\"第二行\""#, "第一行\n\"第二行\""),
        ("代码{“a”: “b”}, 然后继续。", "代码{“a”: “b”}, 然后继续。"),
    ] {
        let answer =
            format!(r#"{{"texts":[{{"id":1,"text":"{written}”}},{{"id":2,"text":"Zwei"}}]}}"#);
        assert_eq!(read(&answer, 2), [text, "Zwei"], "{written}");
    }
}

/// A ” that may not be the end of a text doesn't cut it short.
#[test]
fn a_model_text_is_not_cut_at_a_curly_quote() {
    let whole = r#"{"texts":[{"id":1,"text":"代码{“a”: “b”}, 然后”}, 继续。"}]}"#;
    let text = "代码{“a”: “b”}, 然后”}, 继续。".to_owned();
    assert_eq!(answer_entries(whole, 1), [(1, text)]);
    for (first, why) in [
        (
            r#""代码{“a”: “b”}, 点击"付款"继续。"},"#,
            "quotes that aren't escaped after it",
        ),
        (
            r#""点击"付款"。”},"#,
            "quotes that aren't escaped before it",
        ),
        (r#""代码{“a”: “b”},"#, "a brace of the text"),
        (r#""错误\d。”},"#, "an unknown escape"),
        (r#""字段“name”, "id" 必填。"},"#, "a quoted id"),
        (
            r#""Felder “name”, "id" und "text" sind Pflicht."},"#,
            "a quoted id and text",
        ),
        (
            r#""Maße in 27", "id" fehlt."},"#,
            "a quoted id after an inch mark",
        ),
    ] {
        let answer = format!(r#"{{"texts":[{{"id":1,"text":{first}{{"id":2,"text":"Zwei"}}]}}"#);
        assert_eq!(
            answer_entries(&answer, 2),
            [(2, "Zwei".to_owned())],
            "{why}"
        );
    }
    // The answer broke off.
    for text in ["他说“好”", "他说“好”,", "他说“好”, 然后", "代码{“a”: “b”}"]
    {
        let answer = format!(r#"{{"texts":[{{"id":1,"text":"{text}"#);
        assert!(answer_entries(&answer, 1).is_empty(), "{text}");
    }
}

/// Texts that may stand in the wrong place are not used.
#[test]
fn model_answers_with_impossible_numbers_are_not_used() {
    let from_zero = r#"{"texts":[{"id":0,"text":"Hallo"},{"id":1,"text":"Zwei"}]}"#;
    assert!(answer_entries(from_zero, 2).is_empty());
    let too_high = r#"{"texts":[{"id":2,"text":"Hallo"}},{"id":3,"text":"Zwei"}]}"#;
    assert!(answer_entries(too_high, 2).is_empty());
    // The question, and then the answer.
    let repeated = r#"{"texts":[{"id":1,"text":"Hallo"}]} {"texts":[{"id":1,"text":"Hello"},{"id":2,"text":"Two"}]}"#;
    assert_eq!(answer_entries(repeated, 2), [(2, "Two".to_owned())]);
    let twice = r#"{"texts":[{"id":1,"text":"Hallo"},{"id":1,"text":"Hello"}]}"#;
    assert!(answer_entries(twice, 2).is_empty());
}

#[test]
fn only_https_or_this_device_over_http() {
    assert!(checked_url("https://translate.example.com").is_ok());
    assert!(checked_url("http://localhost:5000").is_ok());
    assert!(checked_url("http://127.0.0.1:11434/v1").is_ok());
    assert!(checked_url("http://[::1]:1234/v1").is_ok());
    assert_eq!(
        checked_url("http://192.168.1.20:5000").unwrap_err(),
        TranslationError::BadAddress
    );
    assert_eq!(
        checked_url("https://user:pw@example.com").unwrap_err(),
        TranslationError::BadAddress
    );
    assert_eq!(
        checked_url("ftp://example.com").unwrap_err(),
        TranslationError::BadAddress
    );
    assert_eq!(
        checked_url("not a url").unwrap_err(),
        TranslationError::BadAddress
    );
}

/// A service with the model's answer to each text: the text, or what
/// `answer` makes of it.
fn model_answers(request: &crate::translate::test_server::Request) -> Vec<(u64, String)> {
    let body = request.json();
    let user: Value =
        serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
    let texts = user["texts"].as_array().unwrap().iter();
    texts
        .map(|item| {
            let text = item["text"].as_str().unwrap();
            (item["id"].as_u64().unwrap(), text.to_owned())
        })
        .collect()
}

/// A long paragraph used to make the whole message too long (#1487).
#[tokio::test]
async fn a_long_paragraph_goes_to_a_model_in_parts_that_fit() {
    let (origin, requests) = server(|_, request| {
        let texts: Vec<Value> = model_answers(request)
            .into_iter()
            .map(|(id, text)| json!({ "id": id, "text": text }))
            .collect();
        let content = json!({ "texts": texts }).to_string();
        ok(json!({ "choices": [{ "message": { "content": content } }] }))
    })
    .await;
    let service = Service::Model {
        url: origin,
        model: "m".into(),
        key: String::new(),
    };
    // 2,400 characters, about 7,200 bytes, within one link.
    let long = format!("<g1>{}</g1>", "我们明天上午十点开会。".repeat(218));
    let out = service
        .translate(&pieces(&["短。", &long, "完。"]), "ja", "Japanese", "")
        .await
        .unwrap();
    assert_eq!(out.texts, ["短。", &long, "完。"]);
    let requests = requests.lock().unwrap();
    assert!(requests.len() >= 3, "{}", requests.len());
    for request in requests.iter() {
        let texts = model_answers(request);
        let bytes: usize = texts.iter().map(|(_, text)| text.len()).sum();
        assert!(bytes <= MODEL_BYTES, "{bytes}");
        assert!(texts.iter().all(|(_, text)| {
            text.trim_end_matches("</g1>").ends_with('。')
                && text.matches("<g1>").count() == text.matches("</g1>").count()
        }));
    }
}

#[tokio::test]
async fn a_text_over_deepls_limit_goes_out_in_parts() {
    let (origin, requests) = server(|_, request| {
        let texts = request.json()["text"].as_array().unwrap().clone();
        ok(json!({ "translations": texts.iter().map(|text| json!({ "text": text })).collect::<Vec<_>>() }))
    })
    .await;
    let service = Service::DeepL {
        key: "k".into(),
        base: origin,
    };
    let long = "Ein Satz steht hier. ".repeat(6_000);
    let out = service
        .translate(&pieces(&[long.trim()]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, [long.trim()]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|it| it.body.len() <= 128 * 1024));
}

#[tokio::test]
async fn microsoft_gets_key_and_optional_region_and_tags_as_html() {
    let (origin, requests) = server(|_, request| {
        let items = request.json().as_array().unwrap().clone();
        ok(Value::Array(
            items
                .iter()
                .map(|item| {
                    json!({
                        "detectedLanguage": { "language": "de", "score": 1.0 },
                        "translations": [{ "text": item["Text"].as_str().unwrap().to_uppercase(), "to": "en" }],
                    })
                })
                .collect(),
        ))
    })
    .await;
    let service = Service::Microsoft {
        key: "m-secret".into(),
        region: "japanwest".into(),
        seems: "de".into(),
        base: origin.clone(),
    };
    assert!(service.keeps_tags());
    let out = service
        .translate(&pieces(&["Hallo <g1>Welt</g1>"]), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, ["HALLO <G1>WELT</G1>"]);
    assert_eq!(out.source.as_deref(), Some("de"));

    let global = Service::Microsoft {
        key: "m-global".into(),
        region: String::new(),
        seems: String::new(),
        base: origin,
    };
    let _ = global
        .translate(&pieces(&["Hallo"]), "zh-Hans", "Simplified Chinese", "")
        .await
        .unwrap();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(
        requests[0].target,
        "/translate?api-version=3.0&to=en&textType=html&suggestedFrom=de"
    );
    assert_eq!(requests[0].headers["ocp-apim-subscription-key"], "m-secret");
    assert_eq!(
        requests[0].headers["ocp-apim-subscription-region"],
        "japanwest"
    );
    assert_eq!(
        requests[1].target,
        "/translate?api-version=3.0&to=zh-Hans&textType=html"
    );
    assert_eq!(requests[1].headers["ocp-apim-subscription-key"], "m-global");
    assert!(
        !requests[1]
            .headers
            .contains_key("ocp-apim-subscription-region")
    );
}

/// The languages Microsoft lists with `"dir": "rtl"`.
#[test]
fn each_service_s_right_to_left_languages_are_known() {
    let microsoft = Service::microsoft("k".into(), String::new());
    for code in [
        "ar", "dv", "fa", "he", "ks", "ku", "prs", "ps", "sd", "ug", "ur",
    ] {
        assert!(microsoft.right_to_left(code), "{code}");
    }
    assert!(!microsoft.right_to_left("kmr"));
    assert!(!Service::deepl("k".into()).right_to_left("ku"));
    let google = Service::google("k".into());
    for (code, right_to_left) in [
        ("ckb", true),
        ("he", true),
        ("ms-Arab", true),
        ("pa-Arab", true),
        ("ku", false),
        ("mni-Mtei", false),
        ("pa", false),
    ] {
        assert_eq!(google.right_to_left(code), right_to_left, "{code}");
    }
}

#[test]
fn a_microsoft_region_may_be_written_as_the_portal_shows_it() {
    for (written, sent) in [
        ("eastus", "eastus"),
        (" East US ", "eastus"),
        ("West Europe", "westeurope"),
        ("Global", ""),
        ("", ""),
    ] {
        let Service::Microsoft { region, .. } = Service::microsoft("k".into(), written.into())
        else {
            unreachable!()
        };
        assert_eq!(region, sent, "{written}");
    }
}

#[tokio::test]
async fn microsoft_isn_t_asked_with_a_region_that_can_t_be_one() {
    let (origin, requests) = server(|_, _| ok(json!([]))).await;
    for written in ["east-us", "https://portal.azure.com", "östlich", "東日本"] {
        let service = Service::Microsoft {
            key: "k".into(),
            region: written.into(),
            seems: String::new(),
            base: origin.clone(),
        };
        let refused = Err(TranslationError::KeyRefused);
        assert_eq!(service.check().await, refused, "{written}");
        let translated = service
            .translate(&pieces(&["Hallo"]), "en", "English", "")
            .await;
        assert_eq!(translated.map(|_| ()), refused, "{written}");
    }
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_service_is_asked_with_a_key_that_can_t_be_one() {
    let (origin, requests) = server(|_, _| (401, Vec::new(), "{}".to_owned())).await;
    let services = |key: &str| {
        [
            Service::DeepL {
                key: key.into(),
                base: origin.clone(),
            },
            Service::Microsoft {
                key: key.into(),
                region: String::new(),
                seems: String::new(),
                base: origin.clone(),
            },
            Service::Model {
                url: origin.clone(),
                model: "m".into(),
                key: key.into(),
            },
        ]
    };
    for key in ["one\ntwo", "\u{201c}key\u{201d}", "ключ", "one two"] {
        for service in services(key) {
            let got = service
                .translate(&pieces(&["Hallo"]), "en", "English", "")
                .await;
            let refused = Err(TranslationError::KeyRefused);
            assert_eq!(got.map(|_| ()), refused, "{key:?} {}", service.id());
        }
    }
    assert!(requests.lock().unwrap().is_empty());
    // White space around it doesn't count, and every sign on a keyboard may
    // be in one.
    for service in services(" a-B_9.~+/=:fx!\n") {
        let got = service
            .translate(&pieces(&["Hallo"]), "en", "English", "")
            .await;
        assert_eq!(got.map(|_| ()), Err(TranslationError::KeyRefused));
    }
    assert_eq!(requests.lock().unwrap().len(), 3);
}

/// Microsoft reads the texts as HTML, where `<x1/>` only opens a tag, and
/// 120 of them would be one inside the other.
#[tokio::test]
async fn microsoft_gets_every_tag_closed_and_may_answer_in_either_form() {
    let lines: String = (1..=120).map(|n| format!("Zeile {n}<x{n}/>")).collect();
    for (closed, spaced) in [(true, false), (false, false), (true, true)] {
        let (origin, requests) = server(move |_, request| {
            let sent = request.json()[0]["Text"].as_str().unwrap().to_owned();
            let text = match (closed, spaced) {
                (true, false) => sent,
                (true, true) => sent.replace("></x", " > </X"),
                (false, _) => (1..=120).fold(sent, |text, n| {
                    text.replace(&format!("<x{n}></x{n}>"), &format!("<x{n}/>"))
                }),
            };
            ok(json!([{ "translations": [{ "text": text, "to": "en" }] }]))
        })
        .await;
        let service = Service::Microsoft {
            key: "k".into(),
            region: String::new(),
            seems: String::new(),
            base: origin,
        };
        let text = format!("Tom &amp; <g121>{lines}</g121>");
        let out = service
            .translate(&pieces(&[&text]), "en", "English", "")
            .await
            .unwrap();
        // The space it put inside a tag comes after it.
        let space = if spaced { " " } else { "" };
        assert_eq!(out.texts, [text.replace("/>", &format!("/>{space}"))]);

        let sent = requests.lock().unwrap()[0].json()[0]["Text"].clone();
        let sent = sent.as_str().unwrap();
        assert!(!sent.contains("/>"), "{sent}");
        let (mut open, mut deepest) = (0, 0);
        for (at, _) in sent.match_indices('<') {
            open = if sent[at..].starts_with("</") {
                open - 1
            } else {
                open + 1
            };
            deepest = deepest.max(open);
        }
        assert_eq!((open, deepest), (0, 2), "the breaks are inside g121 only");
    }
}

/// A greeting alone is often taken for another language.
#[tokio::test]
async fn the_language_of_most_of_the_text_counts() {
    let long = "Der Bericht ist fertig und liegt im gemeinsamen Ordner. ".repeat(3);
    let mut texts = vec!["Hallo Anna"; 60];
    texts.push(&long);
    texts.push(&long);
    texts.push(&long);
    texts.push(&long);
    texts.push(&long);
    let language = |text: &Value| {
        if text.as_str().unwrap().starts_with("Hallo") {
            "fi"
        } else {
            "de"
        }
    };
    let (deepl, _) = server(move |_, request| {
        let texts = request.json()["text"].as_array().unwrap().clone();
        ok(json!({ "translations": texts.iter().map(|text| json!({
            "detected_source_language": language(text),
            "text": text,
        })).collect::<Vec<_>>() }))
    })
    .await;
    let (microsoft, _) = server(move |_, request| {
        let texts = request.json().as_array().unwrap().clone();
        ok(texts
            .iter()
            .map(|item| {
                json!({
                    "detectedLanguage": { "language": language(&item["Text"]), "score": 1.0 },
                    "translations": [{ "text": item["Text"], "to": "en" }],
                })
            })
            .collect())
    })
    .await;
    for service in [
        Service::DeepL {
            key: "k".into(),
            base: deepl,
        },
        Service::Microsoft {
            key: "k".into(),
            region: String::new(),
            seems: String::new(),
            base: microsoft,
        },
    ] {
        let out = service
            .translate(&pieces(&texts), "en", "English", "")
            .await
            .unwrap();
        assert_eq!(out.source.as_deref(), Some("de"), "{}", service.id());
    }
}

/// Microsoft refuses a language it doesn't have.
#[test]
fn a_service_is_told_only_of_languages_it_has() {
    let targets = ["de", "sr-Cyrl", "sr-Latn", "zh-Hans", "zh-Hant"].map(|code| Target {
        code: code.into(),
        name: String::new(),
    });
    for (language, told) in [
        (Some("de"), "de"),
        (Some("sr"), "sr-Cyrl"),
        (Some("zh"), "zh-Hans"),
        (Some("la"), ""),
        (None, ""),
    ] {
        let service = Service::microsoft("k".into(), String::new());
        let Service::Microsoft { seems, .. } = service.seeming(language, &targets) else {
            unreachable!()
        };
        assert_eq!(seems, told, "{language:?}");
    }
    let targets = ["de", "no", "zh-CN", "zh-TW"].map(|code| Target {
        code: code.into(),
        name: String::new(),
    });
    for (language, told) in [
        (Some("nb"), "no"),
        (Some("zh"), "zh-CN"),
        (Some("la"), ""),
        (None, ""),
    ] {
        let service = Service::google("k".into());
        let Service::Google { seems, .. } = service.seeming(language, &targets) else {
            unreachable!()
        };
        assert_eq!(seems, told, "{language:?}");
    }
}

#[tokio::test]
async fn microsoft_check_verifies_key_via_detect_and_fetches_languages() {
    let (origin, requests) = server(|_, request| {
        if request.target == "/detect?api-version=3.0" {
            ok(json!([{ "language": "en", "score": 1.0, "isTranslationSupported": true }]))
        } else if request.target == "/languages?api-version=3.0&scope=translation" {
            ok(json!({
                "translation": {
                    "zh-Hans": { "name": "Chinese Simplified", "dir": "ltr" },
                    "de": { "name": "German", "dir": "ltr" },
                    "en": { "name": "English", "dir": "ltr" },
                }
            }))
        } else {
            (404, Vec::new(), "{}".to_owned())
        }
    })
    .await;
    let service = Service::Microsoft {
        key: "m-key".into(),
        region: "eastus".into(),
        seems: String::new(),
        base: origin,
    };
    service.check().await.unwrap();
    let targets = service.targets().await.unwrap();
    let codes: Vec<&str> = targets.iter().map(|target| target.code.as_str()).collect();
    assert_eq!(codes, ["de", "en", "zh-Hans"]);
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].target, "/detect?api-version=3.0");
    assert_eq!(requests[0].headers["ocp-apim-subscription-key"], "m-key");
    assert_eq!(
        requests[0].headers["ocp-apim-subscription-region"],
        "eastus"
    );
}

#[tokio::test]
async fn microsoft_errors_say_what_happened() {
    for (status, body, error) in [
        (
            401,
            json!({ "error": { "code": 401001, "message": "The request is not authorized." } }),
            TranslationError::KeyRefused,
        ),
        (
            403,
            json!({ "error": { "code": 403001, "message": "The subscription has exceeded its free quota." } }),
            TranslationError::QuotaUsed,
        ),
        (
            403,
            json!({ "error": { "code": 403000, "message": "The operation is not allowed." } }),
            TranslationError::Service("The operation is not allowed.".into()),
        ),
        (
            403,
            json!({ "error": { "code": "AccessDenied", "message": "Access denied by the network rules." } }),
            TranslationError::Service("Access denied by the network rules.".into()),
        ),
        (
            400,
            json!({ "error": { "code": 400050, "message": "The input text is too long." } }),
            TranslationError::TooLong,
        ),
        (
            400,
            json!({ "error": { "code": 400077, "message": "The maximum request size has been exceeded." } }),
            TranslationError::TooLong,
        ),
        (
            400,
            json!({ "error": { "code": 400036, "message": "The target language is not valid." } }),
            TranslationError::Service("The target language is not valid.".into()),
        ),
    ] {
        let (origin, _) = server(move |_, _| (status, Vec::new(), body.to_string())).await;
        let service = Service::Microsoft {
            key: "k".into(),
            region: String::new(),
            seems: String::new(),
            base: origin,
        };
        let got = service
            .translate(&pieces(&["Hallo"]), "en", "English", "")
            .await;
        assert_eq!(got.unwrap_err(), error);
    }
}

#[tokio::test]
async fn google_gets_the_key_in_its_header_and_tags_as_html() {
    let (origin, requests) = server(|_, request| {
        let texts = request.json()["q"].as_array().unwrap().clone();
        ok(json!({
            "data": {
                "translations": texts.iter().map(|text| json!({
                    "detectedSourceLanguage": "de",
                    "translatedText": text.as_str().unwrap().to_uppercase(),
                })).collect::<Vec<_>>()
            }
        }))
    })
    .await;
    let service = Service::Google {
        key: "g-secret".into(),
        seems: String::new(),
        base: origin,
    };
    assert!(service.keeps_tags());
    let many: Vec<String> = (0..110).map(|n| format!("Satz <g1>{n}</g1>")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let out = service
        .translate(&pieces(&many), "en", "English", "Rechnung")
        .await
        .unwrap();
    assert_eq!(out.texts[109], "SATZ <G1>109</G1>");
    assert_eq!(out.source.as_deref(), Some("de"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "100 texts a request at most");
    let first = &requests[0];
    assert_eq!(first.method, "POST");
    assert_eq!(first.target, "/language/translate/v2");
    assert_eq!(first.headers["x-goog-api-key"], "g-secret");
    let body = first.json();
    assert_eq!(body["q"].as_array().unwrap().len(), 100);
    assert_eq!(body["target"], "en");
    assert_eq!(body["format"], "html");
}

#[tokio::test]
async fn google_gets_at_most_5_000_characters_at_once() {
    let (origin, requests) = server(|_, request| {
        let texts = request.json()["q"].as_array().unwrap().clone();
        let translated = |text: &Value| json!({ "translatedText": text });
        let translations: Vec<Value> = texts.iter().map(translated).collect();
        ok(json!({ "data": { "translations": translations } }))
    })
    .await;
    let service = Service::Google {
        key: "k".into(),
        seems: String::new(),
        base: origin,
    };
    // A Chinese character takes three bytes.
    let long = "這是一個句子。".repeat(1_500);
    let short = "短句。".repeat(1_000);
    let texts = [long.as_str(), &short, &short];
    let out = service
        .translate(&pieces(&texts), "en", "English", "")
        .await
        .unwrap();
    assert_eq!(out.texts, texts);
    let requests = requests.lock().unwrap();
    assert!(requests.len() >= 4, "{}", requests.len());
    for request in requests.iter() {
        let texts = request.json()["q"].as_array().unwrap().clone();
        let characters: usize = texts
            .iter()
            .map(|text| text.as_str().unwrap().chars().count())
            .sum();
        assert!(characters <= 5_000, "{characters}");
        assert!(request.body.len() <= 100_000, "{}", request.body.len());
    }
}

#[tokio::test]
async fn google_gets_every_tag_closed_and_may_give_them_a_style() {
    let (origin, requests) = server(|_, request| {
        let sent = request.json()["q"][0].as_str().unwrap().to_owned();
        let style = " style=\";text-align:right;direction:rtl\"";
        let text = sent
            .replace("<g1>", &format!("<g1{style}>"))
            .replace("<x2>", &format!("<x2{style}>"))
            .replace('\'', "&#39;");
        ok(json!({ "data": { "translations": [{ "translatedText": text }] } }))
    })
    .await;
    let service = Service::Google {
        key: "k".into(),
        seems: String::new(),
        base: origin,
    };
    let text = "It's <g1>a &lt;b c&gt; link</g1><x2/> and more";
    let out = service
        .translate(&pieces(&[text]), "he", "Hebrew", "")
        .await
        .unwrap();
    assert_eq!(out.texts, [text.replace('\'', "&#39;")]);
    let sent = requests.lock().unwrap()[0].json()["q"][0].clone();
    assert_eq!(sent, text.replace("<x2/>", "<x2></x2>"));
}

/// Too much in a minute is over soon, the day's limit isn't.
#[tokio::test]
async fn google_s_limit_for_a_minute_is_waited_for() {
    for (reason, calls) in [("userRateLimitExceeded", 2), ("dailyLimitExceeded", 1)] {
        let (origin, requests) = server(move |call, _| {
            if call == 0 {
                let error = json!({ "error": { "errors": [{ "reason": reason }] } });
                let at_once = vec![("Retry-After", "0".to_owned())];
                return (403, at_once, error.to_string());
            }
            ok(json!({ "data": { "translations": [{ "translatedText": "Yes" }] } }))
        })
        .await;
        let service = Service::Google {
            key: "k".into(),
            seems: String::new(),
            base: origin,
        };
        let out = service
            .translate(&pieces(&["Ja"]), "en", "English", "")
            .await;
        assert_eq!(out.is_ok(), calls == 2, "{reason}");
        assert_eq!(requests.lock().unwrap().len(), calls, "{reason}");
    }
}

/// Google told the language only where it can't find it.
#[tokio::test]
async fn google_hears_the_language_when_it_can_t_find_it() {
    let (origin, requests) = server(|_, request| {
        if request.json()["source"].is_null() {
            let error = json!({ "error": { "message": "Internal Error" } });
            let at_once = vec![("Retry-After", "0".to_owned())];
            return (500, at_once, error.to_string());
        }
        ok(json!({ "data": { "translations": [{ "translatedText": "Yes" }] } }))
    })
    .await;
    for (seems, target, translated) in [("de", "en", true), ("", "en", false), ("en", "en", false)]
    {
        requests.lock().unwrap().clear();
        let service = Service::Google {
            key: "k".into(),
            seems: seems.into(),
            base: origin.clone(),
        };
        let out = service
            .translate(&pieces(&["Ja"]), target, "English", "")
            .await;
        assert_eq!(out.is_ok(), translated, "{seems}");
        let requests = requests.lock().unwrap();
        let told = requests.iter().filter(|it| it.json()["source"] == "de");
        assert_eq!(told.count(), usize::from(translated), "{seems}");
        assert_eq!(requests.len(), 2, "{seems}");
    }
}

#[test]
fn google_errors_say_what_happened() {
    let service_said = |said: &str| TranslationError::Service(said.into());
    let off = "Cloud Translation API has not been used in project 123 before or it is disabled.";
    let per_day = "Quota exceeded for quota metric 'Characters' and limit 'Characters per day'.";
    let per_minute =
        "Quota exceeded for quota metric 'Characters' and limit 'Characters per minute'.";
    let suspended = "Permission denied: Consumer 'api_key:secret' has been suspended.";
    for (status, message, older, newer, error) in [
        (
            400,
            "API key not valid.",
            "badRequest",
            "API_KEY_INVALID",
            TranslationError::KeyRefused,
        ),
        (
            403,
            "Requests to this API are blocked.",
            "forbidden",
            "API_KEY_SERVICE_BLOCKED",
            TranslationError::KeyRefused,
        ),
        (
            403,
            "Requests from this IP are blocked.",
            "forbidden",
            "API_KEY_IP_ADDRESS_BLOCKED",
            TranslationError::KeyRefused,
        ),
        (
            403,
            suspended,
            "forbidden",
            "CONSUMER_SUSPENDED",
            TranslationError::KeyRefused,
        ),
        (
            403,
            suspended,
            "forbidden",
            "",
            TranslationError::KeyRefused,
        ),
        (
            403,
            off,
            "accessNotConfigured",
            "SERVICE_DISABLED",
            service_said(off),
        ),
        (
            403,
            "This API method requires billing.",
            "forbidden",
            "BILLING_DISABLED",
            service_said("This API method requires billing."),
        ),
        (
            403,
            "Daily Limit Exceeded",
            "dailyLimitExceeded",
            "",
            TranslationError::QuotaUsed,
        ),
        (
            403,
            per_day,
            "rateLimitExceeded",
            "RATE_LIMIT_EXCEEDED",
            TranslationError::QuotaUsed,
        ),
        (
            403,
            per_minute,
            "rateLimitExceeded",
            "RATE_LIMIT_EXCEEDED",
            TranslationError::TooMany,
        ),
        (429, per_day, "", "", TranslationError::QuotaUsed),
        (429, "Slow down.", "", "", TranslationError::TooMany),
        (
            403,
            "User Rate Limit Exceeded",
            "userRateLimitExceeded",
            "",
            TranslationError::TooMany,
        ),
        (
            400,
            "Invalid Value",
            "invalid",
            "",
            service_said("Invalid Value"),
        ),
        (
            413,
            "Request payload size exceeds the limit.",
            "",
            "",
            TranslationError::TooLong,
        ),
    ] {
        let body = json!({ "error": {
            "code": status,
            "message": message,
            "errors": [{ "message": message, "reason": older }],
            "details": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": newer,
            }],
        }});
        assert_eq!(google_error(status, &body.to_string()), error, "{message}");
    }
}

#[tokio::test]
async fn google_lists_each_language_once() {
    let (origin, requests) = server(|_, request| {
        assert_eq!(request.target, "/language/translate/v2/languages?target=en");
        ok(json!({
            "data": {
                "languages": [
                    { "language": "de", "name": "German" },
                    { "language": "he", "name": "Hebrew" },
                    { "language": "iw", "name": "Hebrew" },
                    { "language": "jw", "name": "Javanese" },
                    { "language": "tl", "name": "Filipino" },
                    { "language": "fil", "name": "Filipino" },
                    { "language": "zh", "name": "Chinese (Simplified)" },
                    { "language": "zh-CN", "name": "Chinese (Simplified)" },
                    { "language": "zh-TW", "name": "Chinese (Traditional)" },
                ]
            }
        }))
    })
    .await;
    let service = Service::Google {
        key: "k".into(),
        seems: String::new(),
        base: origin,
    };
    let targets = service.targets().await.unwrap();
    let codes: Vec<&str> = targets.iter().map(|target| target.code.as_str()).collect();
    assert_eq!(codes, ["de", "he", "jw", "fil", "zh-CN", "zh-TW"]);
    assert_eq!(requests.lock().unwrap()[0].headers["x-goog-api-key"], "k");
}
