use super::*;
use crate::translate::Slot;
use crate::translate::test_server::{ok, server};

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
fn microsoft_s_right_to_left_languages_are_known() {
    let microsoft = Service::microsoft("k".into(), String::new());
    for code in [
        "ar", "dv", "fa", "he", "ks", "ku", "prs", "ps", "sd", "ug", "ur",
    ] {
        assert!(microsoft.right_to_left(code), "{code}");
    }
    assert!(!microsoft.right_to_left("kmr"));
    assert!(!Service::deepl("k".into()).right_to_left("ku"));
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
fn microsoft_is_told_only_of_languages_it_has() {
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
