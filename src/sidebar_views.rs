//! Where the sidebar shows each built-in mailbox (#665): always, only while
//! it holds mail, or under the More row of its part of the sidebar, as Gmail
//! and Proton Mail keep the mailboxes people seldom open. A row's menu and
//! Settings choose; the choice applies to the mailbox of every account and
//! of All accounts, and syncs to the other devices. Whatever the choice, the
//! mailbox the list shows keeps its row.

use super::*;
use flectar_mail_core::models::{
    MailboxBadgeCounts, SidebarView, SidebarViews, SidebarVisibility as Visibility,
};
use std::borrow::Cow;

/// The built-in mailboxes of the shown accounts that hold mail, read or not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NonEmptyViews(HashSet<(i64, SidebarView)>);

impl NonEmptyViews {
    /// From the badges of the shown accounts.
    pub(crate) fn of(badges: &[MailboxBadgeCounts]) -> Self {
        let mut held = HashSet::new();
        for counts in badges {
            let non_empty = counts.non_empty;
            for (view, holds) in [
                (SidebarView::Starred, non_empty.starred),
                (SidebarView::Snoozed, non_empty.snoozed),
                (SidebarView::Scheduled, non_empty.scheduled),
                (SidebarView::Archive, non_empty.archive),
                (SidebarView::Spam, non_empty.spam),
                (SidebarView::Trash, non_empty.trash),
                // The Drafts badge counts every draft.
                (SidebarView::Drafts, counts.drafts > 0),
            ] {
                if holds {
                    held.insert((counts.account_id, view));
                }
            }
        }
        Self(held)
    }

    /// Whether the mailbox of the account, or of any shown account for
    /// `None`, holds mail.
    pub(crate) fn holds(&self, account: Option<i64>, view: SidebarView) -> bool {
        match account {
            Some(account) => self.0.contains(&(account, view)),
            None => self.0.iter().any(|(_, held)| *held == view),
        }
    }

    /// Forgets a removed account's mailboxes.
    pub(crate) fn remove_account(&mut self, account_id: i64) {
        self.0.retain(|(account, _)| *account != account_id);
    }

    /// For the warm-start cache: each mailbox that holds mail, by account
    /// and [`SidebarView::id`], in order.
    pub(crate) fn saved(&self) -> Vec<(i64, String)> {
        let mut saved = self
            .0
            .iter()
            .map(|(account, view)| (*account, view.id().to_owned()))
            .collect::<Vec<_>>();
        saved.sort_unstable();
        saved
    }

    /// From the warm-start cache. Mailboxes this version doesn't know are
    /// left out.
    pub(crate) fn from_saved(saved: &[(i64, String)]) -> Self {
        Self(
            saved
                .iter()
                .filter_map(|(account, id)| Some((*account, SidebarView::parse(id)?)))
                .collect(),
        )
    }
}

/// The choice for the mailbox with this role, if it has one.
pub(crate) fn view_of_role(role: MailboxRole) -> Option<SidebarView> {
    Some(match role {
        MailboxRole::Starred => SidebarView::Starred,
        MailboxRole::Snoozed => SidebarView::Snoozed,
        MailboxRole::Sent => SidebarView::Sent,
        MailboxRole::Scheduled => SidebarView::Scheduled,
        MailboxRole::Archive => SidebarView::Archive,
        MailboxRole::Spam => SidebarView::Spam,
        MailboxRole::Trash => SidebarView::Trash,
        MailboxRole::Drafts => SidebarView::Drafts,
        _ => return None,
    })
}

const fn role_of_view(view: SidebarView) -> MailboxRole {
    match view {
        SidebarView::Starred => MailboxRole::Starred,
        SidebarView::Snoozed => MailboxRole::Snoozed,
        SidebarView::Sent => MailboxRole::Sent,
        SidebarView::Scheduled => MailboxRole::Scheduled,
        SidebarView::Archive => MailboxRole::Archive,
        SidebarView::Spam => MailboxRole::Spam,
        SidebarView::Trash => MailboxRole::Trash,
        SidebarView::Drafts => MailboxRole::Drafts,
    }
}

const fn shown_in_ui(visibility: Visibility) -> SidebarVisibility {
    match visibility {
        Visibility::Always => SidebarVisibility::Always,
        Visibility::IfNotEmpty => SidebarVisibility::IfNotEmpty,
        Visibility::UnderMore => SidebarVisibility::UnderMore,
        Visibility::Never => SidebarVisibility::Never,
    }
}

const fn shown_from_ui(visibility: SidebarVisibility) -> Visibility {
    match visibility {
        SidebarVisibility::Always => Visibility::Always,
        SidebarVisibility::IfNotEmpty => Visibility::IfNotEmpty,
        SidebarVisibility::UnderMore => Visibility::UnderMore,
        SidebarVisibility::Never => Visibility::Never,
    }
}

fn choice(views: &SidebarViews, view: SidebarView) -> SidebarViewChoice {
    SidebarViewChoice {
        role: role_of_view(view),
        visibility: shown_in_ui(views.get(view)),
        offers_if_not_empty: view.offers_if_not_empty(),
        offers_never: view.offers_never(),
    }
}

/// The mailbox a row is, with its account, or `None` for one of All
/// accounts. Only a mailbox's own row has one: the Inbox, folders and the
/// folders in a mailbox have none.
fn row_view(row: &SidebarRow) -> Option<(Option<i64>, SidebarView)> {
    match row.kind {
        SidebarRowKind::Snoozed => Some((None, SidebarView::Snoozed)),
        SidebarRowKind::Scheduled => Some((None, SidebarView::Scheduled)),
        SidebarRowKind::UnifiedMailbox | SidebarRowKind::Folder if row.mailbox.depth == 0 => {
            match row.mailbox.scope.parse::<Scope>().ok()? {
                Scope::Unified(mailbox) => Some((None, view_of_role(mailbox.role())?)),
                Scope::Account {
                    account_id,
                    mailbox,
                } => Some((Some(account_id), view_of_role(mailbox.role())?)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The scope the row opens, which the list shows while it is selected.
fn row_scope(row: &SidebarRow) -> Cow<'_, str> {
    match row.kind {
        SidebarRowKind::Snoozed => "Snoozed".into(),
        SidebarRowKind::Scheduled => "Scheduled".into(),
        SidebarRowKind::Important => "Important".into(),
        SidebarRowKind::Other => "Other".into(),
        SidebarRowKind::Category => format!("Category:{}", row.label.id).into(),
        _ => row.mailbox.scope.as_str().into(),
    }
}

/// Whether the row is the Categories section or one in it.
fn in_categories(row: &SidebarRow) -> bool {
    matches!(
        row.kind,
        SidebarRowKind::CategoriesSection
            | SidebarRowKind::Important
            | SidebarRowKind::Other
            | SidebarRowKind::Category
    )
}

/// Gives each mailbox's row its choice, which its menu offers.
pub(super) fn annotate(rows: &mut [SidebarRow], views: &SidebarViews) {
    for row in rows {
        if let Some((_, view)) = row_view(row) {
            row.view = choice(views, view);
        }
    }
}

/// The key of All accounts' More row, which starts shut.
pub(super) const UNIFIED_MORE: &str = "mailboxes-more";

/// The key of an account's More row, which starts shut.
pub(super) fn account_more_key(account_id: i64) -> String {
    format!("{UNIFIED_MORE}:{account_id}")
}

/// The parts of the sidebar with mailboxes of their own, each with its own
/// More row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Rows between the parts, such as categories and labels.
    Between,
    /// All accounts' mailboxes.
    Unified,
    /// An account's, or the mail on this device's, mailboxes and folders.
    Account(i32),
}

impl Part {
    /// The part a row starts, if it starts one. Every other row is in the
    /// part before it.
    fn started_by(row: &SidebarRow) -> Option<Self> {
        match row.kind {
            SidebarRowKind::UnifiedHeading | SidebarRowKind::UnifiedSection => Some(Self::Unified),
            SidebarRowKind::Account => Some(Self::Account(row.mailbox.account_id)),
            SidebarRowKind::UnifiedInbox
            | SidebarRowKind::UnifiedMailbox
            | SidebarRowKind::Snoozed
            | SidebarRowKind::Scheduled
            | SidebarRowKind::Folder => None,
            _ => Some(Self::Between),
        }
    }

    fn more_row(self, open: bool) -> SidebarRow {
        let (key, account_id) = match self {
            Self::Account(account_id) => (account_more_key(account_id.into()), account_id),
            Self::Unified | Self::Between => (UNIFIED_MORE.to_owned(), 0),
        };
        SidebarRow {
            kind: SidebarRowKind::MailboxesMore,
            key: key.into(),
            open,
            show_row: true,
            mailbox: MailboxRow {
                account_id,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// A mailbox's row with the folders in it, or another row with those in it.
struct Group {
    rows: Vec<SidebarRow>,
    view: Option<(Option<i64>, SidebarView)>,
    /// The list shows it, or a folder in it.
    selected: bool,
}

/// Shows each mailbox where its choice says. One that shows only while it
/// holds mail and holds none leaves the sidebar, unless it has folders in
/// it. One that never shows leaves it in any case. The mailboxes under More
/// wait below a More row after their part's last mailbox, All accounts' or an
/// account's, and show while it's open. The mailbox the list shows keeps its
/// row: in its place, or below a shut More row. A hidden Categories section
/// takes its rows along, but for the one the list shows (#2067).
pub(super) fn place(
    rows: &mut Vec<SidebarRow>,
    views: &SidebarViews,
    non_empty: &NonEmptyViews,
    selected: &str,
    collapsed: &HashSet<String>,
) {
    if !views.shows_categories() {
        rows.retain(|row| !in_categories(row) || row_scope(row) == selected);
        for row in rows.iter_mut() {
            row.stands_alone = in_categories(row);
        }
    }
    let mut placed = Vec::with_capacity(rows.len() + 4);
    let mut part = Part::Between;
    let mut groups: Vec<Group> = Vec::new();
    for row in rows.drain(..) {
        if let Some(next) = Part::started_by(&row) {
            finish_part(part, &mut groups, &mut placed, views, non_empty, collapsed);
            placed.push(row);
            part = next;
            continue;
        }
        if part == Part::Between {
            placed.push(row);
            continue;
        }
        let is_selected = row_scope(&row) == selected;
        // A folder in a mailbox or folder goes with it.
        if row.kind == SidebarRowKind::Folder
            && row.mailbox.depth > 0
            && let Some(group) = groups.last_mut()
        {
            group.selected |= is_selected;
            group.rows.push(row);
            continue;
        }
        groups.push(Group {
            view: row_view(&row),
            selected: is_selected,
            rows: vec![row],
        });
    }
    finish_part(part, &mut groups, &mut placed, views, non_empty, collapsed);
    *rows = placed;
}

/// Places one part's rows, with its More row after its last mailbox when
/// it has mailboxes under More.
fn finish_part(
    part: Part,
    groups: &mut Vec<Group>,
    placed: &mut Vec<SidebarRow>,
    views: &SidebarViews,
    non_empty: &NonEmptyViews,
    collapsed: &HashSet<String>,
) {
    let last_mailbox = groups.iter().rposition(|group| group.view.is_some());
    let mut under_more = Vec::new();
    for (index, group) in groups.drain(..).enumerate() {
        match group.view {
            Some((owner, view)) => match views.get(view) {
                Visibility::Always => placed.extend(group.rows),
                Visibility::IfNotEmpty => {
                    let has_folders = group.rows[0].mailbox.has_children;
                    if group.selected || has_folders || non_empty.holds(owner, view) {
                        placed.extend(group.rows);
                    }
                }
                Visibility::UnderMore => under_more.push(group),
                Visibility::Never => {
                    if group.selected {
                        placed.extend(group.rows);
                    }
                }
            },
            None => placed.extend(group.rows),
        }
        if Some(index) == last_mailbox && !under_more.is_empty() {
            let more = part.more_row(false);
            let open = !collapsed.contains(more.key.as_str());
            placed.push(SidebarRow { open, ..more });
            placed.extend(
                under_more
                    .drain(..)
                    .filter(|group| open || group.selected)
                    .flat_map(|group| group.rows),
            );
        }
    }
}

/// Shows the mailboxes where `views` says: the sidebar redraws, and
/// Settings shows the choices.
pub(super) fn apply(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    views: &SidebarViews,
    exclude_spam_trash: bool,
) {
    publish(app, views);
    let changed = {
        let mut state = state.borrow_mut();
        let changed = state.sidebar_views != *views
            || state.exclude_spam_trash_from_account_unread != exclude_spam_trash;
        state.sidebar_views = views.clone();
        state.exclude_spam_trash_from_account_unread = exclude_spam_trash;
        changed
    };
    if changed {
        refresh_sidebar(state);
    }
}

/// Settings' list of the choices. Rows change in place, so a select keeps
/// the keyboard while its choice saves.
fn publish(app: &AppWindow, views: &SidebarViews) {
    let ui = app.global::<SidebarViewsUi>();
    ui.set_show_categories(views.shows_categories());
    let choices = SidebarView::ALL.map(|view| choice(views, view));
    let model = ui.get_views();
    match model
        .as_any()
        .downcast_ref::<VecModel<SidebarViewChoice>>()
        .filter(|rows| rows.row_count() == choices.len())
    {
        Some(rows) => {
            for (index, choice) in choices.into_iter().enumerate() {
                if rows.row_data(index).as_ref() != Some(&choice) {
                    rows.set_row_data(index, choice);
                }
            }
        }
        None => ui.set_views(ModelRc::new(VecModel::from(choices.to_vec()))),
    }
}

/// Saves the choices made in a row's menu or in Settings.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    publish(app, &state.borrow().sidebar_views);
    let app_weak = app.as_weak();
    let counts_state = Rc::clone(state);
    let counts_runtime = runtime.clone();
    app.global::<SidebarViewsUi>()
        .on_choose_spam_trash(move |include| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let exclude = !include;
            let previous = counts_state.borrow().exclude_spam_trash_from_account_unread;
            if previous == exclude {
                return;
            }
            let core = counts_state.borrow().core.clone();
            if let Some(core) = core
                && let Err(error) = counts_runtime.block_on(core.update_settings(move |settings| {
                    settings.exclude_spam_trash_from_account_unread = exclude;
                }))
            {
                app.global::<SidebarViewsUi>()
                    .set_include_spam_trash(!previous);
                crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not save the sidebar: {}", error),
                );
                return;
            }
            counts_state
                .borrow_mut()
                .exclude_spam_trash_from_account_unread = exclude;
            refresh_sidebar(&counts_state);
        });
    let app_weak = app.as_weak();
    let views_state = Rc::clone(state);
    let views_runtime = runtime.clone();
    app.global::<SidebarViewsUi>()
        .on_choose(move |role, visibility| {
            let (Some(app), Some(view)) = (app_weak.upgrade(), view_of_role(role)) else {
                return;
            };
            let visibility = shown_from_ui(visibility);
            change(&app, &views_state, &views_runtime, move |views| {
                views.set(view, visibility);
            });
        });
    let app_weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    app.global::<SidebarViewsUi>()
        .on_choose_categories(move |shows| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            change(&app, &state, &runtime, move |views| {
                views.show_categories(shows);
            });
        });
}

/// Makes a choice in the sidebar and saves it. A choice that can't be saved
/// is taken back.
fn change(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    choose: impl Fn(&mut SidebarViews) + Send + 'static,
) {
    let previous = state.borrow().sidebar_views.clone();
    let mut views = previous.clone();
    choose(&mut views);
    if views == previous {
        return;
    }
    let exclude = state.borrow().exclude_spam_trash_from_account_unread;
    apply(app, state, &views, exclude);
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    let saved = runtime.block_on(core.update_settings(move |settings| {
        choose(&mut settings.sidebar_views);
    }));
    if let Err(error) = saved {
        apply(app, state, &previous, exclude);
        crate::undo::tell(
            app,
            UiMessage::detail("Could not save the sidebar: {}", error),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SidebarRowKind as Kind;
    use flectar_mail_core::models::NonEmptyMailboxes;

    /// An account's own Inbox to Drafts.
    fn standard(account: i32, label: &str) -> SidebarRow {
        mailbox_row(account, label, format!("Account:{account}:{label}"), 0)
    }

    /// A folder, `depth` deep.
    fn folder(account: i32, id: i32, depth: i32) -> SidebarRow {
        mailbox_row(
            account,
            &format!("Folder {id}"),
            format!("Folder:{id}"),
            depth,
        )
    }

    fn mailbox_row(account: i32, label: &str, scope: String, depth: i32) -> SidebarRow {
        SidebarRow {
            kind: Kind::Folder,
            key: format!("mailbox:{account}:{scope}").into(),
            show_row: true,
            mailbox: MailboxRow {
                account_id: account,
                depth,
                label: label.into(),
                scope: scope.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn kind_row(kind: SidebarRowKind, key: &str) -> SidebarRow {
        SidebarRow {
            kind,
            key: key.into(),
            show_row: true,
            ..Default::default()
        }
    }

    fn unified(label: &str) -> SidebarRow {
        SidebarRow {
            kind: Kind::UnifiedMailbox,
            key: format!("unified:Unified {label}").into(),
            show_row: true,
            mailbox: MailboxRow {
                scope: format!("Unified {label}").into(),
                label: label.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn account(account_id: i32) -> SidebarRow {
        SidebarRow {
            kind: Kind::Account,
            key: format!("account:{account_id}").into(),
            open: true,
            show_row: true,
            mailbox: MailboxRow {
                account_id,
                is_account: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// All accounts' mailboxes, then two accounts with their mailboxes, a
    /// folder in Archive and a folder of their own.
    fn sidebar() -> Vec<SidebarRow> {
        let mut rows = vec![
            kind_row(Kind::UnifiedHeading, "unified-heading"),
            kind_row(Kind::UnifiedInbox, "unified-inbox"),
            unified("Starred"),
            kind_row(Kind::Snoozed, "snoozed"),
            unified("Sent"),
            kind_row(Kind::Scheduled, "scheduled"),
            unified("Archive"),
            unified("Spam"),
            unified("Trash"),
            unified("Drafts"),
            kind_row(Kind::CategoriesSection, "categories"),
            kind_row(Kind::AccountsHeading, "accounts-heading"),
        ];
        for account_id in [1, 2] {
            rows.push(account(account_id));
            for label in ["Inbox", "Starred", "Sent", "Archive"] {
                rows.push(standard(account_id, label));
            }
            // A folder in Archive.
            rows.last_mut().unwrap().mailbox.has_children = true;
            rows.push(folder(account_id, account_id * 10, 1));
            for label in ["Spam", "Trash", "Drafts"] {
                rows.push(standard(account_id, label));
            }
            rows.push(folder(account_id, account_id * 10 + 1, 0));
            rows.push(kind_row(
                Kind::NewFolder,
                &format!("new-folder:{account_id}"),
            ));
        }
        rows
    }

    fn keys(rows: &[SidebarRow]) -> Vec<String> {
        rows.iter().map(|row| row.key.to_string()).collect()
    }

    fn views(chosen: &[(SidebarView, Visibility)]) -> SidebarViews {
        let mut views = SidebarViews::default();
        for (view, visibility) in chosen {
            views.set(*view, *visibility);
        }
        views
    }

    fn shut() -> HashSet<String> {
        [
            UNIFIED_MORE.to_owned(),
            account_more_key(1),
            account_more_key(2),
        ]
        .into()
    }

    fn placed(
        views: &SidebarViews,
        non_empty: &NonEmptyViews,
        selected: &str,
        collapsed: &HashSet<String>,
    ) -> Vec<String> {
        let mut rows = sidebar();
        place(&mut rows, views, non_empty, selected, collapsed);
        keys(&rows)
    }

    #[test]
    fn by_default_every_mailbox_shows_but_empty_snoozed_and_scheduled() {
        let all = keys(&sidebar());
        let shown = placed(
            &SidebarViews::default(),
            &NonEmptyViews::default(),
            "Unified Inbox",
            &shut(),
        );
        let expected = all
            .iter()
            .filter(|key| !matches!(key.as_str(), "snoozed" | "scheduled"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(shown, expected);

        // Snoozed mail in any shown account brings Snoozed back.
        let snoozed = NonEmptyViews::of(&[MailboxBadgeCounts {
            account_id: 2,
            non_empty: NonEmptyMailboxes {
                snoozed: true,
                ..Default::default()
            },
            ..Default::default()
        }]);
        let shown = placed(&SidebarViews::default(), &snoozed, "Unified Inbox", &shut());
        assert!(shown.contains(&"snoozed".to_owned()));
        assert!(!shown.contains(&"scheduled".to_owned()));
    }

    #[test]
    fn an_empty_mailbox_shown_if_not_empty_leaves_only_where_it_is_empty() {
        let views = views(&[(SidebarView::Trash, Visibility::IfNotEmpty)]);
        let held = NonEmptyViews::of(&[MailboxBadgeCounts {
            account_id: 1,
            non_empty: NonEmptyMailboxes {
                trash: true,
                ..Default::default()
            },
            ..Default::default()
        }]);
        let shown = placed(&views, &held, "Unified Inbox", &shut());
        // All accounts' Trash holds account 1's.
        assert!(shown.contains(&"unified:Unified Trash".to_owned()));
        assert!(shown.contains(&"mailbox:1:Account:1:Trash".to_owned()));
        assert!(!shown.contains(&"mailbox:2:Account:2:Trash".to_owned()));
        // Nothing went under More.
        assert!(!shown.iter().any(|key| key.starts_with("mailboxes-more")));

        // The Trash the list shows keeps its row.
        let shown = placed(&views, &held, "Account:2:Trash", &shut());
        assert!(shown.contains(&"mailbox:2:Account:2:Trash".to_owned()));
    }

    /// Archive leaves the sidebar of those who never archive, and comes back
    /// with the first mail in it (#2039).
    #[test]
    fn an_empty_archive_can_leave_the_sidebar() {
        assert!(SidebarView::Archive.offers_if_not_empty());
        let views = views(&[(SidebarView::Archive, Visibility::IfNotEmpty)]);
        let shown = |archive| {
            let held = NonEmptyViews::of(&[MailboxBadgeCounts {
                account_id: 2,
                non_empty: NonEmptyMailboxes {
                    archive,
                    ..Default::default()
                },
                ..Default::default()
            }]);
            let mut rows = sidebar();
            // Without the folder in it, which would keep its row.
            rows.retain(|row| row.key != "mailbox:2:Folder:20");
            for row in &mut rows {
                row.mailbox.has_children = false;
            }
            place(&mut rows, &views, &held, "Unified Inbox", &shut());
            let shown = keys(&rows);
            ["unified:Unified Archive", "mailbox:2:Account:2:Archive"]
                .map(|key| shown.contains(&key.to_owned()))
        };
        assert_eq!(shown(false), [false; 2]);
        assert_eq!(shown(true), [true; 2]);
    }

    /// Starred can stay away though it holds mail, for those whose rules star
    /// a lot of it (#2039).
    #[test]
    fn starred_can_stay_away_whatever_it_holds() {
        let views = views(&[(SidebarView::Starred, Visibility::Never)]);
        let held = NonEmptyViews::of(&[1, 2].map(|account_id| MailboxBadgeCounts {
            account_id,
            non_empty: NonEmptyMailboxes {
                starred: true,
                ..Default::default()
            },
            ..Default::default()
        }));
        let starred = |selected: &str| {
            let mut shown = placed(&views, &held, selected, &shut());
            assert!(!shown.iter().any(|key| key.starts_with("mailboxes-more")));
            shown.retain(|key| key.ends_with("Starred"));
            shown
        };
        assert_eq!(starred("Unified Inbox"), [""; 0]);
        // Its row stays while the list shows it, as when a tab comes back.
        assert_eq!(starred("Unified Starred"), ["unified:Unified Starred"]);
        assert_eq!(
            starred("Account:2:Starred"),
            ["mailbox:2:Account:2:Starred"]
        );
    }

    #[test]
    fn a_mailbox_with_folders_in_it_keeps_its_row_while_empty() {
        let views = views(&[(SidebarView::Drafts, Visibility::IfNotEmpty)]);
        let mut rows = sidebar();
        let drafts = rows
            .iter()
            .position(|row| row.key == "mailbox:1:Account:1:Drafts")
            .unwrap();
        rows[drafts].mailbox.has_children = true;
        place(&mut rows, &views, &NonEmptyViews::default(), "", &shut());
        let shown = keys(&rows);
        assert!(shown.contains(&"mailbox:1:Account:1:Drafts".to_owned()));
        assert!(!shown.contains(&"mailbox:2:Account:2:Drafts".to_owned()));
    }

    #[test]
    fn mailboxes_under_more_wait_below_a_shut_more_after_their_parts_mailboxes() {
        let views = views(&[
            (SidebarView::Starred, Visibility::UnderMore),
            (SidebarView::Archive, Visibility::UnderMore),
            (SidebarView::Spam, Visibility::UnderMore),
        ]);
        let shown = placed(&views, &NonEmptyViews::default(), "Unified Inbox", &shut());
        let unified = shown
            .iter()
            .skip_while(|key| *key != "unified-inbox")
            .take_while(|key| *key != "categories")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            unified,
            [
                "unified-inbox",
                "unified:Unified Sent",
                "unified:Unified Trash",
                "unified:Unified Drafts",
                "mailboxes-more",
            ]
        );
        // An account's More follows its last mailbox, before its own
        // folders, and Archive takes the folder in it along.
        let first = shown
            .iter()
            .skip_while(|key| *key != "account:1")
            .take_while(|key| *key != "account:2")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            first,
            [
                "account:1",
                "mailbox:1:Account:1:Inbox",
                "mailbox:1:Account:1:Sent",
                "mailbox:1:Account:1:Trash",
                "mailbox:1:Account:1:Drafts",
                "mailboxes-more:1",
                "mailbox:1:Folder:11",
                "new-folder:1",
            ]
        );

        // Open, they show below it in the sidebar's order.
        let open = HashSet::from([account_more_key(2)]);
        let shown = placed(&views, &NonEmptyViews::default(), "Unified Inbox", &open);
        let first = shown
            .iter()
            .skip_while(|key| *key != "mailboxes-more:1")
            .take_while(|key| *key != "mailbox:1:Folder:11")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            first,
            [
                "mailboxes-more:1",
                "mailbox:1:Account:1:Starred",
                "mailbox:1:Account:1:Archive",
                "mailbox:1:Folder:10",
                "mailbox:1:Account:1:Spam",
            ]
        );
        assert!(shown.contains(&"unified:Unified Spam".to_owned()));
        assert!(!shown.contains(&"mailbox:2:Account:2:Spam".to_owned()));
    }

    #[test]
    fn the_mailbox_the_list_shows_stays_below_a_shut_more() {
        let views = views(&[
            (SidebarView::Spam, Visibility::UnderMore),
            (SidebarView::Archive, Visibility::UnderMore),
        ]);
        let shown = placed(&views, &NonEmptyViews::default(), "Unified Spam", &shut());
        let unified = shown
            .iter()
            .skip_while(|key| *key != "mailboxes-more")
            .take(2)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(unified, ["mailboxes-more", "unified:Unified Spam"]);
        assert!(!shown.contains(&"unified:Unified Archive".to_owned()));

        // A folder in a mailbox under More keeps the mailbox in view too.
        let shown = placed(&views, &NonEmptyViews::default(), "Folder:10", &shut());
        let first = shown
            .iter()
            .skip_while(|key| *key != "mailboxes-more:1")
            .take(3)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            first,
            [
                "mailboxes-more:1",
                "mailbox:1:Account:1:Archive",
                "mailbox:1:Folder:10",
            ]
        );
    }

    #[test]
    fn a_hidden_categories_section_takes_only_its_own_rows_along() {
        let mut news = kind_row(Kind::Category, "category:4");
        news.label.id = 4;
        let mut rows = sidebar();
        let at = rows
            .iter()
            .position(|row| row.kind == Kind::CategoriesSection)
            .unwrap()
            + 1;
        rows.splice(
            at..at,
            [
                kind_row(Kind::Important, "important"),
                kind_row(Kind::Other, "other"),
                news,
                kind_row(Kind::GlobalLabelsSection, "global-labels"),
            ],
        );
        let shown = |views: &SidebarViews, selected: &str| {
            let mut rows = rows.clone();
            place(
                &mut rows,
                views,
                &NonEmptyViews::default(),
                selected,
                &shut(),
            );
            // It has no heading to be under then.
            for row in &rows {
                let alone = !views.shows_categories() && in_categories(row);
                assert_eq!(row.stands_alone, alone, "{}", row.key);
            }
            keys(&rows)
        };
        let mut views = SidebarViews::default();
        let all = shown(&views, "Unified Inbox");
        let without = |kept: &str| {
            all.iter()
                .filter(|key| {
                    *key == kept
                        || !["categories", "important", "other", "category:4"]
                            .contains(&key.as_str())
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(all.len(), without("").len() + 4);

        views.show_categories(false);
        assert_eq!(shown(&views, "Unified Inbox"), without(""));
        // The one the list shows keeps its row.
        for (selected, kept) in [
            ("Important", "important"),
            ("Other", "other"),
            ("Category:4", "category:4"),
        ] {
            assert_eq!(shown(&views, selected), without(kept), "{selected}");
        }

        views.show_categories(true);
        assert_eq!(shown(&views, "Unified Inbox"), all);
    }

    #[test]
    fn a_part_ending_with_its_mailboxes_ends_with_more() {
        // Mail on this device lists its folders first, then its mailboxes.
        let mut rows = vec![account(9), folder(9, 90, 0), standard(9, "Trash")];
        let views = views(&[(SidebarView::Trash, Visibility::UnderMore)]);
        let collapsed = HashSet::from([account_more_key(9)]);
        place(&mut rows, &views, &NonEmptyViews::default(), "", &collapsed);
        assert_eq!(
            keys(&rows),
            ["account:9", "mailbox:9:Folder:90", "mailboxes-more:9"]
        );
        assert_eq!(rows[2].mailbox.account_id, 9);
        assert!(!rows[2].open);
    }

    #[test]
    fn single_account_snoozed_and_scheduled_follow_its_choices() {
        let mut rows = vec![
            account(1),
            standard(1, "Inbox"),
            standard(1, "Starred"),
            kind_row(Kind::Snoozed, "snoozed"),
            standard(1, "Sent"),
            kind_row(Kind::Scheduled, "scheduled"),
            standard(1, "Trash"),
            kind_row(Kind::CategoriesSection, "categories"),
        ];
        let views = views(&[(SidebarView::Scheduled, Visibility::UnderMore)]);
        let held = NonEmptyViews::of(&[MailboxBadgeCounts {
            account_id: 1,
            non_empty: NonEmptyMailboxes {
                snoozed: true,
                ..Default::default()
            },
            ..Default::default()
        }]);
        let collapsed = HashSet::from([account_more_key(1)]);
        place(&mut rows, &views, &held, "Account:1:Inbox", &collapsed);
        assert_eq!(
            keys(&rows),
            [
                "account:1",
                "mailbox:1:Account:1:Inbox",
                "mailbox:1:Account:1:Starred",
                "snoozed",
                "mailbox:1:Account:1:Sent",
                "mailbox:1:Account:1:Trash",
                "mailboxes-more:1",
                "categories",
            ]
        );
    }

    #[test]
    fn rows_carry_their_mailboxs_choice() {
        let views = views(&[(SidebarView::Spam, Visibility::UnderMore)]);
        let mut rows = sidebar();
        annotate(&mut rows, &views);
        let choice_of = |key: &str| {
            rows.iter()
                .find(|row| row.key == key)
                .map(|row| row.view.clone())
                .unwrap()
        };
        assert_eq!(
            choice_of("unified:Unified Spam"),
            SidebarViewChoice {
                role: MailboxRole::Spam,
                visibility: SidebarVisibility::UnderMore,
                offers_if_not_empty: true,
                offers_never: false,
            }
        );
        assert_eq!(
            choice_of("mailbox:2:Account:2:Sent"),
            SidebarViewChoice {
                role: MailboxRole::Sent,
                visibility: SidebarVisibility::Always,
                offers_if_not_empty: false,
                offers_never: false,
            }
        );
        assert_eq!(
            choice_of("snoozed").visibility,
            SidebarVisibility::IfNotEmpty
        );
        // The Inbox, a folder in a mailbox and a folder have none.
        for key in [
            "unified-inbox",
            "mailbox:1:Account:1:Inbox",
            "mailbox:1:Folder:10",
            "mailbox:1:Folder:11",
        ] {
            assert_eq!(choice_of(key).role, MailboxRole::None, "{key}");
        }
    }

    #[test]
    fn the_cache_keeps_which_mailboxes_hold_mail() {
        let held = NonEmptyViews::of(&[
            MailboxBadgeCounts {
                account_id: 3,
                drafts: 2,
                non_empty: NonEmptyMailboxes {
                    spam: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            MailboxBadgeCounts {
                account_id: 1,
                non_empty: NonEmptyMailboxes {
                    starred: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        ]);
        let saved = held.saved();
        assert_eq!(
            saved,
            [
                (1, "starred".to_owned()),
                (3, "drafts".to_owned()),
                (3, "spam".to_owned()),
            ]
        );
        let mut later = saved.clone();
        later.push((3, "reminders".to_owned()));
        assert_eq!(NonEmptyViews::from_saved(&later), held);
        assert!(held.holds(None, SidebarView::Drafts));
        assert!(held.holds(Some(3), SidebarView::Drafts));
        assert!(!held.holds(Some(1), SidebarView::Drafts));
    }
}
