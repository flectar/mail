use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::translate::test_server::{ok, server};
use serde_json::{Value, json};
use std::sync::Arc;

const GERMAN: &str = "Hallo Anna, vielen Dank für deine Nachricht. Ich habe den Bericht gestern Abend gelesen und finde, dass wir ihn morgen an den Kunden schicken können.";
const ENGLISH: &str = "Hi Anna, thanks a lot for your message. I read the report last night and I think we can send it to the client tomorrow morning.";

fn english_reader() -> ReaderLanguages {
    ReaderLanguages {
        reading: vec!["en-US".into(), "es-ES".into()],
        fallback_target: "en-US".into(),
    }
}

fn set_up(service: &str) -> TranslationSettings {
    TranslationSettings {
        service: service.into(),
        ..TranslationSettings::default()
    }
}

#[test]
fn the_bar_is_offered_for_languages_the_user_doesnt_read() {
    let languages = english_reader();
    let settings = set_up(DEEPL);
    let offer = offer_for(Some("de"), &settings, &languages);
    assert_eq!(
        offer,
        TranslationOffer {
            language: Some("de".into()),
            offer: true,
            automatic: false
        }
    );
    // English and Spanish are read.
    assert!(!offer_for(Some("en"), &settings, &languages).offer);
    assert!(!offer_for(Some("es"), &settings, &languages).offer);
    // Nothing found, nothing offered.
    assert_eq!(
        offer_for(None, &settings, &languages),
        TranslationOffer::default()
    );
    // No service, no bar: the language is still told.
    let none = offer_for(Some("de"), &TranslationSettings::default(), &languages);
    assert!(!none.offer && !none.automatic);
    assert_eq!(none.language.as_deref(), Some("de"));
    // The offer can be turned off.
    let quiet = TranslationSettings {
        offer: false,
        ..set_up(DEEPL)
    };
    assert!(!offer_for(Some("de"), &quiet, &languages).offer);
}

#[test]
fn always_and_never_decide_per_language() {
    let languages = english_reader();
    let always = TranslationSettings {
        always: vec!["de".into()],
        ..set_up(MODEL)
    };
    assert!(offer_for(Some("de"), &always, &languages).automatic);
    assert!(!offer_for(Some("fr"), &always, &languages).automatic);
    let never = TranslationSettings {
        never: vec!["de".into()],
        ..set_up(MODEL)
    };
    let offer = offer_for(Some("de"), &never, &languages);
    assert!(!offer.offer && !offer.automatic);
    assert!(offer_for(Some("fr"), &never, &languages).offer);
    // Norwegian's codes count as one language.
    let norwegian = TranslationSettings {
        never: vec!["no".into()],
        ..set_up(MODEL)
    };
    assert!(!offer_for(Some("nb"), &norwegian, &languages).offer);
}

#[test]
fn the_target_is_the_chosen_language_else_the_app_s() {
    let languages = english_reader();
    assert_eq!(wanted_target(&set_up(DEEPL), &languages), "en-US");
    let chosen = TranslationSettings {
        target: "pt-BR".into(),
        ..set_up(DEEPL)
    };
    assert_eq!(wanted_target(&chosen, &languages), "pt-BR");
    // A German speaker with a German target isn't offered German mail.
    let german = TranslationSettings {
        target: "de".into(),
        ..set_up(DEEPL)
    };
    assert!(!offer_for(Some("de"), &german, &languages).offer);
    let arabic = ReaderLanguages {
        reading: vec!["ar".into(), "ar-MA".into()],
        fallback_target: "ar-MA".into(),
    };
    assert_eq!(wanted_target(&set_up(DEEPL), &arabic), "ar-MA");
    assert!(!offer_for(Some("ar"), &chosen, &arabic).offer);
    assert_eq!(wanted_target(&chosen, &arabic), "pt-BR");
}

#[test]
fn each_service_gets_its_own_code_for_a_language() {
    let deepl = Service::deepl("k".into());
    let microsoft = Service::microsoft("k".into(), String::new());
    let google = Service::google("k".into());
    let libre = Service::LibreTranslate {
        url: "https://lt.example".into(),
        key: String::new(),
    };
    let model = Service::Model {
        url: "http://localhost:11434/v1".into(),
        model: "m".into(),
        key: String::new(),
    };
    for (wanted, deepl_code, microsoft_code, google_code, libre_code) in [
        ("ar-EG", "ar", "ar", "ar", "ar"),
        ("ar_MA", "ar", "ar", "ar", "ar"),
        ("en", "en-US", "en", "en", "en"),
        ("en-GB", "en-GB", "en", "en", "en"),
        ("en_AU", "en-GB", "en", "en", "en"),
        ("pt", "pt-BR", "pt", "pt", "pt"),
        ("pt-PT", "pt-PT", "pt-PT", "pt-PT", "pt"),
        ("pt-BR", "pt-BR", "pt", "pt", "pt-BR"),
        ("zh-CN", "zh-Hans", "zh-Hans", "zh-CN", "zh-Hans"),
        ("zh_Hant", "zh-Hant", "zh-Hant", "zh-TW", "zh-Hant"),
        ("zh-TW", "zh-Hant", "zh-Hant", "zh-TW", "zh-Hant"),
        ("de-AT", "de", "de", "de", "de"),
        ("nn", "nb", "nb", "no", "nb"),
    ] {
        assert_eq!(service_target(&deepl, wanted, &[]), deepl_code, "{wanted}");
        assert_eq!(
            service_target(&microsoft, wanted, &[]),
            microsoft_code,
            "{wanted}"
        );
        assert_eq!(
            service_target(&google, wanted, &[]),
            google_code,
            "{wanted}"
        );
        assert_eq!(service_target(&libre, wanted, &[]), libre_code, "{wanted}");
    }
    assert_eq!(service_target(&model, "pt-BR", &[]), "pt-BR");
    // The service's own list wins: a variant it has, else the language.
    let targets = [
        Target {
            code: "de".into(),
            name: "German".into(),
        },
        Target {
            code: "de-CH".into(),
            name: "German (Swiss)".into(),
        },
        Target {
            code: "es-419".into(),
            name: "Spanish (Latin American)".into(),
        },
    ];
    assert_eq!(service_target(&deepl, "de-ch", &targets), "de-CH");
    assert_eq!(service_target(&deepl, "de-AT", &targets), "de");
    assert_eq!(service_target(&deepl, "es-MX", &targets), "es-419");
    // Microsoft's own list, where a language may be there in two scripts.
    let targets: Vec<Target> = MICROSOFT_CODES
        .split_whitespace()
        .map(|code| Target {
            code: code.into(),
            name: String::new(),
        })
        .collect();
    for (wanted, code) in [
        ("sr-Latn-RS", "sr-Latn"),
        ("sr_RS", "sr-Cyrl"),
        ("iu-Latn-CA", "iu-Latn"),
        ("iu-CA", "iu"),
        ("mn-Mong-CN", "mn-Mong"),
        ("mn-MN", "mn-Cyrl"),
        ("ku-TR", "kmr"),
        ("ku-Latn-IQ", "kmr"),
        ("ckb-IQ", "ku"),
        ("ku-Arab", "ku"),
        ("ku-IQ", "ku"),
        ("zh-Hant-HK", "zh-Hant"),
        ("zh_CN", "zh-Hans"),
        ("pt-BR", "pt"),
        // Chosen from the list.
        ("ku", "ku"),
        ("kmr", "kmr"),
        ("sr-Latn", "sr-Latn"),
    ] {
        assert_eq!(
            service_target(&microsoft, wanted, &targets),
            code,
            "{wanted}"
        );
    }
}

#[test]
fn google_s_variants_follow_the_script_and_the_region() {
    let google = Service::google("k".into());
    let codes = [
        "ckb", "fil", "he", "ku", "ms", "ms-Arab", "no", "pa", "pa-Arab", "pt", "pt-BR", "pt-PT",
        "zh-CN", "zh-TW",
    ];
    let targets = codes.map(|code| Target {
        code: code.into(),
        name: String::new(),
    });
    for (wanted, code) in [
        ("zh-Hans", "zh-CN"),
        ("zh_CN", "zh-CN"),
        ("zh-Hant-HK", "zh-TW"),
        ("zh_Hant", "zh-TW"),
        ("pt-BR", "pt-BR"),
        ("pt-AO", "pt-PT"),
        ("pt", "pt"),
        ("nb-NO", "no"),
        ("nn", "no"),
        ("iw-IL", "he"),
        ("ku-TR", "ku"),
        ("ku-IQ", "ckb"),
        ("ku-Arab", "ckb"),
        ("ckb-IQ", "ckb"),
        ("kmr", "ku"),
        ("pa-Arab-PK", "pa-Arab"),
        ("pa-IN", "pa"),
    ] {
        assert_eq!(service_target(&google, wanted, &targets), code, "{wanted}");
    }
}

/// The languages at
/// <https://api.cognitive.microsofttranslator.com/languages?api-version=3.0&scope=translation>
/// on 2026-12-25.
const MICROSOFT_CODES: &str = "\
    af am ar as awa az ba be bg bho bn bo brx bs ca ce ceb cs cv cy da de \
    doi dsb dv dz el en es es-MX et eu fa fi fil fj fo fr fr-CA ga gl gom gu \
    ha haw he hi hne hr hsb ht hu hy id ig ikt is it iu iu-Latn ja jv ka kha \
    kk km kmr kn ko ks ku ky la lb ln lo lt lug luo lus lv lzh mag mai mg mi \
    mk ml mn-Cyrl mn-Mong mni mr ms mt mww my nb ne nl nso nya oc or otq pa \
    pl prs ps pt pt-PT ro ru run rw sa sat sd si sk sl sm sn so sq sr-Cyrl \
    sr-Latn st su sv sw ta te tet tg th ti tk tlh-Latn tlh-Piqd tn to tr tt \
    ty ug uk ur uz vi xh yo yua yue zh-Hans zh-Hant zu";

/// A core with account 1 and a message, id returned, with these bodies.
async fn core_with_message(
    directory: &tempfile::TempDir,
    text: Option<&str>,
    html: Option<&str>,
) -> (Core, i64) {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    let (text, html) = (text.map(str::to_owned), html.map(str::to_owned));
    let message_id = core
        .db
        .write(move |conn| {
            crate::db::testutil::seed_account(conn);
            let (_, message_id) =
                crate::db::testutil::seed_message(conn, "anna@example.de", "Bericht", false);
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)",
                params![message_id, text, html],
            )?;
            Ok(message_id)
        })
        .await
        .unwrap();
    (core, message_id)
}

/// A model server that writes back every text in upper case.
async fn shouting_model() -> (
    String,
    Arc<std::sync::Mutex<Vec<crate::translate::test_server::Request>>>,
) {
    server(|_, request| {
        let body = request.json();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let texts: Vec<Value> = user["texts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| json!({ "id": item["id"], "text": shout(item["text"].as_str().unwrap()) }))
            .collect();
        ok(json!({ "choices": [{ "message": { "content": json!({ "texts": texts }).to_string() } }] }))
    })
    .await
}

/// Texts a model gives no translation for.
type LeftOut = Arc<std::sync::Mutex<Vec<&'static str>>>;

/// A model server that writes texts back in upper case and leaves out those
/// with one of `left_out` in them.
async fn forgetful_model(
    left_out: &[&'static str],
) -> (
    String,
    Arc<std::sync::Mutex<Vec<crate::translate::test_server::Request>>>,
    LeftOut,
) {
    let left_out: LeftOut = Arc::new(std::sync::Mutex::new(left_out.to_vec()));
    let skip = Arc::clone(&left_out);
    let (url, requests) = server(move |_, request| {
        let texts: Vec<Value> = asked_for(request)
            .iter()
            .enumerate()
            .filter(|(_, text)| !skip.lock().unwrap().iter().any(|skip| text.contains(skip)))
            .map(|(id, text)| json!({ "id": id + 1, "text": shout(text) }))
            .collect();
        ok(json!({ "choices": [{ "message": { "content": json!({ "texts": texts }).to_string() } }] }))
    })
    .await;
    (url, requests, left_out)
}

/// The texts a request asks a model to translate.
fn asked_for(request: &crate::translate::test_server::Request) -> Vec<String> {
    let body = request.json();
    let user: Value =
        serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
    user["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["text"].as_str().unwrap().to_owned())
        .collect()
}

async fn kept_on_the_device(core: &Core) -> i64 {
    core.db
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM message_translations", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap()
}

/// Upper case outside tags, as a translation that keeps them.
fn shout(text: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in text.chars() {
        tag = (tag || c == '<') && c != '>';
        if tag || c == '>' {
            out.push(c);
        } else {
            out.extend(c.to_uppercase());
        }
    }
    out
}

/// Translation by the AI server at `url`, which the app's AI features share.
async fn use_model(core: &Core, url: &str) {
    core.set_ai_settings(crate::models::AiSettings {
        url: url.into(),
        model: "small".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    core.set_translation_settings(set_up(MODEL)).await.unwrap();
    core.set_ai_key("token".into()).await.unwrap();
}

#[tokio::test]
async fn a_message_is_translated_once_and_then_kept() {
    let directory = tempfile::tempdir().unwrap();
    let html = format!(
        "<html><head><title>x</title></head><body><p>{GERMAN} <a href=\"https://example.com/\">Bericht</a></p><img src=\"cid:logo\" alt=\"Unser Logo\"></body></html>"
    );
    let (core, message_id) = core_with_message(&directory, Some(GERMAN), Some(&html)).await;
    let (url, requests) = shouting_model().await;
    use_model(&core, &url).await;

    let offer = core
        .translation_offer(message_id, english_reader())
        .await
        .unwrap();
    assert_eq!(offer.language.as_deref(), Some("de"));
    assert!(offer.offer);

    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    let out = translation.html.unwrap();
    assert!(out.contains("HALLO ANNA"), "{out}");
    assert!(
        out.contains("<a href=\"https://example.com/\" rel=\"noopener noreferrer\">BERICHT</a>"),
        "{out}"
    );
    assert!(out.contains("alt=\"UNSER LOGO\""), "{out}");
    assert_eq!(translation.source.as_deref(), Some("de"));
    assert_eq!(translation.target, "en-US");
    assert!(!translation.right_to_left);
    let asked = requests.lock().unwrap().len();
    assert!(asked > 0);
    // The prompt names the language in English.
    let first = requests.lock().unwrap()[0].json();
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("into American English")
    );

    // Opened again, it comes from the device.
    let again = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert_eq!(again.html.as_deref(), Some(out.as_str()));
    assert_eq!(again.service, translation.service);
    assert_eq!(again.service, MODEL);
    assert_eq!(requests.lock().unwrap().len(), asked);

    // It goes with its message.
    core.db
        .write(move |conn| {
            conn.execute("DELETE FROM messages WHERE id = ?1", params![message_id])?;
            Ok(())
        })
        .await
        .unwrap();
    let left: i64 = core
        .db
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM message_translations", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// The server fails in the middle of a message: trying again asks only for
/// the rest, and once the message is done nothing of it is remembered.
#[tokio::test]
async fn a_message_that_failed_goes_on_where_it_stopped() {
    let directory = tempfile::tempdir().unwrap();
    let text: Vec<String> = (0..60).map(|n| format!("{GERMAN} {n}")).collect();
    let (core, message_id) = core_with_message(&directory, Some(&text.join("\n\n")), None).await;
    let (url, requests) = server(|n, request| {
        if n == 1 {
            return (400, Vec::new(), json!({"error": "out of memory"}).to_string());
        }
        if n == 2 {
            return (413, Vec::new(), "{}".to_owned());
        }
        let body = request.json();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let texts: Vec<Value> = user["texts"].as_array().unwrap().iter()
            .map(|item| json!({ "id": item["id"], "text": shout(item["text"].as_str().unwrap()) }))
            .collect();
        ok(json!({ "choices": [{ "message": { "content": json!({ "texts": texts }).to_string() } }] }))
    })
    .await;
    use_model(&core, &url).await;
    let ours = || unfinished().iter().any(|((_, _, id), _)| id.contains(&url));

    for _ in 0..2 {
        let failed = core.translate_message(message_id, english_reader()).await;
        assert!(failed.is_err());
        assert!(ours());
    }
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    let all: Vec<String> = text.iter().map(|text| shout(text)).collect();
    assert_eq!(translation.text.unwrap(), all.join("\n\n"));
    assert!(!ours());

    let mut answered: Vec<String> = Vec::new();
    for (n, request) in requests.lock().unwrap().iter().enumerate() {
        let body = request.json();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        if n != 1 && n != 2 {
            let texts = user["texts"].as_array().unwrap().iter();
            answered.extend(texts.map(|item| item["text"].as_str().unwrap().to_owned()));
        }
    }
    let once: std::collections::HashSet<&String> = answered.iter().collect();
    assert_eq!(once.len(), answered.len(), "no text is translated twice");
}

/// What the service left out stays as it was, the translation says so and
/// isn't kept, and trying again asks only for the rest.
#[tokio::test]
async fn a_translation_with_parts_left_out_says_so() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!("{GERMAN}\n\nDer Anhang fehlt noch.\n\nBis morgen!");
    let (core, message_id) = core_with_message(&directory, Some(&text), None).await;
    let (url, requests, left_out) = forgetful_model(&["Anhang"]).await;
    use_model(&core, &url).await;
    let partly = format!("{}\n\nDer Anhang fehlt noch.\n\nBIS MORGEN!", shout(GERMAN));

    // The second try brings nothing new and says the same.
    for _ in 0..2 {
        let translation = core
            .translate_message(message_id, english_reader())
            .await
            .unwrap();
        assert!(translation.partial);
        assert_eq!(translation.text.as_deref(), Some(partly.as_str()));
        assert_eq!(translation.source.as_deref(), Some("de"));
        assert_eq!(kept_on_the_device(&core).await, 0);
        let mut requests = requests.lock().unwrap();
        for request in requests.drain(..).skip(1) {
            assert_eq!(asked_for(&request), ["Der Anhang fehlt noch."]);
        }
    }

    left_out.lock().unwrap().clear();
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert!(!translation.partial);
    assert_eq!(translation.text, Some(shout(&text)));
    assert_eq!(kept_on_the_device(&core).await, 1);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(asked_for(&requests[0]), ["Der Anhang fehlt noch."]);
}

/// A run whose tags the model lost is translated text by text, and only what
/// is missing then counts.
#[tokio::test]
async fn a_run_put_together_from_its_texts_is_whole() {
    let html = format!("<p>{GERMAN}</p><p>Der <b>Anhang</b> fehlt</p>");
    for (missing, partial) in [(&["<g1>"][..], false), (&["<g1>", "fehlt"][..], true)] {
        let directory = tempfile::tempdir().unwrap();
        let (core, message_id) = core_with_message(&directory, None, Some(&html)).await;
        let (url, _, _) = forgetful_model(missing).await;
        use_model(&core, &url).await;
        let translation = core
            .translate_message(message_id, english_reader())
            .await
            .unwrap();
        assert_eq!(translation.partial, partial, "{missing:?}");
        let html = translation.html.unwrap();
        let end = if partial { "fehlt" } else { "FEHLT" };
        assert!(html.contains(&format!("DER <b>ANHANG</b> {end}")), "{html}");
    }
}

/// A name, an address or a number is the same in both languages, whether the
/// model writes it back or leaves it out.
#[tokio::test]
async fn what_is_the_same_in_both_languages_isn_t_missing() {
    let directory = tempfile::tempdir().unwrap();
    let html = format!(
        "<p>{GERMAN}</p><p>ANNA</p><p>anna@example.de</p><p>RE-2025-0017</p><p>17,50</p>\
         <pre><code>let bericht = laden();</code></pre>"
    );
    let (core, message_id) = core_with_message(&directory, None, Some(&html)).await;
    let (url, _, _) = forgetful_model(&["anna@", "RE-2025"]).await;
    use_model(&core, &url).await;
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert!(!translation.partial);
    let html = translation.html.unwrap();
    for same in ["anna@example.de", "RE-2025-0017", "let bericht = laden();"] {
        assert!(html.contains(same), "{html}");
    }
    assert_eq!(kept_on_the_device(&core).await, 1);
}

/// The model gives nothing new for five minutes: what it did translate shows,
/// and the next try goes on from there.
#[tokio::test]
async fn a_translation_that_stalls_shows_what_there_is() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!("{GERMAN}\n\nDer Anhang fehlt noch.\n\nBis morgen!");
    let (core, message_id) = core_with_message(&directory, Some(&text), None).await;
    let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let works_now = Arc::clone(&works);
    let ours: Arc<std::sync::OnceLock<String>> = Arc::default();
    let ours_now = Arc::clone(&ours);
    let (url, requests) = server(move |n, request| {
        let asked = asked_for(request);
        let mut texts: Vec<Value> = asked
            .iter()
            .enumerate()
            .map(|(id, text)| json!({ "id": id + 1, "text": shout(text) }))
            .collect();
        if !works_now.load(std::sync::atomic::Ordering::Relaxed) {
            texts.truncate(usize::from(n == 0));
        }
        if n > 0 {
            // Other tests translate in the same process.
            let url = ours_now.get().unwrap();
            for ((_, _, id), progress) in unfinished().iter() {
                if id.contains(url) {
                    progress.wait_out();
                }
            }
        }
        ok(json!({ "choices": [{ "message": { "content": json!({ "texts": texts }).to_string() } }] }))
    })
    .await;
    ours.set(url.clone()).unwrap();
    use_model(&core, &url).await;
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert!(translation.partial);
    assert_eq!(
        translation.text,
        Some(format!(
            "{}\n\nDer Anhang fehlt noch.\n\nBis morgen!",
            shout(GERMAN)
        ))
    );
    assert_eq!(kept_on_the_device(&core).await, 0);
    assert_eq!(requests.lock().unwrap().len(), 2);

    works.store(true, std::sync::atomic::Ordering::Relaxed);
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert!(!translation.partial);
    assert_eq!(translation.text, Some(shout(&text)));
}

#[tokio::test]
async fn a_message_the_service_gave_nothing_for_isn_t_translated() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!("{GERMAN}\n\nBis morgen!");
    let (core, message_id) = core_with_message(&directory, Some(&text), None).await;
    let (url, _, _) = forgetful_model(&["Hallo", "morgen"]).await;
    use_model(&core, &url).await;
    let error = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, CoreError::Translation(TranslationError::Service(said)) if said.is_empty()),
        "{error:?}"
    );
    assert_eq!(kept_on_the_device(&core).await, 0);
}

/// Text being written is replaced by a whole translation or not at all.
#[tokio::test]
async fn a_draft_with_parts_left_out_can_be_tried_again() {
    let directory = tempfile::tempdir().unwrap();
    let (core, _) = core_with_message(&directory, None, None).await;
    let (url, requests, left_out) = forgetful_model(&["Anhang"]).await;
    use_model(&core, &url).await;
    let html = "<p>Hallo Anna!</p><p>Der Anhang fehlt.</p>".to_owned();
    let text = "Hallo Anna!\n\nDer Anhang fehlt.".to_owned();
    let translate = async || {
        (
            core.translate_draft_html(html.clone(), "en-US".into())
                .await,
            core.translate_draft_text(text.clone(), "en-US".into())
                .await,
        )
    };
    let (first, second) = translate().await;
    for result in [first, second] {
        let error = result.unwrap_err();
        assert!(
            matches!(error, CoreError::Translation(TranslationError::Partial)),
            "{error:?}"
        );
    }
    left_out.lock().unwrap().clear();
    requests.lock().unwrap().clear();
    let (first, second) = translate().await;
    assert_eq!(first.unwrap(), shout(&html));
    assert_eq!(second.unwrap(), shout(&text));
    for request in requests.lock().unwrap().iter() {
        assert_eq!(asked_for(request), ["Der Anhang fehlt."]);
    }
}

/// It would take the place of one that can go on.
#[tokio::test]
async fn a_message_too_long_to_translate_isn_t_remembered() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!("{GERMAN}\n\n").repeat(MOST_CHARACTERS / GERMAN.len() + 100);
    let (core, message_id) = core_with_message(&directory, Some(&text), None).await;
    let (url, requests) = shouting_model().await;
    use_model(&core, &url).await;
    let error = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap_err();
    assert!(
        matches!(error, CoreError::Translation(TranslationError::TooLong)),
        "{error:?}"
    );
    assert!(requests.lock().unwrap().is_empty());
    assert!(!unfinished().iter().any(|((_, _, id), _)| id.contains(&url)));
}

#[tokio::test]
async fn a_text_message_is_translated_as_text() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!("{GERMAN}\n\n> Alte Nachricht\n-- \nAnna");
    let (core, message_id) = core_with_message(&directory, Some(&text), None).await;
    let (url, _) = shouting_model().await;
    use_model(&core, &url).await;
    let translation = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap();
    assert_eq!(translation.html, None);
    assert_eq!(
        translation.text.as_deref(),
        Some(format!("{}\n\n> ALTE NACHRICHT\n-- \nANNA", GERMAN.to_uppercase()).as_str())
    );
}

#[tokio::test]
async fn mail_in_the_target_language_isn_t_sent() {
    let directory = tempfile::tempdir().unwrap();
    let (core, message_id) = core_with_message(&directory, Some(ENGLISH), None).await;
    let (url, requests) = shouting_model().await;
    use_model(&core, &url).await;
    let error = core
        .translate_message(message_id, english_reader())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        CoreError::Translation(TranslationError::SameLanguage)
    ));
    assert!(requests.lock().unwrap().is_empty());

    // A German document forwarded under an English note is still German.
    let forwarded = format!(
        "{ENGLISH}\n\n---------- Forwarded message ---------\n{GERMAN}\n{GERMAN}\n{GERMAN}"
    );
    let other = tempfile::tempdir().unwrap();
    let (core, message_id) = core_with_message(&other, Some(&forwarded), None).await;
    use_model(&core, &url).await;
    assert!(
        core.translate_message(message_id, english_reader())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn without_a_service_nothing_is_offered_or_sent() {
    let directory = tempfile::tempdir().unwrap();
    let (core, message_id) = core_with_message(&directory, Some(GERMAN), None).await;
    let offer = core
        .translation_offer(message_id, english_reader())
        .await
        .unwrap();
    assert!(!offer.offer);
    // A model needs the AI server's model as well as its address.
    core.set_ai_settings(crate::models::AiSettings {
        url: "http://localhost:1/v1".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    for settings in [
        set_up(""),
        set_up(DEEPL),
        set_up(MICROSOFT),
        set_up(GOOGLE),
        set_up(LIBRETRANSLATE),
        set_up(MODEL),
    ] {
        core.set_translation_settings(settings).await.unwrap();
        let error = core
            .translate_message(message_id, english_reader())
            .await
            .unwrap_err();
        assert!(
            matches!(error, CoreError::Translation(TranslationError::NotSetUp)),
            "{error:?}"
        );
    }
}

#[test]
fn a_build_offers_the_services_it_has() {
    let every = [DEEPL, MICROSOFT, GOOGLE, LIBRETRANSLATE, MODEL];
    let offered = |ai, google| {
        every
            .into_iter()
            .filter(|service| offered_with(service, ai, google))
            .collect::<Vec<_>>()
    };
    assert_eq!(offered(true, true), every);
    assert_eq!(
        offered(true, false),
        [DEEPL, MICROSOFT, LIBRETRANSLATE, MODEL]
    );
    assert_eq!(
        offered(false, true),
        [DEEPL, MICROSOFT, GOOGLE, LIBRETRANSLATE]
    );
    assert_eq!(offered(false, false), [DEEPL, MICROSOFT, LIBRETRANSLATE]);
    assert!(!offered_with("", true, true));
}

/// Settings that name Google Translate stay as they are in a build without
/// it, which neither offers nor sends anything.
#[tokio::test]
async fn google_translates_only_in_a_build_that_has_it() {
    let has_it = offered(GOOGLE);
    let directory = tempfile::tempdir().unwrap();
    let (core, message_id) = core_with_message(&directory, Some(GERMAN), None).await;
    core.set_translation_key(GOOGLE.into(), "g-key".into())
        .await
        .unwrap();
    let settings = TranslationSettings {
        always: vec!["de".into()],
        ..set_up(GOOGLE)
    };
    core.set_translation_settings(settings.clone())
        .await
        .unwrap();
    let offer = core
        .translation_offer(message_id, english_reader())
        .await
        .unwrap();
    assert_eq!((offer.offer, offer.automatic), (has_it, has_it));
    match core.translation_setup().await {
        Ok((_, service)) => assert!(has_it && matches!(service, Service::Google { .. })),
        Err(error) => assert!(
            !has_it && matches!(error, CoreError::Translation(TranslationError::NotSetUp)),
            "{error:?}"
        ),
    }
    assert_eq!(core.translation_settings().await.unwrap(), settings);
}

#[tokio::test]
async fn languages_go_on_one_list_at_most_and_keys_are_kept_per_service() {
    let directory = tempfile::tempdir().unwrap();
    let (core, _) = core_with_message(&directory, None, None).await;
    core.set_translation_settings(TranslationSettings {
        always: vec!["de-DE".into(), "de".into(), "fr".into()],
        never: vec!["FR".into(), "nn-NO".into()],
        ..set_up(DEEPL)
    })
    .await
    .unwrap();
    let saved = core.translation_settings().await.unwrap();
    assert_eq!(saved.always, ["de"]);
    assert_eq!(saved.never, ["fr", "nb"]);

    core.set_language_choice("fr".into(), LanguageChoice::Always)
        .await
        .unwrap();
    core.set_language_choice("de".into(), LanguageChoice::Ask)
        .await
        .unwrap();
    let saved = core.translation_settings().await.unwrap();
    assert_eq!(saved.always, ["fr"]);
    assert_eq!(saved.never, ["nb"]);

    assert!(!core.translation_key_saved(DEEPL.into()).await.unwrap());
    core.set_translation_key(DEEPL.into(), " key:fx ".into())
        .await
        .unwrap();
    core.set_translation_key(MICROSOFT.into(), "m-key".into())
        .await
        .unwrap();
    core.set_translation_key(GOOGLE.into(), "g-key".into())
        .await
        .unwrap();
    core.set_translation_key(MODEL.into(), "token".into())
        .await
        .unwrap();
    assert!(core.translation_key_saved(DEEPL.into()).await.unwrap());
    assert!(core.translation_key_saved(MICROSOFT.into()).await.unwrap());
    assert!(core.translation_key_saved(GOOGLE.into()).await.unwrap());
    core.set_translation_key(DEEPL.into(), String::new())
        .await
        .unwrap();
    assert!(!core.translation_key_saved(DEEPL.into()).await.unwrap());
    assert!(core.translation_key_saved(MICROSOFT.into()).await.unwrap());
    assert!(core.translation_key_saved(GOOGLE.into()).await.unwrap());
    assert!(core.translation_key_saved(MODEL.into()).await.unwrap());
    assert!(
        core.set_translation_key("other".into(), "x".into())
            .await
            .is_err()
    );
}

#[test]
fn old_translations_are_pruned_when_one_is_kept() {
    let conn = crate::db::testutil::conn();
    crate::db::testutil::seed_account(&conn);
    let (_, old) = crate::db::testutil::seed_message(&conn, "a@example.com", "Old", false);
    let (_, new) = crate::db::testutil::seed_message(&conn, "b@example.com", "New", false);
    let now = 100 * KEPT_FOR_MS;
    keep(
        &conn,
        old,
        "en",
        "deepl",
        Some("de"),
        Some("<p>x</p>"),
        None,
        now - KEPT_FOR_MS - 1,
    )
    .unwrap();
    keep(&conn, new, "en", "deepl", None, None, Some("y"), now).unwrap();
    let left: Vec<i64> = conn
        .prepare("SELECT message_id FROM message_translations")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(left, [new]);
}
