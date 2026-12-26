//! Folders and Gmail labels kept at the top of the sidebar (#1486). Each stays
//! in its account too, and its row says which account that is, since most are
//! an Inbox.

use super::*;
use flectar_mail_core::models::{Favorite, Label};
use flectar_mail_core::tasks::SpawnTask as _;

/// The favorites the sidebar shows, in their order.
fn shown(
    favorites: &[Favorite],
    mailboxes: &[mail::MailboxEntry],
    labels: &[Label],
) -> Vec<Favorite> {
    if favorites.is_empty() {
        return Vec::new();
    }
    let accounts = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_account)
        .map(|mailbox| mailbox.account_id)
        .collect::<HashSet<_>>();
    let folders = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_selectable && !mailbox.is_account)
        .map(|mailbox| Favorite::Folder(mailbox.folder_id));
    let labels = labels
        .iter()
        .filter(|label| {
            label
                .owner_account_id
                .is_some_and(|account| accounts.contains(&account))
        })
        .map(|label| Favorite::Label(label.id));
    let here = folders.chain(labels).collect::<HashSet<_>>();
    favorites
        .iter()
        .copied()
        .filter(|favorite| here.contains(favorite))
        .collect()
}

/// Marks the favorites' rows in their accounts, whose menus take them off
/// again.
pub(super) fn mark(rows: &mut [SidebarRow], favorites: &[Favorite]) {
    if favorites.is_empty() {
        return;
    }
    let favorites = favorites.iter().copied().collect::<HashSet<_>>();
    for row in rows {
        let favorite = match row.kind {
            SidebarRowKind::Folder => Favorite::Folder(row.mailbox.folder_id.into()),
            SidebarRowKind::AccountLabel => Favorite::Label(row.label.id.into()),
            _ => continue,
        };
        row.mailbox.favorite = favorites.contains(&favorite);
    }
}

/// Puts the favorites at the top of the sidebar.
pub(super) fn place(
    rows: &mut Vec<SidebarRow>,
    favorites: &[Favorite],
    mailboxes: &[mail::MailboxEntry],
    labels: &[Label],
    refused: impl Fn(i64) -> bool,
    collapsed: &HashSet<String>,
) {
    let shown = shown(favorites, mailboxes, labels);
    if shown.is_empty() {
        return;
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
    let accounts = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_account)
        .map(|mailbox| (mailbox.account_id, mailbox.label.as_str()))
        .collect::<HashMap<_, _>>();
    let several_accounts = accounts.len() > 1;
    let folder_row = |folder_id: i64| {
        let mailbox = mailboxes
            .iter()
            .find(|mailbox| mailbox.folder_id == folder_id && !mailbox.is_account)?;
        let entry = mail::MailboxEntry {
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
        };
        let mailbox = make_mailbox_rows(&[entry], &HashMap::new(), labels, &HashSet::new(), false)
            .into_iter()
            .next()?;
        Some(SidebarRow {
            key: format!("favorite:{folder_id}").into(),
            kind: SidebarRowKind::Favorite,
            mailbox: MailboxRow {
                favorite: true,
                refused: refused(folder_id),
                ..mailbox
            },
            show_row: true,
            ..Default::default()
        })
    };
    let label_row = |label_id: i64| {
        let label = labels.iter().find(|label| label.id == label_id)?;
        let account = *accounts.get(&label.owner_account_id?)?;
        let row = make_label_rows(std::slice::from_ref(label), None, "")
            .into_iter()
            .next()?;
        // The name without those of the labels it is in, as a folder has it.
        let name = label
            .name
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty());
        Some(SidebarRow {
            key: format!("favorite-label:{label_id}").into(),
            kind: SidebarRowKind::FavoriteLabel,
            label: MailLabelRow {
                display_name: name.unwrap_or(&label.name).into(),
                account_name: account.into(),
                gmail: true,
                ..row
            },
            mailbox: MailboxRow {
                favorite: true,
                context: if several_accounts {
                    account.into()
                } else {
                    Default::default()
                },
                ..Default::default()
            },
            show_row: true,
            ..Default::default()
        })
    };
    let favorites = shown
        .into_iter()
        .filter_map(|favorite| match favorite {
            Favorite::Folder(id) => folder_row(id),
            Favorite::Label(id) => label_row(id),
        })
        .collect::<Vec<_>>();
    rows.splice(1..1, favorites);
}

/// The row the interface means. The favorites' heading has none.
fn favorite(key: &FavoriteKey) -> Option<Favorite> {
    match (key.folder_id, key.label_id) {
        (folder @ 0.., _) => Some(Favorite::Folder(folder.into())),
        (_, label @ 0..) => Some(Favorite::Label(label.into())),
        _ => None,
    }
}

/// A row of the sidebar on its way to the favorites.
struct DraggedRow(Favorite);

fn dragged_row(data: &DataTransfer) -> Option<Favorite> {
    let row = data.user_data()?.downcast::<DraggedRow>().ok()?;
    Some(row.0)
}

/// Which favorite `moved` goes above once it's at `index` among the others,
/// with `None` for the end. Nothing if that is where it is.
fn above(shown: &[Favorite], moved: Favorite, index: usize) -> Option<Option<Favorite>> {
    if shown.get(index) == Some(&moved) {
        return None;
    }
    Some(shown.iter().copied().filter(|id| *id != moved).nth(index))
}

/// Where a row let go above or `below` the favorite `target` goes, as
/// [`above`] says it. The heading is no favorite and comes before them all.
fn dropped(
    shown: &[Favorite],
    moved: Favorite,
    target: Option<Favorite>,
    below: bool,
) -> Option<Option<Favorite>> {
    if target == Some(moved) {
        return None;
    }
    let index = shown
        .iter()
        .filter(|id| **id != moved)
        .position(|id| Some(*id) == target)
        .map_or(0, |index| index + usize::from(below));
    above(shown, moved, index)
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

impl Controller {
    fn shown(&self) -> Vec<Favorite> {
        let state = self.state.borrow();
        shown(&state.favorites, &state.mailboxes, &state.labels)
    }

    fn set(&self, favorite: Favorite, kept: bool) {
        self.change(move |core| async move { core.set_favorite(favorite, kept).await });
    }

    fn place(&self, moved: Favorite, before: Option<Favorite>) {
        self.change(move |core| async move { core.place_favorite(moved, before).await });
    }

    fn move_by(&self, moved: Favorite, step: i32) {
        let shown = self.shown();
        let index = shown
            .iter()
            .position(|id| *id == moved)
            .and_then(|index| index.checked_add_signed(step as isize))
            .filter(|index| *index < shown.len());
        if let Some(before) = index.and_then(|index| above(&shown, moved, index)) {
            self.place(moved, before);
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
        let task = self.runtime.spawn_task(async move {
            let result = work.await;
            (result, core.favorites().await)
        });
        let app = self.app.clone();
        let state = Rc::clone(&self.state);
        let _ = slint::spawn_local(async move {
            let Ok((result, favorites)) = task.await else {
                return;
            };
            if let Ok(favorites) = favorites {
                state.borrow_mut().favorites = favorites;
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
    ui.on_set_favorite(move |key, kept| {
        if let Some(row) = favorite(&key) {
            this.set(row, kept);
        }
    });
    let this = Rc::clone(&controller);
    ui.on_move(move |key, step| {
        if let Some(row) = favorite(&key) {
            this.move_by(row, step);
        }
    });
    ui.on_make_transfer(|key| {
        let mut transfer = DataTransfer::default();
        if let Some(row) = favorite(&key) {
            transfer.set_user_data(Rc::new(DraggedRow(row)));
        }
        transfer
    });
    ui.on_carries_folder(|data| dragged_row(&data).is_some());
    let this = controller;
    ui.on_drop(move |data, target, below| {
        let Some(moved) = dragged_row(&data) else {
            return false;
        };
        let Some(before) = dropped(&this.shown(), moved, favorite(&target), below) else {
            return false;
        };
        this.place(moved, before);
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

    fn label(id: i64, name: &str, account_id: i64) -> Label {
        Label {
            id,
            name: name.into(),
            color: "#22a06b".into(),
            keyword: name.into(),
            position: 0,
            owner_account_id: Some(account_id),
            is_auto: false,
            list_visibility: Default::default(),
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
        favorites: &[Favorite],
        mailboxes: &[mail::MailboxEntry],
        collapsed: &[&str],
    ) -> Vec<SidebarRow> {
        let labels = [label(5, "Trips/Rome", 2), label(6, "Elsewhere", 9)];
        let mut rows: Vec<SidebarRow> = mailboxes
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
        rows.push(SidebarRow {
            kind: SidebarRowKind::AccountLabel,
            label: MailLabelRow {
                id: 5,
                ..Default::default()
            },
            ..Default::default()
        });
        let collapsed = collapsed.iter().map(|key| (*key).to_owned()).collect();
        mark(&mut rows, favorites);
        place(
            &mut rows,
            favorites,
            mailboxes,
            &labels,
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
        let favorites = [20, 99, 11].map(Favorite::Folder);
        let rows = sidebar(&favorites, &mailboxes, &[]);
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
        let rows = sidebar(&favorites, &mailboxes, &[]);
        assert_eq!(rows[1].mailbox.context.as_str(), "");

        let rows = sidebar(&favorites, &mailboxes, &["favorites"]);
        assert!(!rows[0].open);
        assert_eq!(rows[1].kind, SidebarRowKind::Account);
        assert_eq!(
            sidebar(&[], &mailboxes, &[])[0].kind,
            SidebarRowKind::Account
        );
    }

    /// A Gmail label is a favorite as a folder is, in its color. One of an
    /// account the sidebar doesn't list is left out.
    #[test]
    fn a_gmail_label_shows_among_the_favorites() {
        let mailboxes = mailboxes();
        let favorites = [Favorite::Label(5), Favorite::Folder(11), Favorite::Label(6)];
        let rows = sidebar(&favorites, &mailboxes, &[]);
        assert_eq!(rows[1].kind, SidebarRowKind::FavoriteLabel);
        assert_eq!(rows[1].label.id, 5);
        assert_eq!(rows[1].label.name.as_str(), "Trips/Rome");
        assert_eq!(rows[1].label.display_name.as_str(), "Rome");
        assert_eq!(
            rows[1].label.color,
            slint::Color::from_rgb_u8(0x22, 0xa0, 0x6b)
        );
        assert_eq!(rows[1].mailbox.context.as_str(), "Home");
        assert_eq!(rows[2].mailbox.folder_id, 11);
        assert_eq!(rows[3].kind, SidebarRowKind::Account);
        let listed = rows
            .iter()
            .find(|row| row.kind == SidebarRowKind::AccountLabel);
        assert!(listed.unwrap().mailbox.favorite);
    }

    #[test]
    fn a_dragged_folder_lands_where_the_line_is() {
        let [first, second, third, other] = [
            Favorite::Folder(1),
            Favorite::Label(1),
            Favorite::Folder(3),
            Favorite::Label(9),
        ];
        let shown = [first, second, third];
        // Above and below another favorite.
        assert_eq!(
            dropped(&shown, third, Some(first), false),
            Some(Some(first))
        );
        assert_eq!(
            dropped(&shown, first, Some(second), true),
            Some(Some(third))
        );
        assert_eq!(dropped(&shown, first, Some(third), true), Some(None));
        // Under the heading, and a row that is no favorite yet.
        assert_eq!(dropped(&shown, third, None, true), Some(Some(first)));
        assert_eq!(
            dropped(&shown, other, Some(second), false),
            Some(Some(second))
        );
        assert_eq!(dropped(&shown, other, Some(third), true), Some(None));
        // Where it is already.
        assert_eq!(dropped(&shown, second, Some(first), true), None);
        assert_eq!(dropped(&shown, second, Some(third), false), None);
        assert_eq!(dropped(&shown, second, Some(second), true), None);
        assert_eq!(dropped(&shown, first, None, true), None);
    }
}
