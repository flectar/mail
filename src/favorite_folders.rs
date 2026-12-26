//! Folders kept at the top of the sidebar (#1486). Each stays in its account
//! too, and its row says which account that is, since most are an Inbox.

use super::*;

/// The favorites the sidebar shows, in their order.
fn shown<'a>(
    favorites: &[i64],
    mailboxes: &'a [mail::MailboxEntry],
) -> Vec<&'a mail::MailboxEntry> {
    let places = favorites
        .iter()
        .enumerate()
        .map(|(place, id)| (*id, place))
        .collect::<HashMap<_, _>>();
    if places.is_empty() {
        return Vec::new();
    }
    let mut shown = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_selectable && !mailbox.is_account)
        .filter_map(|mailbox| Some((*places.get(&mailbox.folder_id)?, mailbox)))
        .collect::<Vec<_>>();
    shown.sort_by_key(|(place, _)| *place);
    shown.into_iter().map(|(_, mailbox)| mailbox).collect()
}

/// Puts the favorites at the top of the sidebar, and marks their folders in
/// the accounts below, whose menus take them off again.
pub(super) fn place(
    rows: &mut Vec<SidebarRow>,
    favorites: &[i64],
    mailboxes: &[mail::MailboxEntry],
    labels: &[flectar_mail_core::models::Label],
    refused: impl Fn(i64) -> bool,
    collapsed: &HashSet<String>,
) {
    let shown = shown(favorites, mailboxes);
    if shown.is_empty() {
        return;
    }
    let ids = shown
        .iter()
        .filter_map(|mailbox| i32::try_from(mailbox.folder_id).ok())
        .collect::<HashSet<_>>();
    for row in rows.iter_mut() {
        row.mailbox.favorite =
            row.kind == SidebarRowKind::Folder && ids.contains(&row.mailbox.folder_id);
    }
    let open = !collapsed.contains("favorites");
    let heading = SidebarRow {
        key: "favorites".into(),
        kind: SidebarRowKind::FavoritesSection,
        open,
        show_row: true,
        ..Default::default()
    };
    rows.insert(0, heading);
    if !open {
        return;
    }
    let several_accounts = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_account)
        .nth(1)
        .is_some();
    let entries = shown
        .into_iter()
        .map(|mailbox| mail::MailboxEntry {
            // A row of its own, without the folders in it. What changes the
            // folder itself stays with the folder.
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            can_create_children: false,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            context: if several_accounts {
                mailbox.context.clone()
            } else {
                String::new()
            },
            ..mailbox.clone()
        })
        .collect::<Vec<_>>();
    let favorites = make_mailbox_rows(&entries, &HashMap::new(), labels, &HashSet::new(), false);
    let favorites = favorites.into_iter().map(|mut mailbox| {
        mailbox.favorite = true;
        mailbox.refused = refused(i64::from(mailbox.folder_id));
        SidebarRow {
            key: format!("favorite:{}", mailbox.folder_id).into(),
            kind: SidebarRowKind::Favorite,
            mailbox,
            show_row: true,
            ..Default::default()
        }
    });
    rows.splice(1..1, favorites);
}

/// A folder of the sidebar on its way to the favorites.
struct DraggedFolder(i64);

fn dragged_folder(data: &DataTransfer) -> Option<i64> {
    let folder = data.user_data()?.downcast::<DraggedFolder>().ok()?;
    Some(folder.0)
}

/// Which favorite `folder` goes above once it's at `index` among the others,
/// with `None` for the end. Nothing if that is where it is.
fn above(shown: &[i64], folder: i64, index: usize) -> Option<Option<i64>> {
    if shown.get(index) == Some(&folder) {
        return None;
    }
    Some(shown.iter().copied().filter(|id| *id != folder).nth(index))
}

/// Where a folder let go above or `below` the favorite `target` goes, as
/// [`above`] says it. The heading is no favorite and comes before them all.
fn dropped(shown: &[i64], folder: i64, target: i64, below: bool) -> Option<Option<i64>> {
    if target == folder {
        return None;
    }
    let index = shown
        .iter()
        .filter(|id| **id != folder)
        .position(|id| *id == target)
        .map_or(0, |index| index + usize::from(below));
    above(shown, folder, index)
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

impl Controller {
    fn shown(&self) -> Vec<i64> {
        let state = self.state.borrow();
        shown(&state.favorite_folders, &state.mailboxes)
            .into_iter()
            .map(|mailbox| mailbox.folder_id)
            .collect()
    }

    fn set(&self, folder: i64, favorite: bool) {
        self.change(move |core| async move { core.set_folder_favorite(folder, favorite).await });
    }

    fn place(&self, folder: i64, before: Option<i64>) {
        self.change(move |core| async move { core.place_favorite_folder(folder, before).await });
    }

    fn move_by(&self, folder: i64, step: i32) {
        let shown = self.shown();
        let index = shown
            .iter()
            .position(|id| *id == folder)
            .and_then(|index| index.checked_add_signed(step as isize))
            .filter(|index| *index < shown.len());
        if let Some(before) = index.and_then(|index| above(&shown, folder, index)) {
            self.place(folder, before);
        }
    }

    /// Changes the favorites and shows them as they are then.
    fn change<F>(&self, work: impl FnOnce(mail::CoreMailSource) -> F)
    where
        F: Future<Output = Result<(), String>> + Send + 'static,
    {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        let work = work(core.clone());
        let task = self.runtime.spawn(async move {
            let result = work.await;
            (result, core.favorite_folders().await)
        });
        let app = self.app.clone();
        let state = Rc::clone(&self.state);
        let _ = slint::spawn_local(async move {
            let Ok((result, favorites)) = task.await else {
                return;
            };
            if let Ok(favorites) = favorites {
                state.borrow_mut().favorite_folders = favorites;
                refresh_sidebar(&state);
            }
            if let (Err(error), Some(app)) = (result, app.upgrade()) {
                undo::tell(
                    &app,
                    UiMessage::detail("Could not save the sidebar: {}", error),
                );
            }
        });
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<FavoritesUi>();
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    });
    let this = Rc::clone(&controller);
    ui.on_set_favorite(move |folder, favorite| this.set(i64::from(folder), favorite));
    let this = Rc::clone(&controller);
    ui.on_move(move |folder, step| this.move_by(i64::from(folder), step));
    ui.on_make_transfer(|folder| {
        let mut transfer = DataTransfer::default();
        transfer.set_user_data(Rc::new(DraggedFolder(i64::from(folder))));
        transfer
    });
    ui.on_carries_folder(|data| dragged_folder(&data).is_some());
    let this = controller;
    ui.on_drop(move |data, target, below| {
        let Some(folder) = dragged_folder(&data) else {
            return false;
        };
        let Some(before) = dropped(&this.shown(), folder, i64::from(target), below) else {
            return false;
        };
        this.place(folder, before);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(account_id: i64, name: &str) -> mail::MailboxEntry {
        mail::MailboxEntry {
            is_account: true,
            label: name.into(),
            ..folder(account_id, -1, name, name)
        }
    }

    fn folder(account_id: i64, folder_id: i64, label: &str, account: &str) -> mail::MailboxEntry {
        mail::MailboxEntry {
            account_id,
            folder_id,
            parent_folder_id: 10,
            depth: 1,
            has_children: true,
            is_standard: false,
            is_selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            can_hide: true,
            mail_rights: Default::default(),
            label: label.into(),
            scope: Some(Scope::Folder(folder_id)),
            context: account.into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 2,
        }
    }

    fn mailboxes() -> Vec<mail::MailboxEntry> {
        vec![
            account(1, "Work"),
            folder(1, 10, "Projects", "Work"),
            folder(1, 11, "Notes", "Work"),
            account(2, "Home"),
            folder(2, 20, "Travel", "Home"),
        ]
    }

    fn sidebar(
        favorites: &[i64],
        mailboxes: &[mail::MailboxEntry],
        collapsed: &[&str],
    ) -> Vec<SidebarRow> {
        let mut rows = mailboxes
            .iter()
            .map(|mailbox| SidebarRow {
                kind: if mailbox.is_account {
                    SidebarRowKind::Account
                } else {
                    SidebarRowKind::Folder
                },
                mailbox: MailboxRow {
                    folder_id: mailbox.folder_id as i32,
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        let collapsed = collapsed.iter().map(|key| (*key).to_owned()).collect();
        place(
            &mut rows,
            favorites,
            mailboxes,
            &[],
            |id| id == 11,
            &collapsed,
        );
        rows
    }

    /// Favorites come first in their own order, with their account and
    /// unread mail. One this device doesn't show just now is left out.
    #[test]
    fn favorites_come_first_with_their_account() {
        let mut mailboxes = mailboxes();
        let rows = sidebar(&[20, 99, 11], &mailboxes, &[]);
        assert_eq!(rows[0].kind, SidebarRowKind::FavoritesSection);
        assert!(rows[0].open);
        let shown = rows[1..3]
            .iter()
            .map(|row| {
                assert_eq!(row.kind, SidebarRowKind::Favorite);
                assert_eq!(row.mailbox.depth, 0);
                assert!(!row.mailbox.has_children && !row.mailbox.can_delete);
                (
                    row.mailbox.label.as_str(),
                    row.mailbox.context.as_str(),
                    row.mailbox.count.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(shown, [("Travel", "Home", "2"), ("Notes", "Work", "2")]);
        let marked = rows[3..]
            .iter()
            .filter(|row| row.mailbox.favorite)
            .map(|row| row.mailbox.folder_id)
            .collect::<Vec<_>>();
        assert_eq!(marked, [11, 20]);
        assert!(!rows[1].mailbox.refused && rows[2].mailbox.refused);

        // With one account there is no other to tell it from.
        mailboxes.retain(|mailbox| mailbox.account_id == 1);
        let rows = sidebar(&[11], &mailboxes, &[]);
        assert_eq!(rows[1].mailbox.context.as_str(), "");

        let rows = sidebar(&[11], &mailboxes, &["favorites"]);
        assert!(!rows[0].open);
        assert_eq!(rows[1].kind, SidebarRowKind::Account);
        assert_eq!(
            sidebar(&[], &mailboxes, &[])[0].kind,
            SidebarRowKind::Account
        );
    }

    #[test]
    fn a_dragged_folder_lands_where_the_line_is() {
        let shown = [1, 2, 3];
        // Above and below another favorite.
        assert_eq!(dropped(&shown, 3, 1, false), Some(Some(1)));
        assert_eq!(dropped(&shown, 1, 2, true), Some(Some(3)));
        assert_eq!(dropped(&shown, 1, 3, true), Some(None));
        // Under the heading, and a folder that is no favorite yet.
        assert_eq!(dropped(&shown, 3, -1, true), Some(Some(1)));
        assert_eq!(dropped(&shown, 9, 2, false), Some(Some(2)));
        assert_eq!(dropped(&shown, 9, 3, true), Some(None));
        // Where it is already.
        assert_eq!(dropped(&shown, 2, 1, true), None);
        assert_eq!(dropped(&shown, 2, 3, false), None);
        assert_eq!(dropped(&shown, 2, 2, true), None);
        assert_eq!(dropped(&shown, 1, -1, true), None);
    }
}
