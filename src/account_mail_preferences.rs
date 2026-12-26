//! Native account signature and OpenPGP controls.
use super::*;
use flectar_mail_core::tasks::SpawnTask as _;
use flectar_mail_core::{
    Core,
    mail_security::{MailSecurity, OpenedMessage},
    models::{
        AccountConfig, AccountSettings, AutomaticCopies, MessageFormat, SenderIdentity,
        SenderIdentitySource, Settings, Signature, SignatureDefaults,
    },
    sender_identities::{ManualIdentityPolicy, manual_identity_policy, sender_name_choosable},
};
use slint::SharedString;
use std::{cell::Cell, future::Future};

thread_local! {
    /// The account's sender addresses as Settings last listed them, which a
    /// search lists again from (#252).
    static IDENTITIES: RefCell<Option<Box<Listed>>> = const { RefCell::new(None) };
    /// The message each reader's OpenPGP view is of.
    static READ: PerReader<i64> = const { PerReader::new() };
}

/// An account's sender addresses as Settings lists them.
struct Listed {
    settings: AccountSettings,
    identities: Vec<SenderIdentity>,
    /// Whether the user chooses the name mail from the sign-in address goes
    /// out with, which Microsoft's servers choose themselves (#1219).
    sign_in_named: bool,
    /// The name the provider gives the sign-in address, which mail from it
    /// goes out with while the user has chosen none.
    provider_name: Option<String>,
}

/// An account's sender addresses, read again: its settings, the addresses,
/// and the name the provider gives the sign-in address.
type Senders = (AccountConfig, Vec<SenderIdentity>, Option<String>);

/// Async work is owned by a profile/account generation. A removed account or
/// replaced core must never receive a late settings or decrypted-content result.
#[derive(Clone)]
struct UiWork {
    runtime: tokio::runtime::Handle,
    generation: Rc<Cell<u64>>,
}
impl UiWork {
    fn spawn<T: Send + 'static>(
        &self,
        app: &AppWindow,
        busy: bool,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        apply: impl FnOnce(AppWindow, Result<T, String>) + 'static,
    ) {
        if busy {
            app.global::<AccountMailPreferences>().set_busy(true);
        }
        let weak = app.as_weak();
        let generation = self.generation.clone();
        let expected = generation.get();
        let task = self.runtime.spawn_task(work);
        let abort = task.abort_handle();
        if let Err(error) = slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
            if generation.get() != expected {
                return;
            }
            if let Some(app) = weak.upgrade() {
                if busy {
                    app.global::<AccountMailPreferences>().set_busy(false);
                }
                apply(app, result);
            }
        }) {
            abort.abort();
            let ui = app.global::<AccountMailPreferences>();
            if busy {
                ui.set_busy(false);
            }
            ui.set_status(error.to_string().into());
        }
    }
}

async fn preferences(
    core: &Core,
) -> Result<(Settings, Vec<flectar_mail_core::models::AccountConfig>), String> {
    let settings = core.get_settings().await.map_err(|e| e.to_string())?;
    let configs = core
        .list_account_configs()
        .await
        .map_err(|e| e.to_string())?;
    Ok((settings, configs))
}

fn core(state: &Rc<RefCell<InboxState>>) -> Option<Arc<Core>> {
    state
        .borrow()
        .core
        .as_ref()
        .map(|s| s.account_preferences_core())
}
fn status(app: &AppWindow, result: Result<(), String>, success: &str) {
    app.global::<AccountMailPreferences>()
        .set_status(match result {
            Ok(()) => success.into(),
            Err(e) => e.into(),
        });
}
/// A signature written in the composer was saved: Settings shows it, chosen, when it still
/// shows that signature's account.
pub(super) fn signature_saved(app: &AppWindow, saved: &Signature, settings: &Settings) {
    let ui = app.global::<AccountMailPreferences>();
    if i64::from(ui.get_account_id()) != saved.account_id {
        return;
    }
    project(app, settings, saved.account_id);
    let index = choices(settings, saved.account_id)
        .iter()
        .position(|signature| signature.id == saved.id);
    if let Some(index) = index {
        choose_signature(&ui, index as i32);
    }
    ui.set_status("Signature saved.".into());
}

/// Choose the signature new messages use to edit, else the account's first, if
/// it has any (#1507).
fn choose_first_signature(ui: &AccountMailPreferences<'_>) {
    let first = if ui.get_signatures().row_count() == 0 {
        -1
    } else {
        0
    };
    choose_signature(ui, first.max(ui.get_new_index() - 1));
}

/// Choose the signature at `index` of the account's to edit, or none for -1.
fn choose_signature(ui: &AccountMailPreferences<'_>, index: i32) {
    let signature = usize::try_from(index)
        .ok()
        .and_then(|index| ui.get_signatures().row_data(index))
        .unwrap_or_default();
    // A question about another signature asks no longer.
    if ui.get_editing_id() != signature.id {
        ui.set_asking_delete_signature(false);
    }
    ui.set_editing_index(index);
    ui.set_editing_id(signature.id);
    ui.set_signature_text(signature.text);
}

pub(super) fn choices(settings: &Settings, account_id: i64) -> Vec<Signature> {
    settings
        .signature_list
        .iter()
        .filter(|s| s.account_id == account_id)
        .cloned()
        .collect()
}
/// Show the account's signatures and which mail starts with them, with none
/// chosen to edit: after one is deleted, a second click on Delete must not
/// reach the next.
fn project(app: &AppWindow, settings: &Settings, account_id: i64) {
    let ui = app.global::<AccountMailPreferences>();
    let signatures = choices(settings, account_id);
    ui.set_signatures(ModelRc::new(VecModel::from(
        signatures
            .iter()
            .map(|s| SignatureChoice {
                id: s.id.clone().into(),
                name: s.name.clone().into(),
                text: crate::rich_compose::signature_preview(&s.html).into(),
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_signature_names(ModelRc::new(VecModel::from(
        signatures
            .iter()
            .map(|s| SharedString::from(&s.name))
            .collect::<Vec<_>>(),
    )));
    let mut names = vec![SharedString::from("No signature")];
    names.extend(signatures.iter().map(|s| SharedString::from(&s.name)));
    ui.set_default_names(ModelRc::new(VecModel::from(names)));
    let defaults = settings
        .signature_defaults
        .get(&account_id.to_string())
        .cloned()
        .unwrap_or_default();
    let index = |id: Option<String>| {
        signatures
            .iter()
            .position(|s| Some(&s.id) == id.as_ref())
            .map_or(0, |i| i as i32 + 1)
    };
    ui.set_new_index(index(defaults.new_id));
    ui.set_reply_index(index(defaults.reply_id));
    choose_signature(&ui, -1);
}

pub(super) fn identity_label(identity: &SenderIdentity) -> String {
    match identity
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) if !name.eq_ignore_ascii_case(&identity.email) => {
            format!("{name}  <{}>", identity.email)
        }
        _ => identity.email.clone(),
    }
}

/// Concrete addresses that may be offered as From. Wildcard identities are
/// authorizations shown in settings, not addresses.
fn verified_identities(identities: &[SenderIdentity]) -> Vec<SenderIdentity> {
    identities
        .iter()
        .filter(|identity| identity.is_selectable())
        .cloned()
        .collect()
}

fn identity_rows(
    identities: &[SenderIdentity],
    settings: &AccountSettings,
) -> Vec<SenderIdentityRow> {
    identities
        .iter()
        .map(|identity| {
            let own = settings
                .identity_copies
                .get(&identity.email.trim().to_lowercase());
            (identity, own)
        })
        .map(|(identity, own)| SenderIdentityRow {
            email: identity.email.clone().into(),
            name: identity
                .display_name
                .as_deref()
                .filter(|name| !name.trim().eq_ignore_ascii_case(&identity.email))
                .unwrap_or_default()
                .into(),
            reply_to: identity.reply_to_email.clone().unwrap_or_default().into(),
            primary: identity.is_primary,
            manual: identity.source == SenderIdentitySource::Manual,
            pending: !identity.is_verified(),
            wildcard: identity.is_wildcard(),
            delivery: identity.delivery_status.as_str().into(),
            error: identity.delivery_error.clone().unwrap_or_default().into(),
            cc: own
                .map(|own| automatic_copies::text(&own.cc))
                .unwrap_or_default()
                .into(),
            bcc: own
                .map(|own| automatic_copies::text(&own.bcc))
                .unwrap_or_default()
                .into(),
            provider_bcc: automatic_copies::text(&identity.bcc).into(),
        })
        .collect()
}

/// List the account's sender addresses that Settings' search matches, so
/// many at most (#252).
fn list_identities(ui: &AccountMailPreferences<'_>) {
    IDENTITIES.with_borrow(|listed| {
        let Some(Listed {
            settings,
            identities,
            ..
        }) = listed.as_deref()
        else {
            return;
        };
        let labels = identities
            .iter()
            .map(|identity| (identity_label(identity), identity.email.clone()))
            .collect::<Vec<_>>();
        let pairs = labels
            .iter()
            .map(|(label, email)| (label.as_str(), email.as_str()))
            .collect::<Vec<_>>();
        let (shown, matches) = sender_picker::matching(
            &pairs,
            &ui.get_sender_identity_query(),
            sender_picker::LISTED_AT_MOST,
        );
        let shown = shown
            .into_iter()
            .map(|index| identities[index].clone())
            .collect::<Vec<_>>();
        ui.set_sender_identity_rows(ModelRc::new(VecModel::from(identity_rows(
            &shown, settings,
        ))));
        ui.set_sender_identity_count(i32::try_from(identities.len()).unwrap_or(i32::MAX));
        ui.set_sender_identity_match_count(i32::try_from(matches).unwrap_or(i32::MAX));
    });
}

/// The copies every message written from the account starts with, as
/// Settings shows them (#252).
fn project_copies(ui: &AccountMailPreferences<'_>, copies: &AutomaticCopies) {
    ui.set_copies_cc(automatic_copies::text(&copies.cc).into());
    ui.set_copies_bcc(automatic_copies::text(&copies.bcc).into());
}

/// What Settings' Cc and Bcc fields `cc` and `bcc` hold, or why they hold
/// something else.
fn typed_copies(cc: &str, bcc: &str) -> Result<AutomaticCopies, String> {
    Ok(AutomaticCopies {
        cc: automatic_copies::parse(cc)?,
        bcc: automatic_copies::parse(bcc)?,
    })
}

fn policy_name(config: &AccountConfig) -> &'static str {
    match manual_identity_policy(config) {
        ManualIdentityPolicy::Any => "any",
        ManualIdentityPolicy::WithinWildcard => "wildcard",
        ManualIdentityPolicy::Never => "never",
    }
}

fn clear_sender_form(ui: &AccountMailPreferences<'_>) {
    ui.set_sender_form_email("".into());
    ui.set_sender_form_name("".into());
    ui.set_sender_form_name_error("".into());
    ui.set_sender_form_reply_to("".into());
    ui.set_sender_form_cc("".into());
    ui.set_sender_form_bcc("".into());
    ui.set_sender_form_editing(false);
    ui.set_sender_form_provider(false);
    ui.set_sender_form_sign_in(false);
    ui.set_sender_form_default_name("".into());
}

fn project_identities(
    app: &AppWindow,
    config: &AccountConfig,
    identities: &[SenderIdentity],
    provider_name: Option<&str>,
    refresh_warning: Option<&str>,
) {
    let ui = app.global::<AccountMailPreferences>();
    let verified = verified_identities(identities);
    let choices = verified
        .iter()
        .map(|identity| SenderIdentityChoice {
            email: identity.email.clone().into(),
            label: identity_label(identity).into(),
        })
        .collect::<Vec<_>>();
    ui.set_sender_identity_names(ModelRc::new(VecModel::from(
        choices
            .iter()
            .map(|identity| identity.label.clone())
            .collect::<Vec<_>>(),
    )));
    ui.set_sender_identities(ModelRc::new(VecModel::from(choices)));
    IDENTITIES.set(Some(Box::new(Listed {
        settings: config.settings.clone(),
        identities: identities.to_vec(),
        sign_in_named: sender_name_choosable(config),
        provider_name: provider_name.map(str::to_owned),
    })));
    list_identities(&ui);
    ui.set_sender_identity_policy(policy_name(config).into());
    ui.set_gmail_sender_identities(config.mail_protocol == MailProtocol::Gmail);
    let configured = config.settings.default_sender_email.as_deref();
    let index = configured
        .and_then(|email| {
            verified
                .iter()
                .position(|identity| identity.email.eq_ignore_ascii_case(email))
        })
        .or_else(|| {
            verified
                .iter()
                .position(|identity| identity.is_provider_default)
        })
        .or_else(|| verified.iter().position(|identity| identity.is_primary))
        .unwrap_or(0);
    ui.set_default_sender_index(i32::try_from(index).unwrap_or(0));
    let status = if let Some(warning) = refresh_warning {
        format!("Using cached identities: {warning}")
    } else {
        String::new()
    };
    ui.set_sender_identity_status(status.into());
}

/// Re-read identities after a local edit without another provider refresh.
async fn local_identities(core: &Core, account_id: i64) -> Result<Senders, String> {
    let identities = core
        .list_sender_identities(account_id)
        .await
        .map_err(|error| error.to_string())?;
    let provider_name = core
        .provider_sender_name(account_id)
        .await
        .map_err(|error| error.to_string())?;
    let config = core
        .list_account_configs()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|config| config.id == account_id)
        .ok_or_else(|| "the account is no longer connected".to_owned())?;
    Ok((config, identities, provider_name))
}

/// What Settings shows of an account once its provider was asked again for
/// its sender addresses.
struct Refreshed {
    settings: Settings,
    configs: Vec<AccountConfig>,
    identities: Vec<SenderIdentity>,
    /// The name the provider gives the sign-in address (#1219).
    provider_name: Option<String>,
    /// Why the addresses are the saved ones: the provider couldn't be asked.
    warning: Option<String>,
}

async fn refreshed_preferences(core: &Core, account_id: i64) -> Result<Refreshed, String> {
    let (identities, warning) = match core.refresh_sender_identities(account_id).await {
        Ok(identities) => (identities, None),
        Err(error) => (
            core.list_sender_identities(account_id)
                .await
                .map_err(|cached_error| cached_error.to_string())?,
            Some(error.to_string()),
        ),
    };
    let provider_name = core
        .provider_sender_name(account_id)
        .await
        .map_err(|error| error.to_string())?;
    let (settings, configs) = preferences(core).await?;
    Ok(Refreshed {
        settings,
        configs,
        identities,
        provider_name,
        warning,
    })
}

/// The composer reads saved identities so opening it never waits on the
/// network. Account sync keeps them current and submission re-validates the
/// chosen From address.
pub(super) async fn cached_preferences(
    core: &Core,
    account_id: i64,
) -> Result<(Settings, Vec<AccountConfig>, Vec<SenderIdentity>), String> {
    let identities = core
        .list_sender_identities(account_id)
        .await
        .map_err(|error| error.to_string())?;
    let (settings, configs) = preferences(core).await?;
    Ok((settings, configs, identities))
}

pub(super) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<AccountMailPreferences>();
    ui.set_desktop_supported(!cfg!(mobile));
    let tasks = UiWork {
        runtime: runtime.clone(),
        generation: Rc::new(Cell::new(0)),
    };
    let context_state = state.clone();
    let context_generation = tasks.generation.clone();
    let context = Rc::new(RefCell::new((
        core(state),
        state
            .borrow()
            .connected_accounts
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>(),
    )));
    let weak = app.as_weak();
    ui.on_context_changed(move || {
        let current_core = core(&context_state);
        let accounts = context_state
            .borrow()
            .connected_accounts
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>();
        let mut previous = context.borrow_mut();
        let same_core = match (&previous.0, &current_core) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same_core && previous.1 == accounts {
            return;
        }
        *previous = (current_core, accounts);
        context_generation.set(context_generation.get().wrapping_add(1));
        let Some(app) = weak.upgrade() else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        ui.set_busy(false);
        ui.set_account_id(-1);
        ui.set_account_label("".into());
        ui.set_signatures(ModelRc::default());
        ui.set_signature_names(ModelRc::default());
        ui.set_default_names(ModelRc::default());
        ui.set_sender_identities(ModelRc::default());
        ui.set_sender_identity_names(ModelRc::default());
        ui.set_default_sender_index(0);
        ui.set_sender_identity_status("".into());
        ui.set_sender_identity_rows(ModelRc::default());
        ui.set_sender_identity_policy("never".into());
        ui.set_gmail_sender_identities(false);
        clear_sender_form(&ui);
        choose_signature(&ui, -1);
        ui.set_fingerprint("".into());
        ui.set_recipient_keys("".into());
        ui.set_key_inventory("".into());
        ui.set_status("".into());
        ui.invoke_close_reader();
        // Messages being written keep their sender, signature and security as long as their
        // own account is there (`composer::accounts_changed`).
    });
    let weak = app.as_weak();
    let state_load = state.clone();
    let work = tasks.clone();
    ui.on_load(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state_load) else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        let (replies_core, replies_runtime) = (Arc::clone(&core), work.runtime.clone());
        work.spawn(
            &app,
            true,
            async move { refreshed_preferences(&core, i64::from(id)).await },
            move |app, result| {
                let ui = app.global::<AccountMailPreferences>();
                match result {
                    Ok(Refreshed {
                        settings,
                        configs,
                        identities,
                        provider_name,
                        warning,
                    }) => {
                        if let Some(config) = configs.iter().find(|c| c.id == i64::from(id)) {
                            ui.set_account_id(id);
                            ui.set_account_label(config.email.clone().into());
                            ui.set_status("".into());
                            ui.set_key_inventory("".into());
                            project(&app, &settings, config.id);
                            choose_first_signature(&ui);
                            clear_sender_form(&ui);
                            ui.set_sender_identity_query("".into());
                            project_identities(
                                &app,
                                config,
                                &identities,
                                provider_name.as_deref(),
                                warning.as_deref(),
                            );
                            project_copies(&ui, &config.settings.copies);
                            ui.set_message_format_index(i32::from(
                                config.settings.message_format == MessageFormat::PlainText,
                            ));
                            ui.set_plain_text_replies(config.settings.plain_text_replies);
                            ui.set_request_read_receipts(config.settings.request_read_receipts);
                            ui.set_reply_below_quote(config.settings.reply_below_quote);
                            ui.set_signature_separator(config.settings.signature_separator);
                            crate::auto_replies::load_tab(
                                &app,
                                &replies_runtime,
                                replies_core,
                                config,
                            );
                            let p = &config.settings.security;
                            ui.set_fingerprint(p.signing_fingerprint.clone().into());
                            ui.set_sign(p.sign_by_default);
                            ui.set_encrypt(p.require_encryption);
                            ui.set_recipient_keys(
                                p.recipient_keys
                                    .iter()
                                    .map(|(e, k)| format!("{e}={k}"))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                                    .into(),
                            );
                        }
                    }
                    Err(e) => ui.set_status(e.into()),
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_message_format = state.clone();
    let work = tasks.clone();
    ui.on_save_message_format(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_account_id() <= 0 {
            return;
        }
        let Some(core) = core(&state_message_format) else {
            return;
        };
        let account_id = i64::from(ui.get_account_id());
        let format = if ui.get_message_format_index() == 1 {
            MessageFormat::PlainText
        } else {
            MessageFormat::Formatted
        };
        let plain_text_replies = ui.get_plain_text_replies();
        work.spawn(
            &app,
            false,
            async move {
                core.set_account_message_format(account_id, format, plain_text_replies)
                    .await
                    .map_err(|error| error.to_string())
            },
            |app, result| {
                if let Err(error) = result {
                    app.global::<AccountMailPreferences>()
                        .set_status(error.into());
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_read_receipts = state.clone();
    let work = tasks.clone();
    ui.on_save_read_receipt_requests(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_account_id() <= 0 {
            return;
        }
        let Some(core) = core(&state_read_receipts) else {
            return;
        };
        let account_id = i64::from(ui.get_account_id());
        let request = ui.get_request_read_receipts();
        work.spawn(
            &app,
            false,
            async move {
                core.set_account_read_receipt_requests(account_id, request)
                    .await
                    .map_err(|error| error.to_string())
            },
            |app, result| {
                if let Err(error) = result {
                    app.global::<AccountMailPreferences>()
                        .set_status(error.into());
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_reply_below = state.clone();
    let work = tasks.clone();
    ui.on_save_reply_below_quote(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_account_id() <= 0 {
            return;
        }
        let Some(core) = core(&state_reply_below) else {
            return;
        };
        let account_id = i64::from(ui.get_account_id());
        let below = ui.get_reply_below_quote();
        work.spawn(
            &app,
            false,
            async move {
                core.set_account_reply_below_quote(account_id, below)
                    .await
                    .map_err(|error| error.to_string())
            },
            |app, result| {
                if let Err(error) = result {
                    app.global::<AccountMailPreferences>()
                        .set_status(error.into());
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_separator = state.clone();
    let work = tasks.clone();
    ui.on_save_signature_separator(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_account_id() <= 0 {
            return;
        }
        let Some(core) = core(&state_separator) else {
            return;
        };
        let account_id = i64::from(ui.get_account_id());
        let separator = ui.get_signature_separator();
        work.spawn(
            &app,
            false,
            async move {
                core.set_account_signature_separator(account_id, separator)
                    .await
                    .map_err(|error| error.to_string())
            },
            |app, result| {
                if let Err(error) = result {
                    app.global::<AccountMailPreferences>()
                        .set_status(error.into());
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_refresh_identities = state.clone();
    let work = tasks.clone();
    ui.on_refresh_sender_identities(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() <= 0 {
            return;
        }
        let account_id = i64::from(ui.get_account_id());
        let Some(core) = core(&state_refresh_identities) else {
            return;
        };
        core.ask_for_credentials_again();
        work.spawn(
            &app,
            true,
            async move { refreshed_preferences(&core, account_id).await },
            move |app, result| match result {
                Ok(Refreshed {
                    configs,
                    identities,
                    provider_name,
                    warning,
                    ..
                }) => {
                    if let Some(config) = configs.iter().find(|config| config.id == account_id) {
                        project_identities(
                            &app,
                            config,
                            &identities,
                            provider_name.as_deref(),
                            warning.as_deref(),
                        );
                        app.global::<AccountMailPreferences>()
                            .set_status("Sender identities refreshed.".into());
                    }
                }
                Err(error) => app
                    .global::<AccountMailPreferences>()
                    .set_status(error.into()),
            },
        );
    });
    let weak = app.as_weak();
    let state_sender_default = state.clone();
    let work = tasks.clone();
    ui.on_save_default_sender(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() <= 0 {
            return;
        }
        let Some(identity) = usize::try_from(ui.get_default_sender_index())
            .ok()
            .and_then(|index| ui.get_sender_identities().row_data(index))
        else {
            ui.set_status("Choose a verified sender identity.".into());
            return;
        };
        let account_id = i64::from(ui.get_account_id());
        let Some(core) = core(&state_sender_default) else {
            return;
        };
        work.spawn(
            &app,
            true,
            async move {
                core.set_default_sender_identity(account_id, identity.email.to_string())
                    .await
                    .map_err(|error| error.to_string())
            },
            |app, result| status(&app, result, "Default sender identity saved."),
        );
    });
    let weak = app.as_weak();
    let state_save_sender = state.clone();
    let work = tasks.clone();
    ui.on_save_sender_identity(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() <= 0 {
            return;
        }
        // The provider's name for an address isn't saved.
        if !ui.get_sender_form_provider() {
            let error = sender_name::error(&app, &ui.get_sender_form_name());
            let too_long = !error.is_empty();
            ui.set_sender_form_name_error(error);
            if too_long {
                return;
            }
        }
        let account_id = i64::from(ui.get_account_id());
        let Some(core) = core(&state_save_sender) else {
            return;
        };
        let email = ui.get_sender_form_email().to_string();
        let optional = |value: SharedString| {
            let value = value.trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let name = optional(ui.get_sender_form_name());
        let reply_to = optional(ui.get_sender_form_reply_to());
        let editing = ui.get_sender_form_editing();
        // An address the provider gives keeps its name and reply-to address.
        let provider = ui.get_sender_form_provider();
        // The sign-in address takes the name, or with none the provider's.
        let sign_in = ui.get_sender_form_sign_in();
        let copies = match typed_copies(&ui.get_sender_form_cc(), &ui.get_sender_form_bcc()) {
            Ok(copies) => copies,
            Err(error) => {
                ui.set_status(translated(
                    &app,
                    &UiMessage::detail("Could not save the copies: {}", error),
                ));
                return;
            }
        };
        work.spawn(
            &app,
            true,
            async move {
                let email = if provider {
                    email
                } else if sign_in {
                    core.set_sender_name(account_id, name)
                        .await
                        .map_err(|error| error.to_string())?;
                    email
                } else {
                    core.save_sender_identity(account_id, email, name, reply_to)
                        .await
                        .map_err(|error| error.to_string())?
                        .email
                };
                core.set_automatic_copies(account_id, Some(email), copies)
                    .await
                    .map_err(|error| error.to_string())?;
                local_identities(&core, account_id).await
            },
            move |app, result| {
                let ui = app.global::<AccountMailPreferences>();
                match result {
                    Ok((config, identities, provider_name)) => {
                        clear_sender_form(&ui);
                        project_identities(
                            &app,
                            &config,
                            &identities,
                            provider_name.as_deref(),
                            None,
                        );
                        if provider {
                            ui.set_status(translated(&app, &UiMessage::plain("Copies saved.")));
                        } else {
                            ui.set_status(
                                if editing {
                                    "Sender address saved."
                                } else {
                                    "Sender address added. It can now be chosen in the composer."
                                }
                                .into(),
                            );
                        }
                    }
                    Err(error) => ui.set_status(error.into()),
                }
            },
        );
    });
    let weak = app.as_weak();
    ui.on_edit_sender_identity(move |email| {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        let Some(row) = ui
            .get_sender_identity_rows()
            .iter()
            .find(|row| !row.wildcard && row.email == email)
        else {
            return;
        };
        // The sign-in address's field holds the name the user chose, which
        // a provider's later change doesn't replace (#1219). The provider's
        // name shows as what an empty field uses. Microsoft's servers name
        // the address themselves, so there it has only its copies.
        let sign_in = IDENTITIES.with_borrow(|listed| {
            listed
                .as_ref()
                .filter(|listed| row.primary && listed.sign_in_named)
                .map(|listed| {
                    let default = listed
                        .provider_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.eq_ignore_ascii_case(&row.email));
                    (
                        listed.settings.sender_name.clone().unwrap_or_default(),
                        default.unwrap_or_default().to_owned(),
                    )
                })
        });
        let named = sign_in.is_some();
        let (name, default_name) = sign_in.unwrap_or_else(|| (row.name.to_string(), String::new()));
        ui.set_sender_form_sign_in(named);
        ui.set_sender_form_provider(!row.manual && !named);
        ui.set_sender_form_email(row.email);
        ui.set_sender_form_name(name.into());
        ui.set_sender_form_name_error("".into());
        ui.set_sender_form_default_name(default_name.into());
        ui.set_sender_form_reply_to(row.reply_to);
        ui.set_sender_form_cc(row.cc);
        ui.set_sender_form_bcc(row.bcc);
        ui.set_sender_form_editing(true);
    });
    let weak = app.as_weak();
    ui.on_clear_sender_form(move || {
        if let Some(app) = weak.upgrade() {
            clear_sender_form(&app.global::<AccountMailPreferences>());
        }
    });
    let weak = app.as_weak();
    ui.on_sender_identity_search(move |_| {
        if let Some(app) = weak.upgrade() {
            list_identities(&app.global::<AccountMailPreferences>());
        }
    });
    let weak = app.as_weak();
    ui.on_default_sender_search(move |query| {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        let choices = ui
            .get_sender_identities()
            .iter()
            .map(|choice| (choice.label.to_string(), choice.email.to_string()))
            .collect::<Vec<_>>();
        let (rows, matches) = sender_picker::rows(&choices, &query);
        ui.set_default_sender_matches(ModelRc::new(VecModel::from(rows)));
        ui.set_default_sender_match_count(i32::try_from(matches).unwrap_or(i32::MAX));
    });
    let weak = app.as_weak();
    let state_copies = state.clone();
    let work = tasks.clone();
    ui.on_save_copies(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() <= 0 {
            return;
        }
        let account_id = i64::from(ui.get_account_id());
        let Some(core) = core(&state_copies) else {
            return;
        };
        let copies = match typed_copies(&ui.get_copies_cc(), &ui.get_copies_bcc()) {
            Ok(copies) => copies,
            Err(error) => {
                ui.set_status(translated(
                    &app,
                    &UiMessage::detail("Could not save the copies: {}", error),
                ));
                return;
            }
        };
        work.spawn(
            &app,
            true,
            async move {
                core.set_automatic_copies(account_id, None, copies)
                    .await
                    .map_err(|error| error.to_string())
            },
            move |app, result| {
                let ui = app.global::<AccountMailPreferences>();
                match result {
                    Ok(saved) => {
                        project_copies(&ui, &saved);
                        ui.set_status(translated(&app, &UiMessage::plain("Copies saved.")));
                    }
                    Err(error) => ui.set_status(translated(
                        &app,
                        &UiMessage::detail("Could not save the copies: {}", error),
                    )),
                }
            },
        );
    });
    let weak = app.as_weak();
    let state_remove_sender = state.clone();
    let work = tasks.clone();
    ui.on_remove_sender_identity(move |email| {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() <= 0 {
            return;
        }
        let account_id = i64::from(ui.get_account_id());
        let Some(core) = core(&state_remove_sender) else {
            return;
        };
        let email = email.to_string();
        work.spawn(
            &app,
            true,
            async move {
                core.remove_sender_identity(account_id, email)
                    .await
                    .map_err(|error| error.to_string())?;
                local_identities(&core, account_id).await
            },
            move |app, result| {
                let ui = app.global::<AccountMailPreferences>();
                match result {
                    Ok((config, identities, provider_name)) => {
                        if ui.get_sender_form_editing() {
                            clear_sender_form(&ui);
                        }
                        project_identities(
                            &app,
                            &config,
                            &identities,
                            provider_name.as_deref(),
                            None,
                        );
                        ui.set_status("Sender address removed.".into());
                    }
                    Err(error) => ui.set_status(error.into()),
                }
            },
        );
    });
    let weak = app.as_weak();
    ui.on_edit_signature(move |index| {
        let Some(app) = weak.upgrade() else { return };
        choose_signature(&app.global::<AccountMailPreferences>(), index);
    });
    let weak = app.as_weak();
    let state_open = state.clone();
    let work = tasks.clone();
    ui.on_open_signature(move |new| {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state_open) else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        let account_id = i64::from(ui.get_account_id());
        if new {
            crate::composer::edit_signature(&app, account_id, None);
            return;
        }
        let id = ui.get_editing_id().to_string();
        work.spawn(
            &app,
            true,
            async move { core.get_settings().await.map_err(|e| e.to_string()) },
            move |app, result| match result {
                Ok(settings) => {
                    if let Some(signature) = choices(&settings, account_id)
                        .into_iter()
                        .find(|signature| signature.id == id)
                    {
                        crate::composer::edit_signature(&app, account_id, Some(signature));
                    }
                }
                Err(e) => app.global::<AccountMailPreferences>().set_status(e.into()),
            },
        );
    });
    let weak = app.as_weak();
    let state_delete = state.clone();
    let work = tasks.clone();
    ui.on_delete_signature(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state_delete) else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        let id = i64::from(ui.get_account_id());
        let signature = ui.get_editing_id().to_string();
        work.spawn(
            &app,
            true,
            async move {
                core.delete_signature(id, signature)
                    .await
                    .map_err(|e| e.to_string())?;
                core.get_settings().await.map_err(|e| e.to_string())
            },
            move |app, result| match result {
                Ok(settings) => {
                    project(&app, &settings, id);
                    status(
                        &app,
                        Ok(()),
                        "Signature deleted; affected defaults cleared.",
                    );
                }
                Err(e) => status(&app, Err(e), ""),
            },
        );
    });
    let weak = app.as_weak();
    let state_defaults = state.clone();
    let work = tasks.clone();
    ui.on_save_defaults(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state_defaults) else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        let id = |index: i32| {
            usize::try_from(index - 1)
                .ok()
                .and_then(|i| ui.get_signatures().row_data(i))
                .map(|s| s.id.to_string())
        };
        let account = i64::from(ui.get_account_id());
        let defaults = SignatureDefaults {
            new_id: id(ui.get_new_index()),
            reply_id: id(ui.get_reply_index()),
        };
        work.spawn(
            &app,
            true,
            async move {
                core.set_signature_defaults(account, defaults)
                    .await
                    .map_err(|e| e.to_string())
            },
            |app, result| status(&app, result, "Signature defaults saved."),
        );
    });
    let weak = app.as_weak();
    let state_security = state.clone();
    let work = tasks.clone();
    ui.on_save_security(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state_security) else {
            return;
        };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        let mut policy = MailSecurity {
            signing_fingerprint: ui.get_fingerprint().to_string(),
            sign_by_default: ui.get_sign(),
            require_encryption: ui.get_encrypt(),
            ..Default::default()
        };
        for line in ui
            .get_recipient_keys()
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let Some((email, key)) = line.split_once('=') else {
                ui.set_status("Use one email=full-fingerprint per line.".into());
                return;
            };
            if policy
                .recipient_keys
                .insert(email.trim().to_lowercase(), key.trim().to_owned())
                .is_some()
            {
                ui.set_status("Remove duplicate recipient addresses.".into());
                return;
            }
        }
        let id = i64::from(ui.get_account_id());
        work.spawn(
            &app,
            true,
            async move {
                core.set_mail_security(id, policy)
                    .await
                    .map_err(|e| e.to_string())
            },
            |app, result| status(&app, result, "OpenPGP settings saved."),
        );
    });
    register_keys_and_reader(app, state, &tasks);
}

fn show_message(
    ui: &AccountMailPreferences<'_>,
    message: OpenedMessage,
    memory: &Arc<std::sync::Mutex<Vec<u8>>>,
) {
    *memory.lock().unwrap() = message.mime;
    ui.set_reader_text(message.text.into());
    ui.set_reader_status(message.status.into());
    ui.set_reader_open(true);
}

/// Decrypt or verify the message `target` names, or while its conversation
/// loads, the newest one. Returns which message that is as well.
async fn read_openpgp(
    core: &Core,
    target: crate::mail::MailTarget,
) -> (Option<i64>, Result<OpenedMessage, String>) {
    let message_id = match target {
        crate::mail::MailTarget::Message { id, .. } => id,
        crate::mail::MailTarget::Thread(thread_id)
        | crate::mail::MailTarget::Drafts(thread_id)
        | crate::mail::MailTarget::Scheduled(thread_id) => {
            match core.get_latest_thread_body(thread_id).await {
                Ok(newest) => newest.id,
                Err(e) => return (None, Err(e.to_string())),
            }
        }
    };
    let opened = core.open_openpgp_message(message_id).await;
    (Some(message_id), opened.map_err(|e| e.to_string()))
}

/// Whether what was read of `message_id` still belongs on `reader`. When its
/// conversation arrived meanwhile and opened on another message, it closes.
fn keep_read(reader: &ReaderRef, state: &Rc<RefCell<InboxState>>, message_id: Option<i64>) -> bool {
    let Some(message_id) = message_id else {
        return true;
    };
    READ.with(|read| read.set(reader.key(), message_id));
    match crate::reader_host::shown_conversation_message(state, reader.key()) {
        Some(shown) => opened(reader, shown),
        None => true,
    }
}

/// `reader` shows message `id` of its conversation, so what was read of
/// another closes. Returns whether it stays.
pub(super) fn opened(reader: &ReaderRef, id: i64) -> bool {
    let stays = READ.with(|read| read.get(reader.key()).is_none_or(|read| read == id));
    if !stays {
        reader.preferences().invoke_close_reader();
    }
    stays
}

/// A reader's window closed.
#[cfg(desktop)]
pub(super) fn forget(key: ReaderKey) {
    READ.with(|read| read.remove(key));
}

fn register_keys_and_reader(app: &AppWindow, state: &Rc<RefCell<InboxState>>, tasks: &UiWork) {
    let memory = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let reader_generation = Rc::new(Cell::new(0_u64));
    let ui = app.global::<AccountMailPreferences>();
    let weak = app.as_weak();
    let work = tasks.clone();
    let opened = memory.clone();
    let generation = reader_generation.clone();
    ui.on_key_action(move |action| {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() || ui.get_account_id() < 0 { return; }
        let key = ui.get_fingerprint().to_string();
        let email = ui.get_account_label().to_string();
        let opened = opened.clone();
        let generation = generation.clone();
        let expected = generation.get();
        let failure = match action.as_str() {
            "import" => Some("Could not import an OpenPGP key"),
            "export" => Some("Could not export an OpenPGP key"),
            _ => None,
        };
        work.spawn(&app, true, async move { key_action(action.as_str(), &key, &email).await }, move |app, result| {
            let ui = app.global::<AccountMailPreferences>();
            match result {
                Ok(KeyResult::Generated(key)) => { ui.set_fingerprint(key.into()); ui.set_status("Key created. Back up your private key and revocation certificate in GnuPG, then save OpenPGP settings.".into()); }
                Ok(KeyResult::Inventory(text)) => {
                    ui.set_key_inventory(text.into());
                    ui.set_status("Keys loaded. Verify fingerprints before trusting recipient keys.".into());
                }
                Ok(KeyResult::Message(message)) if generation.get() == expected => show_message(&ui, message, &opened),
                Ok(KeyResult::Message(_)) => {},
                Ok(KeyResult::Done(text)) => ui.set_status(text.into()),
                Err(e) => {
                    if let Some(failure) = failure {
                        crate::ui_message::log_failure(failure, &e);
                    }
                    ui.set_status(e.into());
                }
            }
        });
    });
    let weak = app.as_weak();
    let work = tasks.clone();
    let state = state.clone();
    let opened = memory.clone();
    let generation = reader_generation.clone();
    ui.on_read_message(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(core) = core(&state) else { return };
        let Some(target) = crate::reader_host::shown_target(&state, ReaderKey::Main) else {
            return;
        };
        let selected_id = state.borrow().selected_id;
        let ui = app.global::<AccountMailPreferences>();
        if ui.get_busy() {
            return;
        }
        ui.set_reader_text("".into());
        ui.set_reader_status("Opening OpenPGP message…".into());
        ui.set_reader_open(true);
        *opened.lock().unwrap() = Vec::new();
        READ.with(|read| read.remove(ReaderKey::Main));
        let opened = opened.clone();
        let state = state.clone();
        let generation = generation.clone();
        let expected = generation.get();
        work.spawn(
            &app,
            true,
            async move { Ok(read_openpgp(&core, target).await) },
            move |app, result| {
                if generation.get() != expected || state.borrow().selected_id != selected_id {
                    return;
                }
                let (message_id, result) = match result {
                    Ok(read) => read,
                    Err(e) => (None, Err(e)),
                };
                if !keep_read(&ReaderRef::main(&app), &state, message_id) {
                    return;
                }
                match result {
                    Ok(message) => {
                        show_message(&app.global::<AccountMailPreferences>(), message, &opened)
                    }
                    Err(e) => app
                        .global::<AccountMailPreferences>()
                        .set_reader_status(e.into()),
                }
            },
        );
    });
    let memory_close = memory.clone();
    let weak = app.as_weak();
    let generation = reader_generation.clone();
    ui.on_close_reader(move || {
        READ.with(|read| read.remove(ReaderKey::Main));
        generation.set(generation.get().wrapping_add(1));
        *memory_close.lock().unwrap() = Vec::new();
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<AccountMailPreferences>();
            ui.set_reader_open(false);
            ui.set_reader_text("".into());
            ui.set_reader_status("".into());
        }
    });
    let weak = app.as_weak();
    let work = tasks.clone();
    ui.on_export_message(move || {
        let Some(app) = weak.upgrade() else { return };
        if app.global::<AccountMailPreferences>().get_busy() {
            return;
        }
        let data = memory.lock().unwrap().clone();
        if data.is_empty() {
            return;
        }
        let generation = reader_generation.clone();
        let expected = generation.get();
        work.spawn(&app, true, export_message(data), move |app, result| {
            if generation.get() == expected
                && let Err(e) = result
            {
                app.global::<AccountMailPreferences>()
                    .set_reader_status(e.into());
            }
        });
    });
}

// Mobile keeps the shared UI result interface, but key actions return an
// unsupported-platform error until a native OpenPGP backend is available.
#[cfg_attr(mobile, allow(dead_code))]
enum KeyResult {
    Generated(String),
    Inventory(String),
    Message(OpenedMessage),
    Done(String),
}
#[cfg(desktop)]
async fn key_action(action: &str, fingerprint: &str, email: &str) -> Result<KeyResult, String> {
    let gpg = flectar_mail_core::mail_security::Gpg::default();
    match action {
        "generate" => gpg
            .generate_key(email)
            .await
            .map(KeyResult::Generated)
            .map_err(|e| e.to_string()),
        "list" => {
            let secret = gpg.list_keys(true).await.map_err(|e| e.to_string())?;
            let public = gpg.list_keys(false).await.map_err(|e| e.to_string())?;
            let display = |listing: &str| {
                listing
                    .lines()
                    .filter_map(|line| {
                        let f: Vec<_> = line.split(':').collect();
                        match f.first().copied()? {
                            "pub" => Some("Public key".to_owned()),
                            "sec" => Some("Private key".to_owned()),
                            "fpr" => f.get(9).map(|s| format!("  {s}")),
                            "uid" => f.get(9).map(|s| {
                                format!("  {}", flectar_mail_core::mail_security::decode_colon(s))
                            }),
                            _ => None,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(KeyResult::Inventory(format!(
                "{}\n\n{}",
                display(&secret),
                display(&public)
            )))
        }
        "import" | "open" => {
            let Some(file) = rfd::AsyncFileDialog::new()
                .set_title(if action == "import" {
                    "Import OpenPGP key"
                } else {
                    "Open OpenPGP message"
                })
                .pick_file()
                .await
            else {
                return Ok(KeyResult::Done("Cancelled.".into()));
            };
            let limit = if action == "import" {
                1024 * 1024
            } else {
                100 * 1024 * 1024
            };
            let input = tokio::fs::File::open(file.path())
                .await
                .map_err(|e| e.to_string())?;
            use tokio::io::AsyncReadExt;
            let mut data = Vec::new();
            input
                .take(limit + 1)
                .read_to_end(&mut data)
                .await
                .map_err(|e| e.to_string())?;
            if data.len() as u64 > limit {
                return Err("File exceeds the size limit.".into());
            }
            if action == "import" {
                gpg.import_key(&data).await.map_err(|e| e.to_string())?;
                Ok(KeyResult::Done(
                    "Key imported. Verify its fingerprint before trusting it.".into(),
                ))
            } else {
                gpg.open_message(&data, None)
                    .await
                    .map(KeyResult::Message)
                    .map_err(|e| e.to_string())
            }
        }
        "export" => {
            let data = gpg
                .export_public_key(fingerprint)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(file) = rfd::AsyncFileDialog::new()
                .set_file_name("public-key.asc")
                .save_file()
                .await
            {
                file.write(&data).await.map_err(|e| e.to_string())?;
                Ok(KeyResult::Done("Public key exported.".into()))
            } else {
                Ok(KeyResult::Done("Cancelled.".into()))
            }
        }
        _ => Err("Unknown key action.".into()),
    }
}
#[cfg(mobile)]
async fn key_action(_: &str, _: &str, _: &str) -> Result<KeyResult, String> {
    Err("OpenPGP requires desktop GnuPG.".into())
}
/// The OpenPGP message a conversation's window shows over its reader (#254),
/// which the window decrypts and verifies on its own.
#[cfg(desktop)]
pub(super) fn attach_reader(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let memory = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let generation = Rc::new(Cell::new(0_u64));
    let ui = reader.preferences();
    {
        let host = reader.host();
        let (state, runtime) = (state.clone(), runtime.clone());
        let (memory, generation) = (memory.clone(), generation.clone());
        ui.on_read_message(move || {
            let Some(reader) = host.upgrade() else { return };
            let Some(core) = core(&state) else { return };
            let Some(target) = crate::reader_host::shown_target(&state, reader.key()) else {
                return;
            };
            let ui = reader.preferences();
            ui.set_reader_text("".into());
            ui.set_reader_status("Opening OpenPGP message…".into());
            ui.set_reader_open(true);
            *memory.lock().unwrap() = Vec::new();
            READ.with(|read| read.remove(reader.key()));
            generation.set(generation.get().wrapping_add(1));
            let expected = generation.get();
            let task = runtime.spawn_task(async move { read_openpgp(&core, target).await });
            let (host, memory, generation) = (host.clone(), memory.clone(), generation.clone());
            let state = state.clone();
            let _ = slint::spawn_local(async move {
                let (message_id, result) =
                    task.await.unwrap_or_else(|e| (None, Err(e.to_string())));
                let Some(reader) = host.upgrade() else { return };
                if generation.get() != expected || !keep_read(&reader, &state, message_id) {
                    return;
                }
                let ui = reader.preferences();
                match result {
                    Ok(message) => show_message(&ui, message, &memory),
                    Err(e) => ui.set_reader_status(e.into()),
                }
            });
        });
    }
    {
        let host = reader.host();
        let (memory, generation) = (memory.clone(), generation.clone());
        ui.on_close_reader(move || {
            READ.with(|read| read.remove(host.key()));
            generation.set(generation.get().wrapping_add(1));
            *memory.lock().unwrap() = Vec::new();
            if let Some(reader) = host.upgrade() {
                let ui = reader.preferences();
                ui.set_reader_open(false);
                ui.set_reader_text("".into());
                ui.set_reader_status("".into());
            }
        });
    }
    let host = reader.host();
    let runtime = runtime.clone();
    ui.on_export_message(move || {
        let data = memory.lock().unwrap().clone();
        if data.is_empty() {
            return;
        }
        let expected = generation.get();
        let generation = generation.clone();
        let host = host.clone();
        let task = runtime.spawn_task(export_message(data));
        let _ = slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
            if let (Err(e), Some(reader)) = (result, host.upgrade())
                && generation.get() == expected
            {
                reader.preferences().set_reader_status(e.into());
            }
        });
    });
}

#[cfg(desktop)]
async fn export_message(data: Vec<u8>) -> Result<(), String> {
    if let Some(file) = rfd::AsyncFileDialog::new()
        .set_title("Save decrypted message (contains private content)")
        .set_file_name("decrypted-message.eml")
        .save_file()
        .await
    {
        file.write(&data).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[cfg(mobile)]
async fn export_message(_: Vec<u8>) -> Result<(), String> {
    Err("Message export is unavailable on this platform.".into())
}

/// The verified identities a composer may send from. A reply to an address
/// under a server wildcard (`*@domain`) answers from that exact address.
pub(super) fn selectable_identities(
    all: Vec<SenderIdentity>,
    requested: &str,
) -> Vec<SenderIdentity> {
    let mut selectable = verified_identities(&all);
    if !requested.is_empty()
        && !selectable
            .iter()
            .any(|identity| identity.email.eq_ignore_ascii_case(requested))
        && let Some(wildcard) = all.iter().find(|identity| {
            identity.is_verified() && identity.is_wildcard() && identity.authorizes(requested)
        })
    {
        selectable.push(SenderIdentity {
            email: requested.to_owned(),
            is_primary: false,
            is_provider_default: false,
            ..wildcard.clone()
        });
    }
    selectable
}

/// The sender a composer starts with: the address it was asked for, the
/// account's default, the provider's default, then the primary address.
pub(super) fn sender_index(
    identities: &[SenderIdentity],
    requested: &str,
    default_email: Option<&str>,
) -> usize {
    (!requested.is_empty())
        .then(|| {
            identities
                .iter()
                .position(|identity| identity.email.eq_ignore_ascii_case(requested))
        })
        .flatten()
        .or_else(|| {
            default_email.and_then(|email| {
                identities
                    .iter()
                    .position(|identity| identity.email.eq_ignore_ascii_case(email))
            })
        })
        .or_else(|| {
            identities
                .iter()
                .position(|identity| identity.is_provider_default)
        })
        .or_else(|| identities.iter().position(|identity| identity.is_primary))
        .unwrap_or(0)
}

/// How the account protects its messages end to end, for the composer to
/// show and word in the interface's language: "encrypted-signed",
/// "encrypted", "signed", or "" when it does neither.
pub(super) fn security_state(policy: &MailSecurity) -> &'static str {
    match (policy.require_encryption, policy.sign_by_default) {
        (true, true) => "encrypted-signed",
        (true, false) => "encrypted",
        (false, true) => "signed",
        (false, false) => "",
    }
}

/// Where `block`, the signature the composer knows a message has, is in the message's `text`.
/// A line someone wrote on is edited. An original in the text can end with the same signature,
/// and the message's own is the one right above it. `None` when it can't be told.
pub(super) fn managed_signature(text: &str, block: &str) -> Option<usize> {
    if block.is_empty() {
        return None;
    }
    let mut places = text
        .match_indices(block)
        .map(|(start, _)| start)
        .filter(|start| {
            let rest = &text[start + block.len()..];
            rest.lines().next().unwrap_or_default().trim().is_empty()
        });
    let first = places.next()?;
    if places.next().is_none() {
        return Some(first);
    }
    let original = flectar_mail_core::signatures::insertion_point(text);
    if original == text.len() {
        return None;
    }
    let above = &text[..original];
    above
        .trim_end()
        .strip_suffix(block)
        .map(|message| message.len())
}

pub(super) fn remove_managed_signature(body: &str, managed: Option<&str>) -> Result<String, ()> {
    let Some(block) = managed else {
        return Ok(body.to_owned());
    };
    match managed_signature(body, block) {
        Some(start) => Ok([&body[..start], &body[start + block.len()..]].concat()),
        None if body.is_empty() => Ok(String::new()),
        None => Err(()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn asynchronous_results_are_discarded_after_account_context_changes() {
        use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
        use std::sync::mpsc;
        struct Proxy(mpsc::Sender<Box<dyn FnOnce() + Send>>);
        impl EventLoopProxy for Proxy {
            fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
                Ok(())
            }
            fn invoke_from_event_loop(
                &self,
                event: Box<dyn FnOnce() + Send>,
            ) -> Result<(), slint::EventLoopError> {
                self.0
                    .send(event)
                    .map_err(|_| slint::EventLoopError::EventLoopTerminated)
            }
        }
        struct Headless(mpsc::Sender<Box<dyn FnOnce() + Send>>);
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(
                    slint::platform::software_renderer::MinimalSoftwareWindow::new(
                        slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
                    ),
                )
            }
            fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
                Some(Box::new(Proxy(self.0.clone())))
            }
        }
        struct Delivered(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Delivered {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let (events, receiver) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless(events))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let tasks = UiWork {
            runtime: runtime.handle().clone(),
            generation: Rc::new(Cell::new(0)),
        };
        let (release, waiting) = tokio::sync::oneshot::channel();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let payload = Delivered(dropped.clone());
        tasks.spawn(
            &app,
            true,
            async move {
                waiting.await.unwrap();
                Ok(payload)
            },
            |_, _| panic!("removed account received private content"),
        );
        assert!(app.global::<AccountMailPreferences>().get_busy());
        tasks.generation.set(1);
        release.send(()).unwrap();
        while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()();
        }
        // A stale result must not release a newer operation's busy indicator.
        assert!(app.global::<AccountMailPreferences>().get_busy());
        let applied = Rc::new(Cell::new(false));
        let applied2 = applied.clone();
        tasks.spawn(&app, true, async { Ok(()) }, move |app, result| {
            result.unwrap();
            assert!(!app.global::<AccountMailPreferences>().get_busy());
            applied2.set(true);
        });
        while !applied.get() {
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()();
        }
    }

    /// Gmail's settings say which addresses its accounts send from. Those of
    /// other providers that name the addresses themselves have no such hint
    /// (#1481).
    #[test]
    fn only_gmail_accounts_are_sent_to_the_settings_of_gmail() {
        use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
        use i_slint_core::item_tree::ItemRc;
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use std::ops::ControlFlow;

        fn starting(app: &AppWindow, start: &str) -> Option<ItemRc> {
            slint::platform::update_timers_and_animations();
            let window = i_slint_core::window::WindowInner::from_pub(app.window());
            ItemRc::new_root(window.component()).visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if label.is_some_and(|label| label.starts_with(start)) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
        }

        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = crate::mail_window_tests::Headless(window);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1320, 2400));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));
        app.set_settings_tab("Accounts".into());
        app.invoke_open_settings();
        app.set_settings_open_account(1);
        app.show().unwrap();
        app.global::<AccountMailPreferences>().set_account_id(1);
        starting(&app, "Signatures")
            .unwrap()
            .accessible_action(&AccessibilityAction::Default);

        let mut config = crate::account_controller::gmail_imap_config("person@example.com");
        config.id = 1;
        for (protocol, hinted, form) in [
            (MailProtocol::Gmail, true, false),
            (MailProtocol::Graph, false, false),
            (MailProtocol::Imap, false, true),
        ] {
            config.mail_protocol = protocol;
            project_identities(&app, &config, &[], None, None);
            assert!(starting(&app, "Save sender default").is_some());
            let hint = starting(&app, "Gmail decides which addresses");
            assert_eq!(hint.is_some(), hinted, "{protocol:?}");
            let add = starting(&app, "Add a sender address");
            assert_eq!(add.is_some(), form, "{protocol:?}");
        }
    }

    /// A name too long to be saved is an error under its own field, which goes
    /// once the name is edited (#1520).
    #[test]
    fn a_sender_name_that_is_too_long_is_marked_at_its_field() {
        use flectar_mail_core::sender_identities::MAX_DISPLAY_NAME_CHARS;
        use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
        use i_slint_core::item_tree::ItemRc;
        use i_slint_core::items::AccessibleRole;
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use std::ops::ControlFlow;

        fn part(app: &AppWindow, role: AccessibleRole, label: &str) -> Option<ItemRc> {
            slint::platform::update_timers_and_animations();
            let window = i_slint_core::window::WindowInner::from_pub(app.window());
            ItemRc::new_root(window.component()).visit_descendants(|item| {
                let named = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.accessible_role() == role && named.as_deref() == Some(label) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
        }
        // The message under the field, and what screen readers say of it.
        fn marked(app: &AppWindow) -> (bool, bool) {
            const TOO_LONG: &str = "This name is too long. Use up to 256 characters.";
            let field = part(app, AccessibleRole::TextInput, "Sender name").unwrap();
            let described = field.accessible_string_property(AccessibleStringProperty::Description);
            let shown = part(app, AccessibleRole::Text, TOO_LONG).is_some();
            (shown, described.as_deref() == Some(TOO_LONG))
        }
        fn type_name(app: &AppWindow, name: &str) {
            part(app, AccessibleRole::TextInput, "Sender name")
                .unwrap()
                .accessible_action(&AccessibilityAction::SetValue(name.into()));
        }
        fn press_add(app: &AppWindow) {
            part(app, AccessibleRole::Button, "Add sender address")
                .unwrap()
                .accessible_action(&AccessibilityAction::Default);
        }

        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = crate::mail_window_tests::Headless(window);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1320, 2400));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        );
        register(&app, &Rc::new(RefCell::new(state)), runtime.handle());
        app.set_settings_tab("Accounts".into());
        app.invoke_open_settings();
        app.set_settings_open_account(1);
        app.show().unwrap();
        part(&app, AccessibleRole::Tab, "Signatures")
            .unwrap()
            .accessible_action(&AccessibilityAction::Default);
        let ui = app.global::<AccountMailPreferences>();
        ui.set_account_id(1);
        ui.set_busy(false);
        let mut config = crate::account_controller::gmail_imap_config("person@example.com");
        config.id = 1;
        project_identities(&app, &config, &[], None, None);
        ui.set_status("".into());
        ui.set_sender_form_email("alias@example.com".into());

        type_name(&app, &"é".repeat(MAX_DISPLAY_NAME_CHARS + 1));
        assert_eq!(marked(&app), (false, false));
        press_add(&app);
        assert_eq!(marked(&app), (true, true));
        assert_eq!(ui.get_status(), "");

        type_name(&app, &"é".repeat(MAX_DISPLAY_NAME_CHARS));
        assert_eq!(marked(&app), (false, false));
        press_add(&app);
        assert_eq!(marked(&app), (false, false));
    }

    /// An account's page starts with the signature new messages use, else the
    /// first, ready to edit (#1507). After a deletion none is chosen, so a
    /// double click on Delete removes one.
    #[test]
    fn the_signature_picker_starts_with_a_saved_signature() {
        use crate::mail_window_tests::{Headless, WithEvents};
        use flectar_mail_core::db::repo;
        use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
        use i_slint_core::item_tree::ItemRc;
        use i_slint_core::items::AccessibleRole;
        use slint::platform::{
            Key, WindowEvent,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
        use std::ops::ControlFlow;

        fn within(part: &ItemRc, role: AccessibleRole, label: &str) -> ItemRc {
            part.visit_descendants(|item| {
                let named = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.accessible_role() == role && named.as_deref() == Some(label) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no {label}"))
        }
        fn window(app: &AppWindow) -> ItemRc {
            let window = i_slint_core::window::WindowInner::from_pub(app.window());
            ItemRc::new_root(window.component())
        }
        // On the Signatures tab, which may have to be scrolled to it.
        fn shown(app: &AppWindow, role: AccessibleRole, label: &str) -> ItemRc {
            let tab = within(&window(app), AccessibleRole::TabPanel, "Signatures");
            within(&tab, role, label)
        }
        fn press(app: &AppWindow, button: &str) {
            slint::platform::update_timers_and_animations();
            shown(app, AccessibleRole::Button, button)
                .accessible_action(&AccessibilityAction::Default);
        }
        // The signature the picker shows, and the one Edit signature opens.
        fn picked(app: &AppWindow) -> (String, Option<String>) {
            slint::platform::update_timers_and_animations();
            let picker = shown(app, AccessibleRole::Combobox, "Signature")
                .accessible_string_property(AccessibleStringProperty::Value)
                .unwrap_or_default();
            let opened = Rc::new(RefCell::new(None));
            let ui = app.global::<AccountMailPreferences>();
            let (weak, open) = (app.as_weak(), Rc::clone(&opened));
            ui.on_open_signature(move |_| {
                let app = weak.upgrade().unwrap();
                let id = app.global::<AccountMailPreferences>().get_editing_id();
                open.replace(Some(id.to_string()));
            });
            press(app, "Edit signature");
            (picker.to_string(), opened.take())
        }

        let headless = Headless(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer));
        let (events, waiting) = std::sync::mpsc::channel();
        slint::platform::set_platform(Box::new(WithEvents(headless, events))).unwrap();
        let app = AppWindow::new().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1320, 2400));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));

        // A POP3 account's page asks no server for anything.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let credentials =
            flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            );
        let source = runtime
            .block_on(crate::mail::CoreMailSource::start(
                flectar_mail_core::config::Paths::for_tests(dir.path()),
                Arc::new(credentials),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        let core = source.file_core();
        runtime
            .block_on(core.db.write(|conn| {
                conn.execute_batch(
                    "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                     VALUES (1,'person@example.com','generic','password','person','pop.example.test',995,'smtp.example.test',465,0,'pop3','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                )?;
                Ok(())
            }))
            .unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        );
        state.core = Some(source.clone());
        state.using_core = true;
        register(&app, &Rc::new(RefCell::new(state)), runtime.handle());

        app.set_settings_tab("Accounts".into());
        app.invoke_open_settings();
        app.set_settings_open_account(1);
        app.show().unwrap();
        slint::platform::update_timers_and_animations();
        within(&window(&app), AccessibleRole::Tab, "Signatures")
            .accessible_action(&AccessibilityAction::Default);

        let ui = app.global::<AccountMailPreferences>();
        // Runs what the core hands back, until the page is at rest.
        let settle = || {
            for _ in 0..1_000 {
                slint::platform::update_timers_and_animations();
                while let Ok(event) = waiting.try_recv() {
                    event();
                }
                if !ui.get_busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the page never came to rest");
        };
        let signature = |id: &str, account_id| Signature {
            id: id.into(),
            account_id,
            name: format!("My {id}"),
            html: format!("<p>{id}</p>"),
        };
        // Opens the page of the account with these signatures, of which new
        // messages use `for_new`.
        let open = |ids: &[&str], for_new: Option<&str>| {
            let mut settings = Settings {
                signature_list: vec![signature("other", 2)],
                ..Settings::default()
            };
            settings
                .signature_list
                .extend(ids.iter().map(|id| signature(id, 1)));
            settings.signature_defaults.insert(
                "1".into(),
                SignatureDefaults {
                    new_id: for_new.map(str::to_owned),
                    reply_id: None,
                },
            );
            runtime
                .block_on(
                    core.db
                        .write(move |conn| repo::settings::set(conn, &settings)),
                )
                .unwrap();
            settle();
            ui.invoke_load(1);
            settle();
            assert_eq!(ui.get_account_id(), 1, "{}", ui.get_status());
        };
        let kept = || {
            let settings = runtime.block_on(core.get_settings()).unwrap();
            let kept = settings.signature_list.into_iter();
            kept.map(|signature| signature.id).collect::<Vec<_>>()
        };
        let result = |name: &str, id: Option<&str>| (name.to_owned(), id.map(str::to_owned));

        // The account has none, then one, which new messages don't use, then
        // several, of which they use the second.
        open(&[], None);
        assert_eq!(picked(&app), result("", None));
        open(&["short"], None);
        assert_eq!(picked(&app), result("My short", Some("short")));
        open(&["short", "long", "plain"], Some("long"));
        assert_eq!(picked(&app), result("My long", Some("long")));

        // The user picks another in the list, and clicks Delete twice. The
        // second click finds the question that the first one opened.
        shown(&app, AccessibleRole::Combobox, "Signature")
            .accessible_action(&AccessibilityAction::Default);
        slint::platform::update_timers_and_animations();
        for key in [Key::DownArrow, Key::Return] {
            let text = SharedString::from(key);
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        assert_eq!(picked(&app), result("My plain", Some("plain")));
        for _ in 0..2 {
            press(&app, "Delete");
            settle();
            assert!(ui.get_asking_delete_signature());
            assert_eq!(kept(), ["other", "short", "long", "plain"]);
        }
        slint::platform::update_timers_and_animations();
        let question = within(&window(&app), AccessibleRole::Groupbox, "Delete signature?");
        within(&question, AccessibleRole::Button, "Delete")
            .accessible_action(&AccessibilityAction::Default);
        // Neither a click while that signature goes nor one after it asks
        // about another or deletes it.
        for _ in 0..2 {
            press(&app, "Delete");
            assert!(!ui.get_asking_delete_signature());
            settle();
            assert_eq!(kept(), ["other", "short", "long"]);
            assert_eq!(picked(&app), result("", None));
        }
    }

    #[test]
    fn switching_signature_preserves_edits_and_rejects_ambiguous_replacement() {
        let block = "\n\n-- \nZoë";
        assert_eq!(
            remove_managed_signature(&format!("Reply{block}\n\n> Quote"), Some(block)),
            Ok("Reply\n\n> Quote".into())
        );
        assert!(remove_managed_signature("Reply\n\n-- \nEdited", Some(block)).is_err());
        assert!(remove_managed_signature(&format!("{block}{block}"), Some(block)).is_err());
        // Written on, it is edited.
        assert!(remove_managed_signature(&format!("Reply{block}, CEO"), Some(block)).is_err());
        // The one right above the original is the message's own.
        let original = format!("\n\n---------- Forwarded message ----------\nHi{block}");
        assert_eq!(
            remove_managed_signature(&format!("Reply{block}{original}"), Some(block)),
            Ok(format!("Reply{original}"))
        );
        // Of two that are alike without an original, neither can be told to be it.
        assert!(
            remove_managed_signature(&format!("Reply{block}\n\nHi{block}"), Some(block)).is_err()
        );
    }
}
