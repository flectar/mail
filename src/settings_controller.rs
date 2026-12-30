//! Settings preference callback wiring.
//!
//! These callbacks share one lifecycle and persistence boundary: update the
//! session immediately where needed, then write through the core when it is
//! available. Keeping them together prevents the application composition root
//! from accumulating one closure per setting.

use super::*;
use flectar_mail_core::models::{CustomTheme, Sections, SwipeAction};

/// A hidden section has no navigation commands, even in another window or
/// in the history of closed tabs. Mail still uses the address book.
pub(crate) fn apply_sections(app: &AppWindow, mut sections: Sections) {
    let ui = app.global::<SectionsUi>();
    // A restore can finish in the background after someone started editing.
    // Keep that form reachable until they close the app, which asks first.
    if ui.get_contacts() && !sections.contacts && app.global::<ContactEditor>().invoke_unsaved() {
        sections.contacts = true;
        undo::tell(
            app,
            UiMessage::plain(
                "You have unsaved changes. Contacts will be hidden the next time Flectar Mail starts.",
            ),
        );
    }
    if ui.get_calendar() && !sections.calendar && calendar_form::unsaved(app) {
        sections.calendar = true;
        undo::tell(
            app,
            UiMessage::plain(
                "You have unsaved changes. Calendar will be hidden the next time Flectar Mail starts.",
            ),
        );
    }
    let contacts_changed = ui.get_contacts() != sections.contacts;
    let calendar_changed = ui.get_calendar() != sections.calendar;
    if !contacts_changed && !calendar_changed {
        return;
    }
    reader_host::for_each_reader(app, |reader| {
        let ui = reader.global::<SectionsUi>();
        ui.set_contacts(sections.contacts);
        ui.set_calendar(sections.calendar);
    });
    #[cfg(target_os = "macos")]
    menu_bar::sections_changed(app);
    let tabs = app.global::<TabsUi>();
    if contacts_changed && !sections.contacts {
        tabs.invoke_hide_section("contacts".into());
    }
    if calendar_changed {
        crate::notifications::preferences_changed();
        if sections.calendar {
            undo::calendar_resumed();
            invitation::refresh();
        } else {
            app.set_calendar_editor_open(false);
            tabs.invoke_hide_section("calendar".into());
        }
    }
}

fn save_section(
    app: &AppWindow,
    state: &RefCell<InboxState>,
    runtime: &tokio::runtime::Handle,
    change: impl FnOnce(&mut Sections) + Send + 'static,
) {
    let Some(core) = state.borrow().core.clone() else {
        return undo::tell(
            app,
            UiMessage::plain("Local data storage is unavailable. Retry startup."),
        );
    };
    match runtime.block_on(core.update_settings(move |settings| {
        change(&mut settings.sections);
        settings.sections
    })) {
        Ok(sections) => apply_sections(app, sections),
        Err(error) => undo::tell(
            app,
            UiMessage::detail("Could not save the section settings: {}", error),
        ),
    }
}

/// Account colors, short names, profiles and mail-list markers.
pub(super) fn apply_account_presentation_settings(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    settings: &flectar_mail_core::models::Settings,
) {
    state.borrow_mut().account_presentation = AccountPresentationSettings::from_settings(settings);
    refresh_connected_accounts(app, state);
    refresh_rows_only(app, state, runtime);
    // A profile change can change which accounts the mail view shows.
    app.invoke_mail_profile_changed();
}

/// Persists the download location and only then reflects it in the UI, so a
/// failed write never leaves Settings showing a directory that was not saved.
#[cfg(desktop)]
fn save_download_directory(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    directory: String,
) {
    let Some(core) = state.borrow().core.clone() else {
        app.set_sync_status(UiMessage::plain(
            "Download location is saved once an account is set up.",
        ));
        return;
    };
    match runtime.block_on(core.set_download_directory(&directory)) {
        Ok(()) => {
            app.set_download_directory(
                crate::documents::download_directory_label(&directory).into(),
            );
            app.set_sync_status(UiMessage::plain("Download location saved."));
        }
        Err(error) => app.set_sync_status(UiMessage::detail(
            "Could not save the download location: {}",
            error,
        )),
    }
}

/// Wires the Updates card and the sidebar notice to src/updates.rs, and
/// starts checking in builds that offer it.
pub(super) fn register_update_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    cache_dir: &std::path::Path,
) {
    let updates = app.global::<Updates>();
    updates.set_offered(crate::updates::offered());
    let app_weak = app.as_weak();
    let state_for_updates = Rc::clone(state);
    let runtime_for_updates = runtime.clone();
    updates.on_set_enabled(move |enabled| {
        crate::updates::set_enabled(enabled);
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_updates.borrow().core.clone() else {
            return;
        };
        match runtime_for_updates.block_on(core.set_check_for_updates(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Update preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the update preference: {}",
                error,
            )),
        }
    });
    updates.on_check_now(crate::updates::check_now);
    updates.on_dismiss(crate::updates::dismiss);
    let app_weak = app.as_weak();
    updates.on_open_release(move || {
        if let (Some(app), Some(page)) = (app_weak.upgrade(), crate::updates::release_page()) {
            app.invoke_open_email_link(page.into());
        }
    });
    let app_weak = app.as_weak();
    crate::updates::start(runtime, cache_dir, move |view| {
        let app_weak = app_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let updates = app.global::<Updates>();
            updates.set_enabled(view.enabled);
            updates.set_checking(view.checking);
            updates.set_failed(view.failed);
            updates.set_current(view.current);
            updates.set_dismissed(view.dismissed);
            let (version, summary) = view
                .available
                .map(|release| (release.version, release.summary))
                .unwrap_or_default();
            updates.set_version(version.into());
            updates.set_summary(summary.into());
            // A check frees about half a MiB when it ends, and nothing else
            // may follow it for hours: return that once the window is still.
            crate::memory::release_free_heap_when_idle();
        });
    });
}

pub(super) fn register_settings_preference_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let app_weak = app.as_weak();
    let state_for_notifications = Rc::clone(state);
    let runtime_for_notifications = runtime.clone();
    app.on_save_notification_settings(move |enabled, sound, scope| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_notifications.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Notification preferences are active for this session.",
            ));
            return;
        };
        match runtime_for_notifications.block_on(core.set_notification_settings(
            enabled,
            sound,
            scope.as_str(),
        )) {
            Ok(()) => {
                crate::notifications::preferences_changed();
                crate::notifications::ui::refresh_availability();
                app.set_sync_status(UiMessage::plain("Notification preferences saved."));
            }
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save notifications: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_link_tracking = Rc::clone(state);
    let runtime_for_link_tracking = runtime.clone();
    app.global::<LinkTracking>().on_set_remove(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        apply_link_tracking(&app, enabled);
        let Some(core) = state_for_link_tracking.borrow().core.clone() else {
            return;
        };
        match runtime_for_link_tracking.block_on(core.set_remove_link_tracking(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Link preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the link preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_single_keys = Rc::clone(state);
    let runtime_for_single_keys = runtime.clone();
    app.global::<Shortcuts>()
        .on_set_single_keys(move |enabled| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            apply_single_keys(&app, enabled);
            let Some(core) = state_for_single_keys.borrow().core.clone() else {
                return;
            };
            match runtime_for_single_keys.block_on(core.set_single_key_shortcuts(enabled)) {
                Ok(()) => app.set_sync_status(UiMessage::plain("Shortcut preference saved.")),
                Err(error) => app.set_sync_status(UiMessage::detail(
                    "Could not save the shortcut preference: {}",
                    error,
                )),
            }
        });
    crate::shortcuts::install(app, state, runtime);

    let app_weak = app.as_weak();
    let state_for_badge = Rc::clone(state);
    let runtime_for_badge = runtime.clone();
    app.on_save_unread_badge(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_badge.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Notification preferences are active for this session.",
            ));
            return;
        };
        match runtime_for_badge.block_on(core.set_unread_badge(enabled)) {
            Ok(()) => {
                crate::notifications::preferences_changed();
                app.set_sync_status(UiMessage::plain("Notification preferences saved."));
            }
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save notifications: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_notification_window = Rc::clone(state);
    let runtime_for_notification_window = runtime.clone();
    app.on_save_notification_open_in_window(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_notification_window.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Notification preferences are active for this session.",
            ));
            return;
        };
        match runtime_for_notification_window.block_on(core.set_notification_open_in_window(enabled))
        {
            Ok(()) => {
                crate::notifications::preferences_changed();
                app.set_sync_status(UiMessage::plain("Notification preferences saved."));
            }
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save notifications: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_sync_interval = Rc::clone(state);
    let runtime_for_sync_interval = runtime.clone();
    app.on_save_sync_interval(move |minutes| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_sync_interval.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Sync interval is active for this session.",
            ));
            return;
        };
        match runtime_for_sync_interval.block_on(core.set_sync_interval_minutes(i64::from(minutes)))
        {
            Ok(()) => app.set_sync_status(UiMessage::detail(
                "Sync interval set to {} minutes.",
                minutes,
            )),
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save sync interval: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_undo_send = Rc::clone(state);
    let runtime_for_undo_send = runtime.clone();
    app.on_save_undo_send(move |seconds| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_undo_send.borrow().core.clone() else {
            return;
        };
        match runtime_for_undo_send.block_on(core.set_undo_send_seconds(i64::from(seconds))) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Undo send preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the undo send preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_text_style = Rc::clone(state);
    let runtime_for_text_style = runtime.clone();
    app.on_save_compose_text_style(move |font, size| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_text_style.borrow().core.clone() else {
            return;
        };
        match runtime_for_text_style.block_on(core.set_compose_text_style(font.into(), size.into()))
        {
            Ok(()) => app.set_sync_status(UiMessage::plain("Text style preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the text style preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_compose_window = Rc::clone(state);
    let runtime_for_compose_window = runtime.clone();
    app.on_save_compose_in_window(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_compose_window.borrow().core.clone() else {
            return;
        };
        match runtime_for_compose_window.block_on(core.set_compose_in_window(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Writing window preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the writing window preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_markdown = Rc::clone(state);
    let runtime_for_markdown = runtime.clone();
    app.on_save_compose_markdown(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_markdown.borrow().core.clone() else {
            return;
        };
        match runtime_for_markdown.block_on(core.set_compose_markdown(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Text style preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the text style preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_new_mail = Rc::clone(state);
    let runtime_for_new_mail = runtime.clone();
    app.on_save_new_mail_account(move |index| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_new_mail.borrow().core.clone() else {
            return;
        };
        let account = account_controller::new_mail_account_at(&app, index);
        match runtime_for_new_mail.block_on(core.set_new_mail_account(account)) {
            Ok(()) => {
                account_controller::apply_new_mail_account(&app, account);
                account_controller::prefer_shown_compose_account(
                    &app,
                    &state_for_new_mail.borrow(),
                );
                app.set_sync_status(UiMessage::plain("New message preference saved."));
            }
            Err(error) => {
                // Settings shows the choice that still holds.
                account_controller::apply_new_mail_account(
                    &app,
                    u32::try_from(app.get_new_mail_account())
                        .ok()
                        .map(i64::from),
                );
                app.set_sync_status(UiMessage::detail(
                    "Could not save the new message preference: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_mark_read = Rc::clone(state);
    let runtime_for_mark_read = runtime.clone();
    app.on_save_mark_read(move |choice| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(choice) = flectar_mail_core::models::MarkRead::parse(&choice) else {
            return;
        };
        state_for_mark_read.borrow_mut().mark_read = choice;
        // A wait that started under the old choice ends with it.
        crate::read_marking::cancel();
        let Some(core) = state_for_mark_read.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Message-opening preference updated for this session.",
            ));
            return;
        };
        match runtime_for_mark_read.block_on(core.set_mark_read(choice)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Message-opening preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save message-opening preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_view = Rc::clone(state);
    let runtime_for_view = runtime.clone();
    app.on_save_message_view(move |choice| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(view) = flectar_mail_core::models::MessageView::parse(&choice) else {
            return;
        };
        crate::plain_text_view::apply_settings(view, app.get_plain_text_fixed_width());
        let Some(core) = state_for_view.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Message-opening preference updated for this session.",
            ));
            return;
        };
        match runtime_for_view.block_on(core.set_message_view(view)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Message-opening preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save message-opening preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_fixed_width = Rc::clone(state);
    let runtime_for_fixed_width = runtime.clone();
    app.on_save_plain_text_fixed_width(move |fixed_width| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let view = flectar_mail_core::models::MessageView::parse(&app.get_message_view())
            .unwrap_or_default();
        crate::plain_text_view::apply_settings(view, fixed_width);
        let Some(core) = state_for_fixed_width.borrow().core.clone() else {
            return;
        };
        match runtime_for_fixed_width.block_on(core.set_plain_text_fixed_width(fixed_width)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Text style preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the text style preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_contacts = Rc::clone(state);
    let runtime_for_contacts = runtime.clone();
    app.on_save_contact_discovery_settings(move |outgoing, incoming, all_accounts, suggest| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_contacts.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Contact suggestion preferences are active for this session.",
            ));
            return;
        };
        match runtime_for_contacts.block_on(core.set_contact_discovery_settings(
            outgoing,
            incoming,
            all_accounts,
            suggest,
        )) {
            Ok(()) => {
                app.set_sync_status(UiMessage::plain("Contact suggestion preferences saved."))
            }
            Err(error) => {
                if let Ok(settings) = runtime_for_contacts.block_on(core.load_settings()) {
                    app.set_collect_outgoing_contacts(settings.collect_outgoing_contacts);
                    app.set_collect_incoming_contacts(settings.collect_incoming_contacts);
                    app.set_contact_suggest_all_accounts(settings.contact_suggest_all_accounts);
                    app.set_suggest_learned_contacts(settings.suggest_learned_contacts);
                }
                app.set_sync_status(UiMessage::detail(
                    "Could not save contact suggestion preferences: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_clear_contacts = Rc::clone(state);
    let runtime_for_clear_contacts = runtime.clone();
    app.on_clear_contact_suggestions(move || {
        let Some(app) = app_weak.upgrade() else {
            return false;
        };
        let Some(core) = state_for_clear_contacts.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Contact storage is still starting. Try again shortly.",
            ));
            return false;
        };
        match runtime_for_clear_contacts.block_on(core.clear_contact_suggestions()) {
            Ok(removed) => {
                app.set_sync_status(UiMessage::detail("Cleared {} suggested people.", removed));
                app.invoke_search_contacts(app.get_contact_search_query());
                true
            }
            Err(error) => {
                app.set_sync_status(UiMessage::detail(
                    "Could not clear suggested people: {}",
                    error,
                ));
                false
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_theme = Rc::clone(state);
    let runtime_for_theme = runtime.clone();
    app.on_save_theme(move |theme| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_theme.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Theme updated for this session."));
            return;
        };
        match runtime_for_theme.block_on(core.set_theme(&theme)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Theme preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail("Could not save theme: {}", error)),
        }
    });

    let app_weak = app.as_weak();
    // Only desktop hosts pick a filesystem directory; mobile hosts export
    // through their own document provider and hide the setting entirely.
    #[cfg(desktop)]
    {
        let state_for_download = Rc::clone(state);
        let runtime_for_download = runtime.clone();
        let app_weak_for_download = app_weak.clone();
        let picking_download = Rc::new(Cell::new(false));
        app.on_choose_download_directory(move || {
            let Some(app) = app_weak_for_download.upgrade() else {
                return;
            };
            if picking_download.replace(true) {
                return;
            }
            let title = translated(&app, &UiMessage::plain("Choose download location")).to_string();
            let core = state_for_download.borrow().core.clone();
            // The portal picker needs the runtime: rfd's blocking dialog
            // panics on the UI thread, which has no Tokio context.
            let request: crate::documents::DocumentFuture<Option<std::path::PathBuf>> =
                Box::pin(async move {
                    // Starts in the saved folder as stored, not as Settings
                    // shows it: inside Flatpak the shown host path may be
                    // outside the sandbox.
                    let current = match core {
                        Some(core) => core.load_settings().await.ok().and_then(|settings| {
                            crate::documents::resolve_download_directory(
                                &settings.download_directory,
                            )
                        }),
                        None => None,
                    };
                    let dialog = rfd::AsyncFileDialog::new().set_title(title);
                    let dialog = match current {
                        Some(directory) => {
                            dialog.set_directory(crate::documents::picker_directory(&directory))
                        }
                        None => dialog,
                    };
                    Ok(dialog
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_owned()))
                });
            let state = Rc::clone(&state_for_download);
            let runtime = runtime_for_download.clone();
            let picking = Rc::clone(&picking_download);
            let app_weak = app.as_weak();
            crate::documents::run_request(&runtime_for_download, request, move |picked| {
                picking.set(false);
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                match picked {
                    Ok(Some(directory)) => save_download_directory(
                        &app,
                        &state,
                        &runtime,
                        directory.to_string_lossy().into_owned(),
                    ),
                    Ok(None) => {}
                    Err(error) => app.set_sync_status(UiMessage::detail(
                        "Could not save the download location: {}",
                        error,
                    )),
                }
            });
        });
        let state_for_clear = Rc::clone(state);
        let runtime_for_clear = runtime.clone();
        let app_weak_for_clear = app_weak.clone();
        app.on_clear_download_directory(move || {
            let Some(app) = app_weak_for_clear.upgrade() else {
                return;
            };
            save_download_directory(&app, &state_for_clear, &runtime_for_clear, String::new());
        });
    }
    let state_for_theme_preset = Rc::clone(state);
    let runtime_for_theme_preset = runtime.clone();
    app.on_save_theme_preset(move |preset| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_theme_preset.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Theme palette updated for this session."));
            return;
        };
        match runtime_for_theme_preset.block_on(core.set_theme_preset(preset.as_str())) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Theme palette saved.")),
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save theme palette: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_appearance = Rc::clone(state);
    let runtime_for_appearance = runtime.clone();
    app.global::<MessageColors>().on_choose(move |preference| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if flectar_mail_core::models::MessageAppearance::parse(&preference).is_none() {
            return;
        }
        let colors = app.global::<MessageColors>();
        let previous = colors.get_preference();
        colors.set_preference(preference.clone());
        let Some(core) = state_for_appearance.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Message appearance updated for this session.",
            ));
            return;
        };
        match runtime_for_appearance.block_on(core.set_message_appearance(&preference)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Message appearance preference saved.")),
            Err(error) => {
                colors.set_preference(previous);
                app.set_sync_status(UiMessage::detail(
                    "Could not save message appearance: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_motion = Rc::clone(state);
    let runtime_for_motion = runtime.clone();
    app.global::<crate::MotionSettings>()
        .on_choose(move |preference| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if flectar_mail_core::models::ReduceMotion::parse(&preference).is_none() {
                return;
            }
            let motion = app.global::<crate::MotionSettings>();
            let previous = motion.get_preference();
            motion.set_preference(preference.clone());
            let Some(core) = state_for_motion.borrow().core.clone() else {
                app.set_sync_status(UiMessage::plain("Reduce motion updated for this session."));
                return;
            };
            match runtime_for_motion.block_on(core.set_reduce_motion(&preference)) {
                Ok(()) => app.set_sync_status(UiMessage::plain("Reduce motion preference saved.")),
                Err(error) => {
                    motion.set_preference(previous);
                    app.set_sync_status(UiMessage::detail(
                        "Could not save the reduce motion preference: {}",
                        error,
                    ));
                }
            }
        });

    let app_weak = app.as_weak();
    let state_for_text_size = Rc::clone(state);
    let runtime_for_text_size = runtime.clone();
    app.global::<crate::InterfaceText>()
        .on_choose(move |choice| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(size) = flectar_mail_core::models::InterfaceTextSize::parse(&choice) else {
                return;
            };
            let previous = flectar_mail_core::models::InterfaceTextSize::parse(
                &app.global::<crate::InterfaceText>().get_size(),
            )
            .unwrap_or_default();
            crate::text_size::apply(&app, size);
            let Some(core) = state_for_text_size.borrow().core.clone() else {
                app.set_sync_status(UiMessage::plain(
                    "Interface text size updated for this session.",
                ));
                return;
            };
            match runtime_for_text_size.block_on(core.set_interface_text_size(&choice)) {
                Ok(()) => app.set_sync_status(UiMessage::plain("Interface text size saved.")),
                Err(error) => {
                    crate::text_size::apply(&app, previous);
                    app.set_sync_status(UiMessage::detail(
                        "Could not save the interface text size: {}",
                        error,
                    ));
                }
            }
        });

    let app_weak = app.as_weak();
    let state_for_corners = Rc::clone(state);
    let runtime_for_corners = runtime.clone();
    app.global::<crate::LayoutMetrics>()
        .on_choose_corners(move |choice| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(corners) = flectar_mail_core::models::Corners::parse(&choice) else {
                return;
            };
            let previous = flectar_mail_core::models::Corners::parse(
                &app.global::<crate::LayoutMetrics>().get_corners(),
            )
            .unwrap_or_default();
            crate::corners::apply(&app, corners);
            let Some(core) = state_for_corners.borrow().core.clone() else {
                app.set_sync_status(UiMessage::plain("Corners updated for this session."));
                return;
            };
            match runtime_for_corners.block_on(core.set_corners(&choice)) {
                Ok(()) => app.set_sync_status(UiMessage::plain("Corners saved.")),
                Err(error) => {
                    crate::corners::apply(&app, previous);
                    app.set_sync_status(UiMessage::detail(
                        "Could not save the corners: {}",
                        error,
                    ));
                }
            }
        });

    let app_weak = app.as_weak();
    let state_for_look = Rc::clone(state);
    let runtime_for_look = runtime.clone();
    app.global::<crate::LookSettings>()
        .on_choose(move |choice| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(look) = flectar_mail_core::models::Look::parse(&choice) else {
                return;
            };
            // Leaving a look shows the saved theme, corners and sidebar icons
            // again, so the look shows from the settings it was saved in.
            let Some(core) = state_for_look.borrow().core.clone() else {
                return;
            };
            let saved = runtime_for_look.block_on(async {
                core.set_look(look).await?;
                core.load_settings().await
            });
            match saved {
                Ok(settings) => {
                    crate::startup::apply_look(&app, &settings, SettingsChange::LookChanged)
                }
                Err(error) => crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not save the look: {}", error),
                ),
            }
        });

    let app_weak = app.as_weak();
    let state_for_receipts = Rc::clone(state);
    let runtime_for_receipts = runtime.clone();
    app.global::<crate::ReadReceipts>()
        .on_choose(move |choice| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if flectar_mail_core::models::ReadReceiptPolicy::parse(&choice).is_none() {
                return;
            }
            let receipts = app.global::<crate::ReadReceipts>();
            let previous = receipts.get_policy();
            receipts.set_policy(choice.clone());
            let Some(core) = state_for_receipts.borrow().core.clone() else {
                receipts.set_policy(previous);
                return;
            };
            match runtime_for_receipts.block_on(core.set_read_receipts(&choice)) {
                Ok(()) => app.set_sync_status(UiMessage::plain("Read receipt preference saved.")),
                Err(error) => {
                    receipts.set_policy(previous);
                    app.set_sync_status(UiMessage::detail(
                        "Could not save the read receipt preference: {}",
                        error,
                    ));
                }
            }
        });

    let app_weak = app.as_weak();
    let state_for_invitations = Rc::clone(state);
    let runtime_for_invitations = runtime.clone();
    app.global::<InvitationSettings>().on_choose(move |choice| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if flectar_mail_core::models::AddInvitations::parse(&choice).is_none() {
            return;
        }
        let invitations = app.global::<InvitationSettings>();
        let previous = invitations.get_add();
        invitations.set_add(choice.clone());
        let Some(core) = state_for_invitations.borrow().core.clone() else {
            invitations.set_add(previous);
            return;
        };
        match runtime_for_invitations.block_on(core.set_add_invitations(&choice)) {
            Ok(()) => {
                app.set_sync_status(UiMessage::plain("Calendar invitations preference saved."))
            }
            Err(error) => {
                invitations.set_add(previous);
                app.set_sync_status(UiMessage::detail(
                    "Could not save the calendar invitations preference: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_custom_theme = Rc::clone(state);
    let runtime_for_custom_theme = runtime.clone();
    app.on_save_custom_theme(
        move |light_primary,
              light_page,
              light_surface,
              light_text,
              light_border,
              dark_primary,
              dark_page,
              dark_surface,
              dark_text,
              dark_border| {
            let Some(app) = app_weak.upgrade() else {
                return false;
            };
            let custom_theme = CustomTheme {
                light_primary: theme::color_to_hex(light_primary),
                light_page_background: theme::color_to_hex(light_page),
                light_surface: theme::color_to_hex(light_surface),
                light_text: theme::color_to_hex(light_text),
                light_border: theme::color_to_hex(light_border),
                dark_primary: theme::color_to_hex(dark_primary),
                dark_page_background: theme::color_to_hex(dark_page),
                dark_surface: theme::color_to_hex(dark_surface),
                dark_text: theme::color_to_hex(dark_text),
                dark_border: theme::color_to_hex(dark_border),
            };
            let Some(core) = state_for_custom_theme.borrow().core.clone() else {
                app.set_sync_status(UiMessage::plain("Custom theme updated for this session."));
                return false;
            };
            match runtime_for_custom_theme.block_on(core.set_custom_theme(custom_theme)) {
                Ok(()) => {
                    app.set_sync_status(UiMessage::plain("Custom theme saved."));
                    true
                }
                Err(error) => {
                    app.set_sync_status(UiMessage::detail(
                        "Could not save custom theme: {}",
                        error,
                    ));
                    false
                }
            }
        },
    );

    let app_weak = app.as_weak();
    let state_for_language = Rc::clone(state);
    let runtime_for_language = runtime.clone();
    app.on_save_language(move |language| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        apply_language(&app, language.as_str());
        let Some(core) = state_for_language.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Language updated for this session."));
            return;
        };
        match runtime_for_language.block_on(core.set_language(language.as_str())) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Language preference saved.")),
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save language: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_time_format = Rc::clone(state);
    let runtime_for_time_format = runtime.clone();
    app.on_save_time_format(move |value| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(format) = flectar_mail_core::models::TimeFormat::parse(&value) else {
            return;
        };
        date_format::reload(&app);
        let Some(core) = state_for_time_format.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Time format updated for this session."));
            return;
        };
        match runtime_for_time_format.block_on(core.set_time_format(format)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Time format preference saved.")),
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save time format: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_first_weekday = Rc::clone(state);
    let runtime_for_first_weekday = runtime.clone();
    app.on_save_first_weekday(move |value| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(first_weekday) = flectar_mail_core::models::FirstWeekday::parse(&value) else {
            return;
        };
        date_format::reload(&app);
        let Some(core) = state_for_first_weekday.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "First day of week updated for this session.",
            ));
            return;
        };
        match runtime_for_first_weekday.block_on(core.set_first_weekday(first_weekday)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("First day of week saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save first day of week: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_app_icon = Rc::clone(state);
    let runtime_for_app_icon = runtime.clone();
    app.global::<AppIcon>().on_choose(move |variant| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let previous = crate::app_icon::choice(app.global::<AppIcon>().get_variant());
        let icon = crate::app_icon::choice(variant);
        crate::app_icon::apply(&app, icon);
        let Some(core) = state_for_app_icon.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("App icon updated for this session."));
            return;
        };
        match runtime_for_app_icon.block_on(core.set_app_icon(icon)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("App icon saved.")),
            Err(error) => {
                crate::app_icon::apply(&app, previous);
                app.set_sync_status(UiMessage::detail("Could not save app icon: {}", error));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_sidebar_icons = Rc::clone(state);
    let runtime_for_sidebar_icons = runtime.clone();
    app.on_save_sidebar_icon_style(move |monochrome| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_sidebar_icons.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Sidebar icon style updated for this session.",
            ));
            return;
        };
        match runtime_for_sidebar_icons.block_on(core.set_monochrome_sidebar_icons(monochrome)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Sidebar icon preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save sidebar icon preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_avatars = Rc::clone(state);
    let runtime_for_avatars = runtime.clone();
    app.on_save_avatar_visibility(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_avatars.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Avatar preference updated for this session.",
            ));
            return;
        };
        match runtime_for_avatars.block_on(core.set_show_avatars(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Avatar preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save avatar preference: {}",
                error,
            )),
        }
    });

    // Density and preview lines shape the same rows, so they save together.
    let app_weak = app.as_weak();
    let state_for_rows = Rc::clone(state);
    let runtime_for_rows = runtime.clone();
    app.on_save_list_rows(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let density = if app.get_mail_compact_rows() {
            flectar_mail_core::models::ListDensity::Compact
        } else {
            flectar_mail_core::models::ListDensity::Comfortable
        };
        let preview_lines = u8::try_from(app.get_mail_preview_lines().clamp(0, 3)).unwrap_or(1);
        let Some(core) = state_for_rows.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Message list preference updated for this session.",
            ));
            return;
        };
        match runtime_for_rows.block_on(core.set_list_rows(density, preview_lines)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Message list preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save message list preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_swipes = Rc::clone(state);
    let runtime_for_swipes = runtime.clone();
    app.global::<SwipeSettings>().on_choose(move |left, right| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let (Some(left_action), Some(right_action)) =
            (SwipeAction::parse(&left), SwipeAction::parse(&right))
        else {
            return;
        };
        let swipes = app.global::<SwipeSettings>();
        let previous = (swipes.get_left(), swipes.get_right());
        swipes.set_left(left);
        swipes.set_right(right);
        let Some(core) = state_for_swipes.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Message list preference updated for this session.",
            ));
            return;
        };
        match runtime_for_swipes.block_on(core.set_swipe_actions(left_action, right_action)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Message list preference saved.")),
            Err(error) => {
                swipes.set_left(previous.0);
                swipes.set_right(previous.1);
                app.set_sync_status(UiMessage::detail(
                    "Could not save message list preference: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_spelling = Rc::clone(state);
    let runtime_for_spelling = runtime.clone();
    app.on_save_spelling_enabled(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let languages = crate::spelling::service().and_then(|spelling| spelling.chosen_languages());
        save_spelling(
            &app,
            &state_for_spelling,
            &runtime_for_spelling,
            enabled,
            languages,
        );
    });

    let app_weak = app.as_weak();
    let state_for_contacts = Rc::clone(state);
    let runtime_for_contacts = runtime.clone();
    app.global::<SectionsUi>().on_save_contacts(move |enabled| {
        if let Some(app) = app_weak.upgrade() {
            save_section(&app, &state_for_contacts, &runtime_for_contacts, move |s| {
                s.contacts = enabled
            });
        }
    });

    let app_weak = app.as_weak();
    let state_for_calendar = Rc::clone(state);
    let runtime_for_calendar = runtime.clone();
    app.global::<SectionsUi>().on_save_calendar(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if !enabled && calendar_form::unsaved(&app) {
            return undo::tell(
                &app,
                UiMessage::plain("Save or close the event you're editing first."),
            );
        }
        save_section(&app, &state_for_calendar, &runtime_for_calendar, move |s| {
            s.calendar = enabled
        });
    });

    let app_weak = app.as_weak();
    let state_for_tabs = Rc::clone(state);
    let runtime_for_tabs = runtime.clone();
    app.on_save_show_tabs(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_tabs.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Tabs preference updated for this session.",
            ));
            return;
        };
        match runtime_for_tabs.block_on(core.set_show_tabs(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Tabs preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save tabs preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_grouping = Rc::clone(state);
    let runtime_for_grouping = runtime.clone();
    app.on_save_conversation_view(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let grouping = if enabled {
            MailGrouping::Conversations
        } else {
            MailGrouping::Messages
        };
        apply_mail_grouping(&app, &state_for_grouping, &runtime_for_grouping, grouping);
        let Some(core) = state_for_grouping.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Conversation view updated for this session.",
            ));
            return;
        };
        match runtime_for_grouping.block_on(core.set_conversation_view(enabled)) {
            Ok(()) => {
                // The app icon's count counts in the saved grouping.
                crate::notifications::recount();
                app.set_sync_status(UiMessage::plain("Conversation view preference saved."));
            }
            Err(error) => {
                let previous = if enabled {
                    MailGrouping::Messages
                } else {
                    MailGrouping::Conversations
                };
                apply_mail_grouping(&app, &state_for_grouping, &runtime_for_grouping, previous);
                app.set_sync_status(UiMessage::detail(
                    "Could not save conversation view preference: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_open_messages = Rc::clone(state);
    let runtime_for_open_messages = runtime.clone();
    app.on_save_keep_messages_open(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let core = state_for_open_messages.borrow().core.clone();
        match core
            .map(|core| runtime_for_open_messages.block_on(core.set_keep_messages_open(enabled)))
        {
            None => app.set_sync_status(UiMessage::plain(
                "Message-opening preference updated for this session.",
            )),
            Some(Ok(())) => {
                app.set_sync_status(UiMessage::plain("Message-opening preference saved."))
            }
            Some(Err(error)) => {
                app.set_keep_messages_open(!enabled);
                app.set_sync_status(UiMessage::detail(
                    "Could not save message-opening preference: {}",
                    error,
                ));
            }
        }
        // Turned off, only the active message stays open.
        if !app.get_keep_messages_open()
            && let Err(error) =
                render_current(&app, &state_for_open_messages, &runtime_for_open_messages)
        {
            app.set_render_status(UiMessage::detail("Message load failed: {}", error));
        }
    });

    let app_weak = app.as_weak();
    let state_for_date_groups = Rc::clone(state);
    let runtime_for_date_groups = runtime.clone();
    app.on_save_group_mail_by_date(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        state_for_date_groups.borrow_mut().mail_groups.clear();
        refresh_rows_only(&app, &state_for_date_groups, &runtime_for_date_groups);
        let Some(core) = state_for_date_groups.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Mail grouping is active for this session.",
            ));
            return;
        };
        match runtime_for_date_groups.block_on(core.set_group_mail_by_date(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Mail grouping preference saved.")),
            Err(error) => {
                app.set_group_mail_by_date(!enabled);
                refresh_rows_only(&app, &state_for_date_groups, &runtime_for_date_groups);
                app.set_sync_status(UiMessage::detail(
                    "Could not save mail grouping preference: {}",
                    error,
                ));
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_profiles = Rc::clone(state);
    let runtime_for_profiles = runtime.clone();
    app.on_save_mail_profile(move |profile_id, name, color| {
        let Some(app) = app_weak.upgrade() else {
            return Default::default();
        };
        let Some(core) = state_for_profiles.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Profile changes require local mail data."));
            return Default::default();
        };
        let profile_id = (!profile_id.trim().is_empty()).then(|| profile_id.to_string());
        let (mut settings, profile) = match runtime_for_profiles.block_on(core.save_mail_profile(
            profile_id,
            name.to_string(),
            theme::color_to_hex(color),
        )) {
            Ok(saved) => saved,
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not save profile: {}", error));
                return Default::default();
            }
        };
        // The editor's checked accounts become the profile's accounts.
        let members = app.get_profile_members();
        let mut failure = None;
        for member in members.iter() {
            let account_id = i64::from(member.id);
            let in_profile = profile.account_ids.contains(&account_id);
            let assignment = match (member.checked, in_profile) {
                (true, false) => Some(profile.id.clone()),
                (false, true) => None,
                _ => continue,
            };
            match runtime_for_profiles.block_on(core.assign_account_profile(account_id, assignment))
            {
                Ok(updated) => settings = updated,
                Err(error) => failure = Some(error),
            }
        }
        apply_account_presentation_settings(
            &app,
            &state_for_profiles,
            &runtime_for_profiles,
            &settings,
        );
        match failure {
            Some(error) => app.set_sync_status(UiMessage::detail(
                "Could not update account profile: {}",
                error,
            )),
            None => app.set_sync_status(UiMessage::plain("Profile saved.")),
        }
        profile.id.into()
    });

    let checked = |app: &AppWindow| {
        app.get_profile_members()
            .iter()
            .filter(|member| member.checked)
            .map(|member| member.id)
            .collect::<Vec<_>>()
    };
    let prepared = Rc::new(RefCell::new(Vec::new()));
    let app_weak = app.as_weak();
    let members_opened = Rc::clone(&prepared);
    app.global::<ProfileEditor>().on_members_changed(move || {
        app_weak
            .upgrade()
            .is_some_and(|app| checked(&app) != *members_opened.borrow())
    });

    let app_weak = app.as_weak();
    app.on_prepare_profile_members(move |profile_id, checked_account| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let rows = connected_account_rows(&app)
            .into_iter()
            .map(|account| {
                let member = !profile_id.is_empty() && account.profile_id == profile_id;
                ProfileMemberRow {
                    id: account.id,
                    name: account.name,
                    email: account.email,
                    initials: account.initials,
                    avatar_tone: account.avatar_tone,
                    avatar: account.avatar_small,
                    has_avatar: account.has_avatar,
                    other_profile: if member {
                        Default::default()
                    } else {
                        account.profile_name
                    },
                    checked: member || account.id == checked_account,
                }
            })
            .collect::<Vec<_>>();
        app.set_profile_members(ModelRc::new(VecModel::from(rows)));
        *prepared.borrow_mut() = checked(&app);
    });

    let app_weak = app.as_weak();
    let state_for_profile_assignment = Rc::clone(state);
    let runtime_for_profile_assignment = runtime.clone();
    app.on_assign_account_profile(move |account_id, profile_id| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_profile_assignment.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Profile changes require local mail data."));
            return;
        };
        let profile_id = (!profile_id.trim().is_empty()).then(|| profile_id.to_string());
        match runtime_for_profile_assignment
            .block_on(core.assign_account_profile(i64::from(account_id), profile_id))
        {
            Ok(settings) => {
                apply_account_presentation_settings(
                    &app,
                    &state_for_profile_assignment,
                    &runtime_for_profile_assignment,
                    &settings,
                );
                app.set_sync_status(UiMessage::plain("Account profile updated."));
            }
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not update account profile: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_account_color = Rc::clone(state);
    let runtime_for_account_color = runtime.clone();
    app.on_save_account_color(move |account_id, color, generated| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_account_color.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Account color changes require local mail data.",
            ));
            return;
        };
        let color = (!generated).then(|| theme::color_to_hex(color));
        match runtime_for_account_color
            .block_on(core.set_account_color(i64::from(account_id), color))
        {
            Ok(settings) => {
                apply_account_presentation_settings(
                    &app,
                    &state_for_account_color,
                    &runtime_for_account_color,
                    &settings,
                );
                app.set_sync_status(UiMessage::plain("Account color updated."));
            }
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not update account color: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_active_profile = Rc::clone(state);
    let runtime_for_active_profile = runtime.clone();
    app.on_select_mail_profile(move |profile_id| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_active_profile.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Profile changes require local mail data."));
            return;
        };
        let profile_id = (!profile_id.trim().is_empty()).then(|| profile_id.to_string());
        match runtime_for_active_profile.block_on(core.set_active_mail_profile(profile_id)) {
            Ok(settings) => apply_account_presentation_settings(
                &app,
                &state_for_active_profile,
                &runtime_for_active_profile,
                &settings,
            ),
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not switch profile: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_profile_delete = Rc::clone(state);
    let runtime_for_profile_delete = runtime.clone();
    app.on_delete_mail_profile(move |profile_id| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_profile_delete.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Profile changes require local mail data."));
            return;
        };
        match runtime_for_profile_delete.block_on(core.delete_mail_profile(profile_id.to_string()))
        {
            Ok(settings) => {
                apply_account_presentation_settings(
                    &app,
                    &state_for_profile_delete,
                    &runtime_for_profile_delete,
                    &settings,
                );
                app.set_sync_status(UiMessage::plain("Profile deleted."));
            }
            Err(error) => {
                app.set_sync_status(UiMessage::detail("Could not delete profile: {}", error))
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_marker_visibility = Rc::clone(state);
    let runtime_for_marker_visibility = runtime.clone();
    app.on_save_account_markers_visibility(move |enabled| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_marker_visibility.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Marker preference is active for this session.",
            ));
            state_for_marker_visibility
                .borrow_mut()
                .account_presentation
                .show_markers = enabled;
            refresh_rows_only(
                &app,
                &state_for_marker_visibility,
                &runtime_for_marker_visibility,
            );
            return;
        };
        match runtime_for_marker_visibility.block_on(core.set_show_account_badges(enabled)) {
            Ok(settings) => {
                apply_account_presentation_settings(
                    &app,
                    &state_for_marker_visibility,
                    &runtime_for_marker_visibility,
                    &settings,
                );
                app.set_sync_status(UiMessage::plain("Mail-list marker preference saved."));
            }
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save mail-list marker preference: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_workspace_layout = Rc::clone(state);
    let runtime_for_workspace_layout = runtime.clone();
    app.on_save_workspace_layout(move |layout| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_workspace_layout.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Workspace layout updated for this session.",
            ));
            return;
        };
        match runtime_for_workspace_layout.block_on(core.set_workspace_layout(layout.as_str())) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Workspace layout preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save workspace layout: {}",
                error,
            )),
        }
    });

    let app_weak = app.as_weak();
    let state_for_list_pane_width = Rc::clone(state);
    let runtime_for_list_pane_width = runtime.clone();
    app.on_save_workspace_list_pane_width(move |width| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let width =
            flectar_mail_core::models::normalized_workspace_list_pane_width(width.round() as i64);
        app.set_workspace_list_pane_width(width as f32);
        app.global::<crate::ListColumnsUi>().set_width_before(0.0);
        let Some(core) = state_for_list_pane_width.borrow().core.clone() else {
            return;
        };
        if let Err(error) =
            runtime_for_list_pane_width.block_on(core.set_workspace_list_pane_width(width, None))
        {
            app.set_sync_status(UiMessage::detail(
                "Could not save list pane width: {}",
                error,
            ));
        }
    });

    let app_weak = app.as_weak();
    let state_for_sidebar_width = Rc::clone(state);
    let runtime_for_sidebar_width = runtime.clone();
    app.global::<crate::SidebarPane>().on_save(move |width| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        // The interface says 0 for the look's own width.
        let width = (width > 0.0).then_some(width.round() as i64);
        let Some(core) = state_for_sidebar_width.borrow().core.clone() else {
            return;
        };
        if let Err(error) =
            runtime_for_sidebar_width.block_on(core.set_workspace_sidebar_width(width))
        {
            app.set_sync_status(UiMessage::detail("Could not save the sidebar: {}", error));
        }
    });

    register_event_reminder_callbacks(app, state, runtime);
}

/// The default reminders Settings offers, in minutes before an event, in
/// step with `lead-choices` in ui/event-reminders.slint. An event's details
/// offer them too.
pub(crate) const REMINDER_LEADS: [i64; 10] = [0, 5, 10, 15, 30, 60, 120, 1440, 2880, 10_080];
/// The snoozes it offers, in minutes, in step with `snooze-choices` there.
const SNOOZE_MINUTES: [i64; 5] = [5, 10, 15, 30, 60];

/// Take tracking out of links in mail, or keep it. Links already laid out
/// follow when they show, copy or open.
pub(crate) fn apply_link_tracking(app: &AppWindow, enabled: bool) {
    app.global::<LinkTracking>().set_remove(enabled);
    crate::link_cleaning::set_enabled(enabled);
}

/// Let keys that type a character act on mail, or not, in every window.
pub(crate) fn apply_single_keys(app: &AppWindow, enabled: bool) {
    app.global::<Shortcuts>().set_single_keys(enabled);
    #[cfg(desktop)]
    crate::reader_window::single_keys_changed(enabled);
}

/// Show this device's reminder settings.
pub(crate) fn apply_event_reminders(
    app: &AppWindow,
    settings: &flectar_mail_core::models::Settings,
) {
    let reminders = app.global::<EventReminders>();
    reminders.set_enabled(settings.event_reminders);
    reminders.set_defaults(ModelRc::new(VecModel::from(lead_choices(
        &settings.default_reminders,
    ))));
    reminders.set_most_defaults(
        i32::try_from(flectar_mail_core::MAX_DEFAULT_REMINDERS).unwrap_or(i32::MAX),
    );
    let snooze = SNOOZE_MINUTES
        .iter()
        .position(|&minutes| minutes == settings.reminder_snooze_minutes)
        .unwrap_or(0);
    reminders.set_snooze_index(i32::try_from(snooze).unwrap_or(0));
    reminders.set_sound(settings.reminder_sound != "none");
}

/// The default reminders as Settings offers them: their places in
/// [`REMINDER_LEADS`], once each, in the order kept. Settings only keeps
/// those it offers.
fn lead_choices(minutes: &[i64]) -> Vec<i32> {
    let mut choices = Vec::new();
    for minutes in minutes {
        if let Some(choice) = REMINDER_LEADS
            .iter()
            .position(|lead| lead == minutes)
            .and_then(|choice| i32::try_from(choice).ok())
            && !choices.contains(&choice)
        {
            choices.push(choice);
        }
    }
    choices.truncate(flectar_mail_core::MAX_DEFAULT_REMINDERS);
    choices
}

/// The default reminders in `choices`, in minutes.
fn offered_minutes(choices: &[i32]) -> Vec<i64> {
    choices
        .iter()
        .filter_map(|&choice| REMINDER_LEADS.get(usize::try_from(choice).ok()?).copied())
        .collect()
}

/// The reminder to add to `minutes`: the next one offered after the
/// longest, else the longest one left; a quarter of an hour for the first.
pub(crate) fn next_lead(minutes: &[i64]) -> Option<i64> {
    let Some(&longest) = minutes.iter().max() else {
        return Some(15);
    };
    let left = || {
        REMINDER_LEADS
            .into_iter()
            .filter(|lead| !minutes.contains(lead))
    };
    left()
        .find(|&lead| lead > longest)
        .or_else(|| left().next_back())
}

/// The default reminder to add to `choices`, as [`next_lead`] has it.
fn next_lead_choice(choices: &[i32]) -> Option<i32> {
    let lead = next_lead(&offered_minutes(choices))?;
    let choice = REMINDER_LEADS.iter().position(|&offered| offered == lead)?;
    i32::try_from(choice).ok()
}

/// Settings' reminder choices: on or off, the default reminders, the snooze
/// and the sound. Each change is kept at once.
fn register_event_reminder_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let reminders = app.global::<EventReminders>();
    let save = {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        Rc::new(move |choices: Vec<i32>| {
            if let Some(app) = app.upgrade() {
                save_event_reminders(&app, &state, &runtime, choices);
            }
        })
    };
    let kept = |app: &slint::Weak<AppWindow>| -> Vec<i32> {
        app.upgrade()
            .map(|app| {
                app.global::<EventReminders>()
                    .get_defaults()
                    .iter()
                    .collect()
            })
            .unwrap_or_default()
    };

    let (app_weak, save_all) = (app.as_weak(), Rc::clone(&save));
    reminders.on_save(move || save_all(kept(&app_weak)));

    let (app_weak, save_added) = (app.as_weak(), Rc::clone(&save));
    reminders.on_add_default(move || {
        let mut choices = kept(&app_weak);
        if choices.len() >= flectar_mail_core::MAX_DEFAULT_REMINDERS {
            return;
        }
        if let Some(choice) = next_lead_choice(&choices) {
            choices.push(choice);
            save_added(choices);
        }
    });

    let (app_weak, save_changed) = (app.as_weak(), Rc::clone(&save));
    reminders.on_change_default(move |row, choice| {
        let mut choices = kept(&app_weak);
        let Some(slot) = usize::try_from(row).ok().filter(|&row| row < choices.len()) else {
            return;
        };
        if choices.contains(&choice) {
            // Chosen twice is the same reminder: the row merges with the other.
            choices.remove(slot);
        } else {
            choices[slot] = choice;
        }
        save_changed(choices);
    });

    let (app_weak, save_removed) = (app.as_weak(), save);
    reminders.on_remove_default(move |row| {
        let mut choices = kept(&app_weak);
        if let Some(slot) = usize::try_from(row).ok().filter(|&row| row < choices.len()) {
            choices.remove(slot);
            save_removed(choices);
        }
    });
}

/// Keep Settings' reminder choices, with `choices` as the default
/// reminders, and show what was kept.
fn save_event_reminders(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    choices: Vec<i32>,
) {
    let reminders = app.global::<EventReminders>();
    let Some(core) = state.borrow().core.clone() else {
        app.set_sync_status(UiMessage::plain(
            "Notification preferences are active for this session.",
        ));
        return;
    };
    let defaults = offered_minutes(&choices);
    let snooze = usize::try_from(reminders.get_snooze_index())
        .ok()
        .and_then(|index| SNOOZE_MINUTES.get(index).copied())
        .unwrap_or(SNOOZE_MINUTES[0]);
    let saved = runtime.block_on(core.set_event_reminders(
        reminders.get_enabled(),
        defaults,
        snooze,
        reminders.get_sound(),
    ));
    match saved {
        Ok(()) => {
            // Whether reminders keep the checks in the background going.
            crate::notifications::preferences_changed();
            app.set_sync_status(UiMessage::plain("Notification preferences saved."))
        }
        Err(error) => {
            app.set_sync_status(UiMessage::detail("Could not save notifications: {}", error))
        }
    }
    // Show what is kept, as the rows are rebuilt from it.
    if let Ok(settings) = runtime.block_on(core.load_settings()) {
        apply_event_reminders(app, &settings);
    }
}

/// Both entry points share one asynchronous persistence path and busy state.
/// Check spelling or not, in `languages` or the system's, from the settings or a message's
/// menu. Open messages follow at once.
pub(super) fn save_spelling(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    enabled: bool,
    languages: Option<Vec<String>>,
) {
    crate::spelling::apply_settings(enabled, languages.clone());
    crate::spelling::apply_to_window(app);
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    if let Err(error) = runtime.block_on(core.set_spelling(enabled, languages)) {
        app.set_sync_status(UiMessage::detail(
            "Could not save spelling preference: {}",
            error,
        ));
    }
}

pub(super) fn register_oauth_settings_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let weak = app.as_weak();
    let single_state = Rc::clone(state);
    let single_runtime = runtime.clone();
    app.on_save_oauth_app(move |provider, client_id, client_secret| {
        let Some(app) = weak.upgrade() else { return };
        let (google, microsoft) = match provider.as_str() {
            "gmail" => (
                Some((client_id.to_string(), client_secret.to_string())),
                None,
            ),
            "microsoft" => (None, Some(client_id.to_string())),
            _ => return,
        };
        save_oauth_settings(
            &app,
            &single_state,
            &single_runtime,
            google,
            microsoft,
            false,
        );
    });

    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    app.on_save_oauth_apps(move |google_id, google_secret, microsoft_id| {
        let Some(app) = weak.upgrade() else { return };
        save_oauth_settings(
            &app,
            &state,
            &runtime,
            Some((google_id.to_string(), google_secret.to_string())),
            Some(microsoft_id.to_string()),
            true,
        );
    });
}

fn save_oauth_settings(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    google: Option<(String, String)>,
    microsoft: Option<String>,
    close_dialog: bool,
) {
    if app.get_oauth_settings_saving() || app.get_oauth_in_progress() {
        return;
    }
    let Some(core) = state.borrow().core.clone() else {
        let message = UiMessage::plain("Local mail data is unavailable. Retry startup.");
        app.set_sync_status(message.clone());
        app.set_oauth_settings_error(ui_message::translated(app, &message));
        return;
    };
    let update_google = google.is_some();
    let update_microsoft = microsoft.is_some();
    app.set_oauth_settings_error("".into());
    app.set_oauth_settings_saving(true);
    let weak = app.as_weak();
    runtime.spawn(async move {
        let result = core.set_oauth_apps(google, microsoft).await;
        let _ = weak.upgrade_in_event_loop(move |app| {
            app.set_oauth_settings_saving(false);
            match result {
                Ok(settings) => {
                    if update_google {
                        app.set_google_client_id(settings.google_client_id.clone().into());
                        app.set_google_client_secret(settings.google_client_secret.clone().into());
                    }
                    if update_microsoft {
                        app.set_ms_client_id(settings.ms_client_id.clone().into());
                    }
                    app.set_custom_oauth_configured(startup::custom_oauth_configured(
                        &settings.google_client_id,
                        &settings.ms_client_id,
                    ));
                    startup::refresh_oauth_availability(&app);
                    app.set_sync_status(UiMessage::plain("OAuth app keys saved."));
                    if close_dialog {
                        app.set_oauth_setup_open(false);
                    }
                }
                Err(error) => {
                    let message = UiMessage::detail("OAuth settings failed: {}", error);
                    app.set_sync_status(message.clone());
                    app.set_oauth_settings_error(ui_message::translated(&app, &message));
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hiding_settings_discards_an_unsaved_palette() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let theme = app.global::<AppTheme>();
        let draft = app.global::<ThemeDraft>();
        let saved = theme.get_custom_light_primary();
        app.invoke_open_settings();
        slint::platform::update_timers_and_animations();

        // The editor previews a color before it is saved.
        draft.invoke_begin();
        theme.set_custom_light_primary(slint::Color::from_rgb_u8(0xff, 0, 0));
        app.invoke_close_settings();
        slint::platform::update_timers_and_animations();
        assert_eq!(theme.get_custom_light_primary(), saved);
        assert!(!draft.get_dirty());

        // A saved palette stays.
        app.invoke_open_settings();
        slint::platform::update_timers_and_animations();
        draft.invoke_begin();
        let chosen = slint::Color::from_rgb_u8(0, 0x80, 0);
        theme.set_custom_light_primary(chosen);
        draft.set_dirty(false);
        app.invoke_close_settings();
        slint::platform::update_timers_and_animations();
        assert_eq!(theme.get_custom_light_primary(), chosen);
    }

    #[test]
    fn default_reminders_show_once_each_as_offered() {
        // A quarter of an hour, a day, the quarter again, 7 minutes, which
        // isn't offered, and a week.
        assert_eq!(lead_choices(&[15, 1440, 15, 7, 10_080]), [3, 7, 9]);
        assert_eq!(lead_choices(&[0, 5, 10, 15, 30, 60]), [0, 1, 2, 3, 4]);
        assert!(lead_choices(&[]).is_empty());
    }

    #[test]
    fn an_added_reminder_comes_after_the_longest() {
        assert_eq!(next_lead_choice(&[]), Some(3));
        assert_eq!(next_lead_choice(&[7, 3]), Some(8));
        // Nothing after a week: the longest one left.
        assert_eq!(next_lead_choice(&[3, 9]), Some(8));
        assert_eq!(next_lead_choice(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]), None);
        // An event's own reminder, such as 45 minutes from another app,
        // counts for the longest.
        assert_eq!(next_lead(&[45]), Some(60));
        assert_eq!(next_lead(&[20_000]), Some(10_080));
    }
}
