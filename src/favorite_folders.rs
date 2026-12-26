//! Folders kept at the top of the sidebar (#1486). A favorite stays in its
//! account too. Each row names the account, since most of them are an Inbox.
//! Favorites can be put in any order, and Flectar Mail Sync takes them to
//! the other devices.

use super::*;
use flectar_mail_core::accounts::mailbox_key;
use flectar_mail_core::models::{FavoriteFolder, LOCAL_MAIL_FAVORITE_KEY};

/// The folder id of each favorite the sidebar can show, in Favorites' order.
pub(super) fn folder_ids(
    favorites: &[FavoriteFolder],
    mailboxes: &[mail::MailboxEntry],
    account_keys: &HashMap<i64, String>,
) -> Vec<i64> {
    favorites
        .iter()
        .filter_map(|favorite| {
            mailboxes.iter().find_map(|mailbox| {
                (mailbox.folder_id >= 0
                    && mailbox.path == favorite.path
                    && account_keys
                        .get(&mailbox.account_id)
                        .is_some_and(|key| key == &favorite.account))
                .then_some(mailbox.folder_id)
            })
        })
        .collect()
}

/// Account id to the key Favorites store, from the accounts the window has.
pub(super) fn account_keys(state: &InboxState) -> HashMap<i64, String> {
    let mut keys = HashMap::new();
    for account in &state.connected_accounts {
        keys.insert(account.id, mailbox_key(&account.email));
    }
    for config in &state.account_configs {
        keys.entry(config.id)
            .or_insert_with(|| mailbox_key(&config.email));
    }
    if let Some(local) = &state.local_mail {
        keys.insert(local.account_id, LOCAL_MAIL_FAVORITE_KEY.to_owned());
    }
    keys
}

thread_local! {
    static LOCAL_MAIL_NAME: RefCell<String> = RefCell::new("on this device".into());
}

/// The window's name for mail kept on this device, for searching Favorites.
pub(super) fn set_local_mail_name(name: &str) {
    LOCAL_MAIL_NAME.set(name.to_lowercase());
}

/// The stored place a visible favorite should move to, skipping favorites
/// whose folder is not in the sidebar just now.
fn moved_index(
    favorites: &[FavoriteFolder],
    mailboxes: &[mail::MailboxEntry],
    account_keys: &HashMap<i64, String>,
    folder_id: i64,
    delta: i32,
) -> Option<usize> {
    let visible = favorites
        .iter()
        .enumerate()
        .filter_map(|(index, favorite)| {
            mailboxes.iter().find_map(|mailbox| {
                (mailbox.folder_id >= 0
                    && mailbox.path == favorite.path
                    && account_keys
                        .get(&mailbox.account_id)
                        .is_some_and(|key| key == &favorite.account))
                .then_some((index, mailbox.folder_id))
            })
        })
        .collect::<Vec<_>>();
    let from = visible.iter().position(|(_, id)| *id == folder_id)?;
    let to = from as i32 + delta;
    if to < 0 || to as usize >= visible.len() {
        return None;
    }
    Some(visible[to as usize].0)
}

/// Marks the folders that are in Favorites.
pub(super) fn mark(rows: &mut [MailboxRow], favorite_ids: &[i64]) {
    let favorite_ids = favorite_ids.iter().copied().collect::<HashSet<_>>();
    for row in rows {
        row.favorite = favorite_ids.contains(&i64::from(row.folder_id));
    }
}

/// Puts Favorites at the top of the sidebar, above All accounts.
pub(super) fn place(
    rows: &mut Vec<SidebarRow>,
    favorite_ids: &[i64],
    mailboxes: &[MailboxRow],
    collapsed: &HashSet<String>,
    query: &str,
    local_mail: Option<i32>,
) {
    let favorites = self::rows(favorite_ids, mailboxes, collapsed, query, local_mail);
    if favorites.is_empty() {
        return;
    }
    rows.splice(0..0, favorites);
}

fn favorite_matches(mailbox: &MailboxRow, query: &str, local_mail: Option<i32>) -> bool {
    if query.is_empty() {
        return true;
    }
    mailbox.label.to_lowercase().contains(query)
        || mailbox.context.to_lowercase().contains(query)
        || crate::sidebar_model::mailbox_name_matches(mailbox.role, query)
        || (mailbox.context.is_empty()
            && local_mail == Some(mailbox.account_id)
            && LOCAL_MAIL_NAME.with_borrow(|name| name.contains(query)))
}

fn rows(
    favorite_ids: &[i64],
    mailboxes: &[MailboxRow],
    collapsed: &HashSet<String>,
    query: &str,
    local_mail: Option<i32>,
) -> Vec<SidebarRow> {
    let query = query.trim().to_lowercase();
    let searching = !query.is_empty();
    let shown = favorite_ids
        .iter()
        .filter_map(|id| {
            mailboxes.iter().find(|mailbox| {
                i64::from(mailbox.folder_id) == *id && favorite_matches(mailbox, &query, local_mail)
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if shown.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![SidebarRow {
        key: "favorites".into(),
        kind: SidebarRowKind::FavoritesHeading,
        open: searching || !collapsed.contains("favorites"),
        show_row: true,
        ..Default::default()
    }];
    // A search still finds a favorite whose section is shut.
    if !searching && collapsed.contains("favorites") {
        return rows;
    }
    rows.extend(shown.into_iter().map(|mut mailbox| {
        mailbox.depth = 0;
        mailbox.has_children = false;
        mailbox.expanded = true;
        mailbox.favorite = true;
        SidebarRow {
            key: format!("favorite:{}", mailbox.folder_id).into(),
            kind: SidebarRowKind::Favorite,
            mailbox,
            show_row: true,
            ..Default::default()
        }
    }));
    rows
}

/// Shows the saved Favorites: the sidebar redraws.
pub(super) fn apply(state: &Rc<RefCell<InboxState>>, favorites: Vec<FavoriteFolder>) {
    let changed = {
        let mut state = state.borrow_mut();
        let changed = state.favorite_folders != favorites;
        state.favorite_folders = favorites;
        changed
    };
    if changed {
        refresh_sidebar(state);
    }
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

impl Controller {
    fn change(
        &self,
        work: impl FnOnce(
            mail::CoreMailSource,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
        > + Send
        + 'static,
    ) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        // The sidebar state stays on the UI thread: the core work runs on the
        // runtime, then this local task shows Favorites as they are now.
        let task = self.runtime.spawn(async move {
            let result = work(core.clone()).await;
            let favorites = core.favorite_folders().await.ok();
            (result, favorites)
        });
        let abort = task.abort_handle();
        let app = self.app.clone();
        let state = Rc::clone(&self.state);
        let spawned = slint::spawn_local(async move {
            let Ok((result, favorites)) = task.await else {
                return;
            };
            let Some(app) = app.upgrade() else {
                return;
            };
            if let Err(error) = result {
                crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not save Favorites: {}", error),
                );
            }
            if let Some(favorites) = favorites {
                apply(&state, favorites);
            }
        });
        if spawned.is_err() {
            abort.abort();
        }
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    });
    let favorite = Rc::clone(&controller);
    app.on_set_folder_favorite(move |folder_id, favorite_on| {
        let folder_id = i64::from(folder_id);
        favorite.change(move |core| {
            Box::pin(async move { core.set_folder_favorite(folder_id, favorite_on).await })
        });
    });
    let moved = Rc::clone(&controller);
    app.on_move_favorite_folder(move |folder_id, delta| {
        let folder_id = i64::from(folder_id);
        let favorites = moved.state.borrow().favorite_folders.clone();
        let keys = account_keys(&moved.state.borrow());
        let mailboxes = moved.state.borrow().mailboxes.clone();
        let Some(to) = moved_index(&favorites, &mailboxes, &keys, folder_id, delta) else {
            return;
        };
        moved.change(move |core| {
            Box::pin(async move { core.move_favorite_folder(folder_id, to).await })
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(account_id: i64, folder_id: i64, path: &str, label: &str) -> mail::MailboxEntry {
        mail::MailboxEntry {
            account_id,
            folder_id,
            path: path.into(),
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: true,
            can_create_children: false,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            mail_rights: Default::default(),
            label: label.into(),
            scope: Some(Scope::Folder(folder_id)),
            context: format!("Account {account_id}"),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 2,
        }
    }

    #[test]
    fn favorites_resolve_by_account_and_path_and_keep_their_order() {
        let mailboxes = [
            mailbox(1, 10, "INBOX", "Inbox"),
            mailbox(2, 20, "INBOX", "Inbox"),
            mailbox(1, 11, "Notes", "Notes"),
        ];
        let keys = HashMap::from([(1, "one@example.com".into()), (2, "two@example.com".into())]);
        let favorites = [
            FavoriteFolder {
                account: "two@example.com".into(),
                path: "INBOX".into(),
            },
            FavoriteFolder {
                account: "one@example.com".into(),
                path: "Notes".into(),
            },
            FavoriteFolder {
                account: "gone@example.com".into(),
                path: "INBOX".into(),
            },
        ];
        assert_eq!(folder_ids(&favorites, &mailboxes, &keys), [20, 11]);
        // Moving the later visible favorite up lands it in the stored list
        // past the favorite whose account is gone.
        assert_eq!(moved_index(&favorites, &mailboxes, &keys, 11, -1), Some(0));
        assert_eq!(moved_index(&favorites, &mailboxes, &keys, 20, 1), Some(1));
        assert_eq!(moved_index(&favorites, &mailboxes, &keys, 20, -1), None);
    }

    #[test]
    fn favorites_sit_above_the_rest_of_the_sidebar() {
        let mailboxes = [
            MailboxRow {
                folder_id: 20,
                label: "Inbox".into(),
                context: "Home".into(),
                count: "3".into(),
                scope: "Account:2:Inbox".into(),
                refused: true,
                ..Default::default()
            },
            MailboxRow {
                folder_id: 11,
                label: "Notes".into(),
                context: "Work".into(),
                ..Default::default()
            },
        ];
        let mut rows = vec![SidebarRow {
            key: "unified-heading".into(),
            kind: SidebarRowKind::UnifiedHeading,
            show_row: true,
            ..Default::default()
        }];
        place(&mut rows, &[20, 11], &mailboxes, &HashSet::new(), "", None);
        assert_eq!(rows[0].kind, SidebarRowKind::FavoritesHeading);
        assert_eq!(rows[1].kind, SidebarRowKind::Favorite);
        assert_eq!(rows[1].mailbox.folder_id, 20);
        assert_eq!(rows[1].mailbox.context.as_str(), "Home");
        assert_eq!(rows[2].mailbox.folder_id, 11);
        assert_eq!(rows[3].kind, SidebarRowKind::UnifiedHeading);
        // The folder stays in the rest of the sidebar.
        assert!(rows[1].mailbox.favorite);
        assert!(rows[1].mailbox.refused);
    }

    #[test]
    fn a_search_finds_a_favorite_whose_section_is_shut() {
        let mailboxes = [MailboxRow {
            folder_id: 11,
            account_id: 1,
            role: MailboxRole::Inbox,
            label: "Inbox".into(),
            context: "Work".into(),
            refused: true,
            ..Default::default()
        }];
        crate::sidebar_model::set_mailbox_names_for_test(&[(MailboxRole::Inbox, "Posteingang")]);
        let mut rows = Vec::new();
        place(
            &mut rows,
            &[11],
            &mailboxes,
            &HashSet::from(["favorites".into()]),
            "posteingang",
            None,
        );
        assert_eq!(rows[0].kind, SidebarRowKind::FavoritesHeading);
        assert!(rows[0].open);
        assert_eq!(rows[1].kind, SidebarRowKind::Favorite);
        assert!(rows[1].mailbox.refused);
        crate::sidebar_model::set_mailbox_names_for_test(&[]);
    }
}
