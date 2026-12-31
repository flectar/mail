//! Translating messages (#240): the bar above a message in a language the
//! user doesn't read, Translate in the message's menu, and Settings →
//! Translation. The core finds the language on the device and asks the
//! service (`flectar_mail_core::translate`). A translated message shows its
//! translation until the user goes back to the original, for as long as the
//! app runs.

use super::*;
use flectar_mail_core::Core;
use flectar_mail_core::error::CoreError;
use flectar_mail_core::models::TranslationSettings;
use flectar_mail_core::translate::{
    DEEPL, GOOGLE, LIBRETRANSLATE, LanguageChoice, MICROSOFT, MODEL, MessageTranslation,
    ReaderLanguages, TranslationError,
};
use slint::SharedString;

pub(crate) mod names;

/// The services in Settings' order, after None.
const SERVICES: [&str; 5] = [DEEPL, MICROSOFT, GOOGLE, LIBRETRANSLATE, MODEL];

/// The services Settings lists after None, those this build has.
fn services() -> impl Iterator<Item = &'static str> {
    SERVICES
        .into_iter()
        .filter(|service| flectar_mail_core::translate::offered(service))
}

/// What the bar knows of the open message.
#[derive(Default)]
struct Open {
    message_id: Option<i64>,
    /// Its language, as the device found it.
    language: Option<String>,
    /// The bar offers to translate it.
    offer: bool,
    /// Its language was asked for.
    asked: bool,
}

/// A message shown translated.
struct Shown {
    html: String,
    source: Option<String>,
    target: String,
    /// The service left out parts, which are in the original.
    partial: bool,
    google: bool,
}

struct Env {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
    /// What each reader's bar knows of the message it shows.
    static OPEN: PerReader<Open> = const { PerReader::new() };
    /// The translations under way, by message. They go on while their message
    /// isn't open.
    static RUNNING: RefCell<HashMap<i64, tokio::task::AbortHandle>> =
        RefCell::new(HashMap::new());
    /// Messages shown translated in this session.
    static SHOWN: RefCell<HashMap<i64, Shown>> = RefCell::new(HashMap::new());
    /// The app's language, as `apply_language` chose it, and whether the user
    /// chose it rather than the system.
    static APP_LANGUAGE: RefCell<(String, bool)> = RefCell::new(("en".to_owned(), false));
    /// Settings' Translate into choices: the language tags, "" first for the
    /// app's language.
    static TARGETS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The settings as last loaded.
    static SETTINGS: RefCell<TranslationSettings> = RefCell::new(TranslationSettings::default());
    /// Counts the times the settings were asked for or changed. An answer to
    /// an earlier time comes too late and changes nothing.
    static ASKED: Cell<u64> = const { Cell::new(0) };
    /// The composer's Translate dialog's languages, as language tags.
    static DRAFT_TARGETS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn core(state: &Rc<RefCell<InboxState>>) -> Option<Arc<Core>> {
    state.borrow().core.as_ref().map(|core| core.file_core())
}

/// The languages the user reads: the app's, and the system's, as Firefox
/// counts them. Translations go into the app's language when the user chose
/// it, else into the system's first language.
fn reader_languages() -> ReaderLanguages {
    let (app_language, chosen) = APP_LANGUAGE.with_borrow(Clone::clone);
    reader_languages_for(app_language, chosen, crate::platform::system_languages())
}

fn reader_languages_for(
    app_language: String,
    chosen: bool,
    system: Vec<String>,
) -> ReaderLanguages {
    let fallback_target = if chosen {
        app_language.clone()
    } else {
        system
            .first()
            .cloned()
            .unwrap_or_else(|| app_language.clone())
    };
    let mut reading = vec![app_language];
    reading.extend(system);
    ReaderLanguages {
        reading,
        fallback_target: fallback_target.replace('_', "-"),
    }
}

fn app_language() -> String {
    APP_LANGUAGE.with_borrow(|(language, _)| language.clone())
}

/// What went wrong, as the bar and Settings name it, with what the service
/// said when that's all there is.
pub(super) fn failure(error: &CoreError) -> (&'static str, String) {
    match error {
        CoreError::Translation(error) => match error {
            TranslationError::NotSetUp => ("not-set-up", String::new()),
            TranslationError::KeyRefused => ("key", String::new()),
            TranslationError::QuotaUsed => ("quota", String::new()),
            TranslationError::TooMany => ("busy", String::new()),
            TranslationError::Unreachable => ("offline", String::new()),
            TranslationError::BadAddress => ("address", String::new()),
            TranslationError::TooLong => ("long", String::new()),
            TranslationError::SameLanguage => ("same", String::new()),
            TranslationError::Partial => ("partial", String::new()),
            TranslationError::Service(message) => ("service", message.clone()),
        },
        CoreError::Offline => ("offline", String::new()),
        CoreError::CredentialStoreUnavailable(_) => ("keyring", String::new()),
        other => ("service", other.to_string()),
    }
}

/// The app's language changed: names follow it.
pub(super) fn language_changed(app: &AppWindow, language: &str, chosen: bool) {
    APP_LANGUAGE.set((language.to_owned(), chosen));
    for key in OPEN.with(PerReader::keys) {
        let Some(reader) = key.host(&app.as_weak()).and_then(|host| host.upgrade()) else {
            continue;
        };
        let (open_language, message_id) = OPEN.with(|open| {
            open.with(key, |open| {
                open.map(|open| (open.language.clone(), open.message_id))
                    .unwrap_or_default()
            })
        });
        let ui = reader.global::<Translation>();
        ui.set_language_name(
            open_language
                .map(|tag| names::name(language, &tag, ""))
                .unwrap_or_default()
                .into(),
        );
        let shown = message_id.and_then(|id| {
            SHOWN.with_borrow(|shown| shown.get(&id).map(|shown| shown.target.clone()))
        });
        if let Some(target) = shown {
            ui.set_target_name(names::name(language, &target, "").into());
        }
    }
    project_settings(app);
}

/// The translated body of a message shown translated, for the reader.
pub(super) fn shown_html(message_id: i64) -> Option<String> {
    SHOWN.with_borrow(|shown| shown.get(&message_id).map(|shown| shown.html.clone()))
}

/// Whether the message shows a translation that Google Translate made.
pub(super) fn by_google(message_id: i64) -> bool {
    SHOWN.with_borrow(|shown| shown.get(&message_id).is_some_and(|shown| shown.google))
}

/// Every message was deleted, and new ones get their numbers. A translation
/// under way stops and changes nothing any more.
pub(super) fn forget_messages() {
    for task in RUNNING.take().into_values() {
        task.abort();
    }
    SHOWN.take();
}

/// The message a reader's bar is about.
fn open_message(key: ReaderKey) -> Option<i64> {
    OPEN.with(|open| open.with(key, |open| open.and_then(|open| open.message_id)))
}

/// The reader shows `message`: the bar follows it. Its language is found
/// once its body is here.
pub(super) fn project(reader: &ReaderRef, message: &MailMessage) {
    let key = reader.key();
    let id = i64::from(message.id);
    if open_message(key) == Some(id) {
        let ask = !message.body_pending
            && OPEN.with(|open| {
                open.with(key, |open| {
                    open.is_some_and(|open| !std::mem::replace(&mut open.asked, true))
                })
            });
        if ask {
            ask_offer(key, id);
        }
        return;
    }
    OPEN.with(|open| {
        open.set(
            key,
            Open {
                message_id: Some(id),
                asked: !message.body_pending,
                ..Open::default()
            },
        );
    });
    let ui = reader.global::<Translation>();
    ui.set_language_name("".into());
    ui.set_always(false);
    let shown = SHOWN.with_borrow(|shown| {
        let shown = shown.get(&id)?;
        Some((shown.target.clone(), shown.partial, shown.google))
    });
    if let Some((target, ..)) = &shown {
        ui.set_target_name(names::name(&app_language(), target, "").into());
    }
    ui.set_partial(shown.as_ref().is_some_and(|(_, partial, _)| *partial));
    ui.set_google_attribution(shown.as_ref().is_some_and(|(.., google)| *google));
    let state = match shown {
        _ if RUNNING.with_borrow(|running| running.contains_key(&id)) => "translating",
        Some((_, true, _)) => "partial",
        Some(_) => "shown",
        None => "",
    };
    ui.set_state(state.into());
    if message.body_pending {
        return;
    }
    ask_offer(key, id);
}

/// No message is open.
pub(super) fn clear(reader: &ReaderRef) {
    OPEN.with(|open| open.remove(reader.key()));
    let ui = reader.global::<Translation>();
    ui.set_partial(false);
    ui.set_google_attribution(false);
    ui.set_state("".into());
}

/// A reader's window closed.
#[cfg(desktop)]
pub(super) fn forget(key: ReaderKey) {
    OPEN.with(|open| open.remove(key));
}

/// The reader `key`, while its window is open.
fn reader_of(key: ReaderKey) -> Option<ReaderRef> {
    ENV.with_borrow(|env| {
        env.as_ref()
            .and_then(|env| key.host(&env.app))
            .and_then(|host| host.upgrade())
    })
}

/// The readers that have the message open.
fn readers_of(message_id: i64) -> Vec<ReaderRef> {
    OPEN.with(PerReader::keys)
        .into_iter()
        .filter(|key| open_message(*key) == Some(message_id))
        .filter_map(reader_of)
        .collect()
}

fn ask_offer(key: ReaderKey, message_id: i64) {
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let app = env.app.clone();
        let languages = reader_languages();
        env.runtime.spawn(async move {
            let offer = core.translation_offer(message_id, languages).await;
            let always = core
                .translation_settings()
                .await
                .map(|settings| settings.always)
                .unwrap_or_default();
            let _ = app.upgrade_in_event_loop(move |_| {
                let Ok(offer) = offer else { return };
                if open_message(key) != Some(message_id) {
                    return;
                }
                let Some(reader) = reader_of(key) else { return };
                OPEN.with(|open| {
                    open.with(key, |open| {
                        if let Some(open) = open {
                            open.language = offer.language.clone();
                            open.offer = offer.offer;
                        }
                    });
                });
                let ui = reader.global::<Translation>();
                let name = offer
                    .language
                    .as_deref()
                    .map(|tag| names::name(&app_language(), tag, ""))
                    .unwrap_or_default();
                ui.set_language_name(name.into());
                ui.set_always(
                    offer
                        .language
                        .as_ref()
                        .is_some_and(|language| always.contains(language)),
                );
                if ui.get_state() != "" {
                    return;
                }
                if offer.automatic {
                    translate(message_id, false);
                } else if offer.offer {
                    ui.set_state("offer".into());
                }
            });
        });
    });
}

/// Shows the message again, translated or not.
fn render_again(reader: &ReaderRef) {
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        crate::reader_host::show_again(reader, &env.state, &env.runtime);
    });
}

/// Translates the message, as the user `asked` or by itself. Every reader
/// that has it open shows that.
fn translate(message_id: i64, asked: bool) {
    if RUNNING.with_borrow(|running| running.contains_key(&message_id)) {
        return;
    }
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        if asked {
            core.ask_for_credentials_again();
        }
        let weak = env.app.clone();
        let languages = reader_languages();
        let task = env.runtime.spawn(async move {
            let result = core.translate_message(message_id, languages).await;
            let task = tokio::task::id();
            let _ = weak.upgrade_in_event_loop(move |_| ended(message_id, task, result));
        });
        RUNNING.with_borrow_mut(|running| running.insert(message_id, task.abort_handle()));
        for reader in readers_of(message_id) {
            reader
                .global::<Translation>()
                .set_state("translating".into());
        }
    });
}

/// What translates the message.
#[cfg(test)]
pub(super) fn under_way(message_id: i64) -> Option<tokio::task::AbortHandle> {
    RUNNING.with_borrow(|running| running.get(&message_id).cloned())
}

/// `task` translates the message.
#[cfg(test)]
pub(super) fn runs(message_id: i64, task: tokio::task::AbortHandle) {
    RUNNING.with_borrow_mut(|running| running.insert(message_id, task));
}

/// Stops translating the message. What is translated so far is kept for the
/// next try.
fn cancel(message_id: i64) {
    let Some(task) = RUNNING.with_borrow_mut(|running| running.remove(&message_id)) else {
        return;
    };
    task.abort();
    for reader in readers_of(message_id) {
        let known = OPEN.with(|open| {
            open.with(reader.key(), |open| {
                open.is_some_and(|open| open.language.is_some())
            })
        });
        let ui = reader.global::<Translation>();
        // What was translated before stays shown. Otherwise the way to
        // translate it stays where its language is known, and the message's
        // menu has it anyway.
        let state = match (ui.get_partial(), known) {
            (true, _) => "partial",
            (false, true) => "offer",
            (false, false) => "",
        };
        ui.set_state(state.into());
    }
}

/// `task` came to its end. One that was cancelled may have done so already
/// and changes nothing any more.
pub(super) fn ended(
    message_id: i64,
    task: tokio::task::Id,
    result: Result<MessageTranslation, CoreError>,
) {
    let ours = RUNNING.with_borrow_mut(|running| {
        let ours = running
            .get(&message_id)
            .is_some_and(|other| other.id() == task);
        if ours {
            running.remove(&message_id);
        }
        ours
    });
    if ours {
        shown(message_id, result);
    }
}

/// Every reader that has the message open shows what became of it.
pub(super) fn shown(message_id: i64, result: Result<MessageTranslation, CoreError>) {
    let readers = readers_of(message_id);
    let failed = |kind: &str, detail: &str| {
        for reader in &readers {
            let ui = reader.global::<Translation>();
            ui.set_failure(kind.into());
            ui.set_detail(detail.into());
            ui.set_state("failed".into());
        }
    };
    match result {
        Ok(translation) => {
            let html = match (translation.html, translation.text) {
                (Some(html), _) => html,
                (None, Some(text)) => {
                    crate::mail::text_to_html_in(&text, translation.right_to_left)
                }
                (None, None) => {
                    failed("service", "");
                    return;
                }
            };
            let google = translation.service == GOOGLE;
            SHOWN.with_borrow_mut(|shown| {
                shown.insert(
                    message_id,
                    Shown {
                        html,
                        source: translation.source.clone(),
                        target: translation.target.clone(),
                        partial: translation.partial,
                        google,
                    },
                )
            });
            let language = app_language();
            for reader in &readers {
                let ui = reader.global::<Translation>();
                if let Some(source) = &translation.source {
                    OPEN.with(|open| {
                        open.with(reader.key(), |open| {
                            if let Some(open) = open {
                                open.language.get_or_insert_with(|| source.clone());
                            }
                        });
                    });
                    ui.set_language_name(names::name(&language, source, "").into());
                }
                ui.set_target_name(names::name(&language, &translation.target, "").into());
                ui.set_partial(translation.partial);
                ui.set_google_attribution(google);
                let state = if translation.partial {
                    "partial"
                } else {
                    "shown"
                };
                ui.set_state(state.into());
                render_again(reader);
            }
        }
        Err(error) => {
            let (kind, detail) = failure(&error);
            failed(kind, &detail);
        }
    }
}

fn show_original(reader: &ReaderRef) {
    let Some(message_id) = open_message(reader.key()) else {
        return;
    };
    // The missing parts may be on their way.
    cancel(message_id);
    let source = SHOWN.with_borrow_mut(|shown| shown.remove(&message_id));
    let known = source.is_some_and(|shown| shown.source.is_some());
    for reader in readers_of(message_id) {
        let offer =
            OPEN.with(|open| open.with(reader.key(), |open| open.is_some_and(|open| open.offer)));
        // The way to translate it again stays where the translation was.
        let state = if offer || known { "offer" } else { "" };
        let ui = reader.global::<Translation>();
        ui.set_partial(false);
        ui.set_google_attribution(false);
        ui.set_state(state.into());
        render_again(&reader);
    }
}

fn choose(reader: &ReaderRef, choice: &str) {
    let key = reader.key();
    let Some((message_id, Some(language))) = OPEN.with(|open| {
        open.with(key, |open| {
            open.and_then(|open| open.message_id.map(|id| (id, open.language.clone())))
        })
    }) else {
        return;
    };
    let choice = match choice {
        "always" => LanguageChoice::Always,
        "never" => LanguageChoice::Never,
        _ => LanguageChoice::Ask,
    };
    let ui = reader.global::<Translation>();
    ui.set_always(choice == LanguageChoice::Always);
    match choice {
        // Firefox translates the page as its language goes on the list.
        LanguageChoice::Always if ui.get_state() == "offer" => translate(message_id, true),
        LanguageChoice::Never if ui.get_state() == "offer" => ui.set_state("".into()),
        _ => {}
    }
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let result = core.set_language_choice(language, choice).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                if let Err(error) = result {
                    crate::undo::tell(
                        &app,
                        UiMessage::detail("Could not save the translation setting: {}", error),
                    );
                }
                refresh();
            });
        });
    });
}

// ---- The composer ---------------------------------------------------------

/// A translation service is set up, so the composer offers to translate: a
/// model needs the AI server set up too.
pub(super) fn ready() -> bool {
    SETTINGS.with_borrow(|settings| match settings.service.as_str() {
        MODEL => crate::ai_features::ready(),
        service => flectar_mail_core::translate::offered(service),
    })
}

/// Google Translate is the service set up, which what starts a translation
/// says.
pub(super) fn with_google() -> bool {
    SETTINGS.with_borrow(|settings| settings.service == GOOGLE)
        && flectar_mail_core::translate::offered(GOOGLE)
}

/// `service` is chosen in Settings, as the windows hear of it.
#[cfg(test)]
pub(super) fn chosen_for_test(app: &AppWindow, service: &str) {
    SETTINGS.with_borrow_mut(|settings| settings.service = service.to_owned());
    project_settings(app);
    crate::composer::services_changed();
}

/// The composer's Translate dialog's choices: the service's languages by name,
/// with the one a message was last translated into chosen, else the language
/// of the message a reply answers.
pub(super) fn draft_choices(
    targets: Vec<(String, String)>,
    last: &str,
    answered: Option<&str>,
) -> (Vec<SharedString>, i32) {
    let language = app_language();
    let named = names::menu_names(&language, targets);
    let position = |wanted: &str| {
        named
            .iter()
            .position(|(code, _)| code.eq_ignore_ascii_case(wanted))
            .or_else(|| {
                let primary = wanted.split(['-', '_']).next().unwrap_or_default();
                named.iter().position(|(code, _)| {
                    code.split(['-', '_'])
                        .next()
                        .is_some_and(|code| code.eq_ignore_ascii_case(primary))
                })
            })
    };
    let index = Some(last)
        .filter(|last| !last.is_empty())
        .and_then(position)
        .or_else(|| answered.and_then(position))
        .unwrap_or(0);
    let names = named
        .iter()
        .map(|(_, name)| SharedString::from(name.as_str()))
        .collect();
    DRAFT_TARGETS.set(named.into_iter().map(|(code, _)| code).collect());
    (names, i32::try_from(index).unwrap_or(0))
}

/// The language tag of the composer dialog's choice `index`.
pub(super) fn draft_target(index: i32) -> Option<String> {
    let index = usize::try_from(index).ok()?;
    DRAFT_TARGETS.with_borrow(|targets| targets.get(index).cloned())
}

/// The language the last message was translated into, as the composer's dialog names it.
pub(super) fn draft_target_name() -> String {
    let target = SETTINGS.with_borrow(|settings| settings.compose_target.clone());
    names::menu_name(&app_language(), &target, &target)
}

/// Remembers the language a message was translated into, for the next one.
pub(super) fn remember_draft_target(target: &str) {
    if SETTINGS.with_borrow(|settings| settings.compose_target == target) {
        return;
    }
    let target = target.to_owned();
    save_settings_quietly(move |settings| settings.compose_target = target);
}

// ---- Settings → Translation -----------------------------------------------

/// The lists as Settings shows them, named in the app's language.
fn languages(tags: &[String]) -> ModelRc<TranslationLanguage> {
    let language = app_language();
    let mut list: Vec<TranslationLanguage> = tags
        .iter()
        .map(|tag| TranslationLanguage {
            code: tag.as_str().into(),
            name: names::menu_name(&language, tag, "").into(),
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    ModelRc::new(VecModel::from(list))
}

/// Settings shows what the core has.
fn project_settings(app: &AppWindow) {
    let settings = SETTINGS.with_borrow(Clone::clone);
    let ui = app.global::<Translation>();
    let index = services()
        .position(|service| service == settings.service)
        .map_or(0, |index| index + 1);
    ui.set_service_index(i32::try_from(index).unwrap_or(0));
    ui.set_libretranslate_url(settings.libretranslate_url.as_str().into());
    ui.set_microsoft_region(settings.microsoft_region.as_str().into());
    ui.set_with_google(with_google());
    for key in OPEN.with(PerReader::keys) {
        if let Some(reader) = key.host(&app.as_weak()).and_then(|host| host.upgrade()) {
            reader
                .global::<Translation>()
                .set_with_google(with_google());
        }
    }
    ui.set_offer(settings.offer);
    ui.set_always_languages(languages(&settings.always));
    ui.set_never_languages(languages(&settings.never));
}

/// The service's languages by name, and which of the choices is `chosen`, 0
/// being the app's language. A chosen one the service doesn't list, or whose
/// list isn't here, has a row as well: messages are translated into it.
fn target_rows(
    language: &str,
    targets: Vec<(String, String)>,
    chosen: &str,
) -> (Vec<(String, String)>, usize) {
    let mut named = names::menu_names(language, targets);
    if chosen.is_empty() {
        return (named, 0);
    }
    let name = names::menu_name(language, chosen, chosen);
    // Services write the same language in different ways.
    let index = named
        .iter()
        .position(|(code, _)| code.eq_ignore_ascii_case(chosen))
        .or_else(|| named.iter().position(|(_, other)| *other == name))
        .unwrap_or_else(|| {
            let index = named.partition_point(|(_, other)| *other < name);
            named.insert(index, (chosen.to_owned(), name));
            index
        });
    (named, index + 1)
}

/// Settings' Translate into choices: the app's language first, then the
/// service's languages by name.
fn project_targets(app: &AppWindow, targets: Vec<(String, String)>) {
    let language = app_language();
    let fallback = reader_languages().fallback_target;
    let chosen = SETTINGS.with_borrow(|settings| settings.target.clone());
    let (named, index) = target_rows(&language, targets, &chosen);
    let first = translated(
        app,
        &UiMessage::detail(
            "Automatic ({})",
            names::menu_name(&language, &fallback, &fallback),
        ),
    );
    let mut choices: Vec<SharedString> = vec![first];
    choices.extend(
        named
            .iter()
            .map(|(_, name)| SharedString::from(name.as_str())),
    );
    TARGETS.set(
        std::iter::once(String::new())
            .chain(named.into_iter().map(|(code, _)| code))
            .collect(),
    );
    let ui = app.global::<Translation>();
    ui.set_target_choices(ModelRc::new(VecModel::from(choices)));
    ui.set_target_index(i32::try_from(index).unwrap_or(0));
}

/// A new time the settings are asked for or changed.
fn ask() -> u64 {
    ASKED.set(ASKED.get() + 1);
    ASKED.get()
}

pub(super) fn refresh() {
    let asked = ask();
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let Ok(settings) = core.translation_settings().await else {
                return;
            };
            let service = settings.service.clone();
            // The keyring can stay locked, or ask the user first, and the
            // settings don't wait for that.
            let shown = weak.clone();
            let _ = shown.upgrade_in_event_loop(move |app| {
                if ASKED.get() == asked {
                    SETTINGS.set(settings);
                    project_settings(&app);
                    crate::composer::services_changed();
                }
            });
            let key_saved = if service.is_empty() {
                Ok(false)
            } else {
                core.translation_key_saved(service.clone()).await
            };
            // The service may take a while to answer, or not do so at all.
            let _ = weak.upgrade_in_event_loop(move |app| {
                if ASKED.get() != asked {
                    return;
                }
                let ui = app.global::<Translation>();
                ui.set_key_unknown(key_saved.is_err());
                ui.set_key_saved(key_saved.unwrap_or(false));
            });
            let targets = if service.is_empty() {
                Vec::new()
            } else {
                core.translation_targets()
                    .await
                    .map(|targets| {
                        targets
                            .into_iter()
                            .map(|target| (target.code, target.name))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                if ASKED.get() == asked {
                    project_targets(&app, targets);
                }
            });
        });
    });
}

/// Saves the settings as `change` leaves them, without showing them again.
fn save_settings_quietly(change: impl FnOnce(&mut TranslationSettings)) {
    let mut settings = SETTINGS.with_borrow(Clone::clone);
    change(&mut settings);
    SETTINGS.set(settings.clone());
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        env.runtime.spawn(async move {
            if let Err(error) = core.set_translation_settings(settings).await {
                tracing::warn!(%error, "saving the translation settings failed");
            }
        });
    });
}

/// The core is ready: the settings come in, without asking any service.
pub(super) fn core_ready(core: Arc<Core>) {
    ask();
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let Ok(settings) = core.translation_settings().await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                SETTINGS.set(settings);
                project_settings(&app);
                project_targets(&app, Vec::new());
            });
        });
    });
}

/// Saves the settings as `change` leaves them, then shows them.
fn save_settings(change: impl FnOnce(&mut TranslationSettings)) {
    ask();
    let mut settings = SETTINGS.with_borrow(Clone::clone);
    change(&mut settings);
    SETTINGS.set(settings.clone());
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let result = core.set_translation_settings(settings).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                if let Err(error) = result {
                    crate::undo::tell(
                        &app,
                        UiMessage::detail("Could not save the translation setting: {}", error),
                    );
                }
                refresh();
            });
        });
    });
}

/// Saves the service's address and a newly typed key, then asks the
/// service for its languages, which tells whether it works.
fn save_service(app: &AppWindow, key: String) {
    ask();
    let ui = app.global::<Translation>();
    let url = ui.get_libretranslate_url().trim().to_owned();
    let region = ui.get_microsoft_region().trim().to_owned();
    let mut settings = SETTINGS.with_borrow(Clone::clone);
    settings.libretranslate_url = url;
    settings.microsoft_region = region;
    SETTINGS.set(settings.clone());
    ui.set_settings_state("saving".into());
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let service = settings.service.clone();
            let mut result = core.set_translation_settings(settings).await;
            if result.is_ok() && !key.trim().is_empty() {
                result = core.set_translation_key(service, key).await;
            }
            let checked = match result {
                Ok(()) => core.check_translation_service().await,
                Err(error) => Err(error),
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<Translation>();
                match checked {
                    Ok(()) => {
                        ui.set_settings_state("ready".into());
                        ui.set_settings_failure("".into());
                        ui.set_settings_detail("".into());
                    }
                    Err(error) => {
                        let (kind, detail) = failure(&error);
                        ui.set_settings_state("failed".into());
                        ui.set_settings_failure(kind.into());
                        ui.set_settings_detail(detail.into());
                    }
                }
                refresh();
            });
        });
    });
}

fn remove_key() {
    let service = SETTINGS.with_borrow(|settings| settings.service.clone());
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = core(&env.state) else { return };
        let weak = env.app.clone();
        env.runtime.spawn(async move {
            let result = core.set_translation_key(service, String::new()).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                if let Err(error) = result {
                    crate::undo::tell(
                        &app,
                        UiMessage::detail("Could not remove the key: {}", error),
                    );
                }
                app.global::<Translation>().set_settings_state("".into());
                refresh();
            });
        });
    });
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Env {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    }));
    attach(&ReaderRef::main(app));
    let ui = app.global::<Translation>();
    ui.set_key_unknown(true);
    ui.set_google_offered(flectar_mail_core::translate::offered(GOOGLE));
    ui.on_refresh(refresh);
    let weak = app.as_weak();
    ui.on_choose_service(move |index| {
        let service = usize::try_from(index - 1)
            .ok()
            .and_then(|index| services().nth(index))
            .unwrap_or_default();
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<Translation>();
            ui.set_settings_state("".into());
            // What was known is of the service before.
            ui.set_key_saved(false);
            ui.set_key_unknown(true);
        }
        save_settings(|settings| settings.service = service.to_owned());
    });
    let weak = app.as_weak();
    ui.on_save(move |key| {
        if let Some(app) = weak.upgrade() {
            save_service(&app, key.to_string());
        }
    });
    ui.on_remove_key(remove_key);
    ui.on_choose_target(move |index| {
        let target = TARGETS.with_borrow(|targets| {
            usize::try_from(index)
                .ok()
                .and_then(|index| targets.get(index).cloned())
                .unwrap_or_default()
        });
        save_settings(|settings| settings.target = target);
    });
    ui.on_offer_toggled(|offer| save_settings(|settings| settings.offer = offer));
    ui.on_forget(|code| {
        let code = code.to_string();
        save_settings(|settings| {
            settings.always.retain(|tag| *tag != code);
            settings.never.retain(|tag| *tag != code);
        });
    });
}

/// Translate from the bar and menu of a reader.
pub(super) fn attach(reader: &ReaderRef) {
    let ui = reader.global::<Translation>();
    ui.set_with_google(with_google());
    let host = reader.host();
    ui.on_translate(move || {
        let Some(reader) = host.upgrade() else { return };
        if let Some(message_id) = open_message(reader.key()) {
            translate(message_id, true);
        }
    });
    let host = reader.host();
    ui.on_cancel(move || {
        let Some(reader) = host.upgrade() else { return };
        if let Some(message_id) = open_message(reader.key()) {
            cancel(message_id);
        }
    });
    let host = reader.host();
    ui.on_show_original(move || {
        if let Some(reader) = host.upgrade() {
            show_original(&reader);
        }
    });
    let host = reader.host();
    ui.on_choose(move |choice| {
        if let Some(reader) = host.upgrade() {
            choose(&reader, &choice);
        }
    });
    let host = reader.host();
    ui.on_open_settings(move || {
        if let Some(reader) = host.upgrade() {
            let app = reader.app();
            app.set_settings_tab("Translation".into());
            app.invoke_open_settings();
            reader.raise_main();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_follows_the_chosen_catalog_or_first_system_locale() {
        let system = vec!["en-US".to_owned(), "ar-MA".to_owned()];
        let chosen = reader_languages_for("ar".into(), true, system);
        assert_eq!(chosen.reading, ["ar", "en-US", "ar-MA"]);
        assert_eq!(chosen.fallback_target, "ar");
        let automatic = reader_languages_for("ar".into(), false, vec!["ar_EG".into()]);
        assert_eq!(automatic.fallback_target, "ar-EG");
        let english = reader_languages_for("en".into(), true, vec!["ar-EG".into()]);
        assert_eq!(english.fallback_target, "en");
    }

    #[test]
    fn a_closed_keyring_is_not_the_services_failure() {
        let closed = CoreError::CredentialStoreUnavailable("closed".into());
        assert_eq!(failure(&closed), ("keyring", String::new()));
    }

    #[test]
    fn the_chosen_language_has_a_row_whatever_the_service_lists() {
        let rows = |codes: &[&str], chosen: &str| {
            let targets = codes.iter().map(|code| (code.to_string(), String::new()));
            let (rows, index) = target_rows("en", targets.collect(), chosen);
            let names = rows.into_iter().map(|(_, name)| name).collect::<Vec<_>>();
            (names.join(", "), index)
        };
        let is = |names: &str, index| (names.to_owned(), index);
        assert_eq!(rows(&["fr", "de"], ""), is("French, German", 0));
        assert_eq!(rows(&["FR", "DE"], "de"), is("French, German", 2));
        assert_eq!(rows(&["fr", "nb"], "no"), is("French, Norwegian Bokmål", 2));
        assert_eq!(rows(&["fr", "es"], "de"), is("French, German, Spanish", 2));
        assert_eq!(rows(&[], "de"), is("German", 1));
    }
}
