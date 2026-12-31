//! Visible sidebar projection and batched, retained Slint model updates.
use super::*;
use crate::mail_scope::category_role;
use flectar_mail_core::autolabel::Category;

pub(super) type SidebarModel = crate::retained_model::RetainedModel<SidebarRow>;
const MAX_ANIMATED_SIDEBAR_ROWS: usize = 256;

// Keep closing descendants in the virtualized model until their heights have
// sprung to zero. The canonical projection still contains only expanded rows.
#[derive(Default)]
pub(super) struct SidebarAnimation {
    target: RefCell<Vec<SidebarRow>>,
    generation: Cell<u64>,
}

impl SidebarAnimation {
    pub(super) fn reconcile(
        self: &Rc<Self>,
        model: &Rc<SidebarModel>,
        rows: Vec<SidebarRow>,
        animate: bool,
    ) {
        let previous = self.target.borrow();
        let changed = animate && accordion_changed(&previous, &rows);
        let changed_row_count = if changed {
            let previous_keys = previous
                .iter()
                .map(|row| row.key.as_str())
                .collect::<HashSet<_>>();
            let next_keys = rows
                .iter()
                .map(|row| row.key.as_str())
                .collect::<HashSet<_>>();
            previous_keys.symmetric_difference(&next_keys).count()
        } else {
            0
        };
        drop(previous);
        *self.target.borrow_mut() = rows.clone();
        // Only explicit accordion toggles animate. Search and data refreshes
        // replace the projection immediately, so stale rows cannot linger.
        // Large trees keep the retained model's batched range update path.
        if !changed || changed_row_count > MAX_ANIMATED_SIDEBAR_ROWS {
            self.generation.set(self.generation.get().wrapping_add(1));
            model.reconcile(rows);
            return;
        }
        let current = model.iter().collect::<Vec<_>>();
        let projected = transition_rows(current, rows, true);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        model.reconcile(projected);
        let animation = Rc::downgrade(self);
        let model = Rc::downgrade(model);
        Timer::single_shot(Duration::from_millis(260), move || {
            if let (Some(animation), Some(model)) = (animation.upgrade(), model.upgrade())
                && animation.generation.get() == generation
            {
                model.reconcile(animation.target.borrow().clone());
            }
        });
    }
}

fn accordion_changed(before: &[SidebarRow], after: &[SidebarRow]) -> bool {
    let previous = before
        .iter()
        .map(|row| (row.key.as_str(), row))
        .collect::<HashMap<_, _>>();
    after.iter().any(|row| {
        previous.get(row.key.as_str()).is_some_and(|old| {
            (matches!(
                row.kind,
                SidebarRowKind::FavoritesSection
                    | SidebarRowKind::UnifiedSection
                    | SidebarRowKind::Account
                    | SidebarRowKind::CategoriesSection
                    | SidebarRowKind::GlobalLabelsSection
                    | SidebarRowKind::AccountLabelsSection
                    | SidebarRowKind::AccountLabelsMore
                    | SidebarRowKind::MailboxesMore
            ) && old.open != row.open)
                || (row.kind == SidebarRowKind::Folder
                    && old.mailbox.expanded != row.mailbox.expanded)
                || (row.kind == SidebarRowKind::AccountLabel
                    && old.label.expanded != row.label.expanded)
        })
    })
}

fn transition_rows(
    current: Vec<SidebarRow>,
    rows: Vec<SidebarRow>,
    reveal_new: bool,
) -> Vec<SidebarRow> {
    let current_keys = current
        .iter()
        .map(|row| row.key.clone())
        .collect::<HashSet<_>>();
    let target_keys = rows
        .iter()
        .map(|row| row.key.clone())
        .collect::<HashSet<_>>();
    let mut before = HashMap::<slint::SharedString, Vec<SidebarRow>>::new();
    let mut trailing = Vec::new();
    let mut next = None;
    for mut row in current.into_iter().rev() {
        if target_keys.contains(row.key.as_str()) {
            next = Some(row.key.clone());
        } else {
            row.show_row = false;
            row.reveal_row = false;
            if let Some(key) = &next {
                before.entry(key.clone()).or_default().push(row);
            } else {
                trailing.push(row);
            }
        }
    }
    let mut result = Vec::with_capacity(
        rows.len() + before.values().map(Vec::len).sum::<usize>() + trailing.len(),
    );
    for mut row in rows {
        if let Some(mut closing) = before.remove(row.key.as_str()) {
            closing.reverse();
            result.extend(closing);
        }
        row.reveal_row = reveal_new && !current_keys.contains(row.key.as_str());
        result.push(row);
    }
    trailing.reverse();
    result.extend(trailing);
    result
}

impl SidebarModel {
    fn reconcile(&self, rows: Vec<SidebarRow>) {
        self.reconcile_by(rows, |row| row.key.clone(), same_row);
    }
}

pub(crate) fn collapse_new_account_sections(
    account_ids: impl IntoIterator<Item = i64>,
    initialized: &mut HashSet<i64>,
    collapsed: &mut HashSet<String>,
) {
    for account_id in account_ids {
        if initialized.insert(account_id) {
            collapsed.insert(format!("account-labels:{account_id}"));
            // A Gmail account's labels under More, as in Gmail (#253).
            collapsed.insert(format!("account-labels-more:{account_id}"));
            // The account's mailboxes under More (#665).
            collapsed.insert(crate::sidebar_views::account_more_key(account_id));
        }
    }
}

/// The key of the account section in `InboxState::collapsed_sidebar_sections`.
fn account_section_key(account_id: i64) -> String {
    format!("account:{account_id}")
}

/// The profile changes before its mailbox rows arrive. Both the heading and
/// its action follow the profile, including accounts still loading.
struct SidebarAccounts {
    connected: Vec<i64>,
    local: Option<i64>,
}

impl SidebarAccounts {
    fn for_view(state: &InboxState) -> Self {
        Self {
            connected: state
                .connected_accounts
                .iter()
                .map(|account| account.id)
                .filter(|id| state.shows_account(*id))
                .collect(),
            local: state.local_mail.map(|local| local.account_id),
        }
    }

    fn ids(&self) -> impl Iterator<Item = i64> {
        self.connected.iter().copied().chain(self.local)
    }

    fn any_open(&self, collapsed: &HashSet<String>) -> bool {
        self.ids()
            .any(|id| !collapsed.contains(&account_section_key(id)))
    }

    fn toggle_all(&self, collapsed: &mut HashSet<String>) {
        if self.any_open(collapsed) {
            collapsed.extend(self.ids().map(account_section_key));
        } else {
            for id in self.ids() {
                collapsed.remove(&account_section_key(id));
            }
        }
    }
}

pub(super) fn toggle_all_accounts(state: &mut InboxState) {
    SidebarAccounts::for_view(state).toggle_all(&mut state.collapsed_sidebar_sections);
}

pub(crate) fn collapse_new_folder_sections(
    folder_ids: impl IntoIterator<Item = i64>,
    initialized: &mut HashSet<i64>,
    collapsed: &mut HashSet<i64>,
) {
    for folder_id in folder_ids {
        if initialized.insert(folder_id) {
            collapsed.insert(folder_id);
        }
    }
}

// Slint image handles can compare unequal even when both are empty. Compare
// absent avatars semantically, otherwise every ordinary folder emits a change.
fn same_row(a: &SidebarRow, b: &SidebarRow) -> bool {
    let MailboxRow {
        account_id,
        folder_id,
        parent_folder_id,
        depth,
        has_children,
        expanded,
        role,
        is_selectable,
        no_adding,
        no_removing,
        no_marking,
        can_create_children,
        can_rename,
        can_delete,
        can_hide,
        label,
        scope,
        context,
        detail,
        avatar,
        avatar_image,
        has_avatar,
        avatar_tone,
        is_account,
        count,
        color,
        has_custom_color,
        status,
        refused,
        opens_shared_mailboxes,
        favorite,
    } = &a.mailbox;
    let other = &b.mailbox;
    a.key == b.key
        && a.kind == b.kind
        && a.view == b.view
        && a.open == b.open
        && a.show_row == b.show_row
        && a.reveal_row == b.reveal_row
        && a.label == b.label
        && *account_id == other.account_id
        && *folder_id == other.folder_id
        && *parent_folder_id == other.parent_folder_id
        && *depth == other.depth
        && *has_children == other.has_children
        && *expanded == other.expanded
        && *role == other.role
        && *is_selectable == other.is_selectable
        && *no_adding == other.no_adding
        && *no_removing == other.no_removing
        && *no_marking == other.no_marking
        && *can_create_children == other.can_create_children
        && *can_rename == other.can_rename
        && *can_delete == other.can_delete
        && *can_hide == other.can_hide
        && *label == other.label
        && *scope == other.scope
        && *context == other.context
        && *detail == other.detail
        && *avatar == other.avatar
        && *has_avatar == other.has_avatar
        && *avatar_tone == other.avatar_tone
        && *is_account == other.is_account
        && *count == other.count
        && *color == other.color
        && *has_custom_color == other.has_custom_color
        && *status == other.status
        && *refused == other.refused
        && *opens_shared_mailboxes == other.opens_shared_mailboxes
        && *favorite == other.favorite
        && (!has_avatar || *avatar_image == other.avatar_image)
}

/// The names the window gives the standard mailboxes and the automatic
/// categories in its language, lowercased, which the sidebar filter and the
/// label picker's search match as well as the names they are stored under.
#[derive(Debug, Default)]
pub(super) struct MailboxNames(Vec<(MailboxRole, String)>);

impl MailboxNames {
    fn matches(&self, role: MailboxRole, query: &str) -> bool {
        self.0
            .iter()
            .any(|(named, name)| *named == role && name.contains(query))
    }
}

thread_local! {
    // The UI thread filters the sidebar, so each thread keeps its own names
    // and tests running in parallel threads stay independent.
    static MAILBOX_NAMES: RefCell<MailboxNames> = RefCell::default();
}

/// Whether the window's name for `role` has `query`, which is lowercased.
pub(super) fn mailbox_name_matches(role: MailboxRole, query: &str) -> bool {
    MAILBOX_NAMES.with_borrow(|names| names.matches(role, query))
}

/// Gives this thread names in place of the window's, for tests.
#[cfg(test)]
pub(super) fn set_mailbox_names_for_test(names: &[(MailboxRole, &str)]) {
    MAILBOX_NAMES.set(MailboxNames(
        names
            .iter()
            .map(|(role, name)| (*role, name.to_lowercase()))
            .collect(),
    ));
}

/// Loads the names after the window's language changed.
pub(super) fn reload_mailbox_names(app: &AppWindow) {
    let words = app.global::<MailboxWords>();
    let names = StandardMailbox::ALL
        .into_iter()
        .map(StandardMailbox::role)
        .chain(Category::ALL.into_iter().map(category_role))
        .map(|role| (role, words.invoke_name(role).to_lowercase()))
        .collect();
    MAILBOX_NAMES.set(MailboxNames(names));
}

pub(super) fn refresh_sidebar(state: &Rc<RefCell<InboxState>>) {
    refresh_sidebar_with_motion(state, false);
}

pub(super) fn refresh_sidebar_with_motion(state: &Rc<RefCell<InboxState>>, animate: bool) {
    let mut state = state.borrow_mut();
    let accounts = SidebarAccounts::for_view(&state);
    let folder_ids = state
        .mailboxes
        .iter()
        .filter(|mailbox| !mailbox.is_account && mailbox.has_children && mailbox.folder_id >= 0)
        .map(|mailbox| mailbox.folder_id)
        .collect::<Vec<_>>();
    let InboxState {
        initialized_sidebar_accounts,
        initialized_sidebar_folders,
        collapsed_sidebar_sections,
        collapsed_folder_ids,
        ..
    } = &mut *state;
    collapse_new_account_sections(
        accounts.ids(),
        initialized_sidebar_accounts,
        collapsed_sidebar_sections,
    );
    collapse_new_folder_sections(
        folder_ids,
        initialized_sidebar_folders,
        collapsed_folder_ids,
    );
    let query = state.folder_filter.trim();
    let filtering = !query.is_empty();
    let no_collapsed_folders = HashSet::new();
    let mut mailboxes = make_mailbox_rows(
        &state.mailboxes,
        &state.profile_avatar_images,
        &state.labels,
        if filtering {
            &no_collapsed_folders
        } else {
            &state.collapsed_folder_ids
        },
        state.exclude_spam_trash_from_account_unread,
    );
    let statuses = crate::account_status::statuses(&state);
    for mailbox in mailboxes.iter_mut() {
        if !mailbox.is_account {
            mailbox.refused = state
                .folder_refusals
                .contains_key(&i64::from(mailbox.folder_id));
            continue;
        }
        if let Some(status) = statuses.get(&mailbox.account_id) {
            mailbox.status = status.clone();
        }
        mailbox.opens_shared_mailboxes = state.account_configs.iter().any(|config| {
            config.id == i64::from(mailbox.account_id) && config.opens_shared_mailboxes()
        });
    }
    let account_names = mailboxes
        .iter()
        .filter(|mailbox| mailbox.is_account)
        .map(|mailbox| (mailbox.account_id, mailbox.label.clone()))
        .collect::<HashMap<_, _>>();
    let gmail_account_ids = state
        .connected_accounts
        .iter()
        .filter(|account| account.mail_protocol == MailProtocol::Gmail)
        .filter_map(|account| i32::try_from(account.id).ok())
        .collect::<HashSet<_>>();
    let mut labels = make_label_rows(&state.labels, None, "");
    for label in &mut labels {
        if let Some(name) = account_names.get(&label.account_id) {
            label.account_name = name.clone();
        } else if label.is_global {
            label.account_name = "All accounts".into();
        }
        label.gmail = gmail_account_ids.contains(&label.account_id);
    }
    let mut rows = if filtering {
        MAILBOX_NAMES.with_borrow(|names| {
            make_filtered_sidebar_rows(mailboxes, labels, query, &gmail_account_ids, names)
        })
    } else {
        let mut unified = make_mailbox_rows(
            &state.unified_mailboxes,
            &state.profile_avatar_images,
            &state.labels,
            &no_collapsed_folders,
            state.exclude_spam_trash_from_account_unread,
        );
        for row in &mut unified {
            row.no_removing = row.role == MailboxRole::Trash
                && crate::mail_limits::trash_kept(
                    &state.mailboxes,
                    Scope::Unified(StandardMailbox::Trash),
                );
        }
        make_sidebar_rows(
            &accounts,
            mailboxes,
            unified,
            labels,
            &gmail_account_ids,
            &state.collapsed_sidebar_sections,
        )
    };
    crate::sidebar_views::annotate(&mut rows, &state.sidebar_views);
    crate::favorite_folders::mark(&mut rows, &state.favorites);
    if !filtering {
        crate::sidebar_views::place(
            &mut rows,
            &state.sidebar_views,
            &state.non_empty_views,
            &state.scope.to_string(),
            &state.collapsed_sidebar_sections,
        );
        crate::saved_searches::place(
            &mut rows,
            &state.saved_searches,
            &state.collapsed_sidebar_sections,
            state
                .local_mail
                .and_then(|local| i32::try_from(local.account_id).ok()),
        );
        crate::favorite_folders::place(
            &mut rows,
            &state.favorites,
            &state.mailboxes,
            &state.labels,
            |folder_id| state.folder_refusals.contains_key(&folder_id),
            &state.collapsed_sidebar_sections,
        );
    }
    set_label_badges(&mut rows, &state.labels, &state.sidebar_badges);
    crate::sidebar_state::changed(&state);
    // Model notifications can synchronously inspect application state.
    let model = Rc::clone(&state.sidebar_rows);
    let animation = Rc::clone(&state.sidebar_animation);
    drop(state);
    animation.reconcile(&model, rows, animate);
}

/// Puts the badges of label, category, Important and Other rows on them. A
/// collapsed nested label adds the labels it hides, as folders do.
fn set_label_badges(
    rows: &mut [SidebarRow],
    labels: &[flectar_mail_core::models::Label],
    badges: &SidebarBadges,
) {
    let own = |id: i64| badges.labels.get(&id).copied().unwrap_or(0);
    // Nested labels are named by path within their account, as
    // `account_label_rows` nests them: "Travel/2026" sits under "Travel".
    let ids = labels
        .iter()
        .map(|label| ((label.owner_account_id, label.name.as_str()), label.id))
        .collect::<HashMap<_, _>>();
    let mut hidden = HashMap::<i64, u32>::new();
    for label in labels.iter().filter(|label| own(label.id) > 0) {
        let mut name = label.name.as_str();
        while let Some((parent, _)) = name.rsplit_once('/') {
            let Some(parent_id) = ids.get(&(label.owner_account_id, parent)) else {
                break;
            };
            let total = hidden.entry(*parent_id).or_default();
            *total = total.saturating_add(own(label.id));
            name = parent;
        }
    }
    for row in rows {
        let count = match row.kind {
            SidebarRowKind::Important => {
                row.mailbox.count = sidebar_badge_text(badges.important as usize).into();
                continue;
            }
            SidebarRowKind::Other => {
                row.mailbox.count = sidebar_badge_text(badges.other as usize).into();
                continue;
            }
            SidebarRowKind::Category | SidebarRowKind::GlobalLabel => own(row.label.id.into()),
            SidebarRowKind::AccountLabel if row.label.has_children && !row.label.expanded => {
                let id = i64::from(row.label.id);
                own(id).saturating_add(hidden.get(&id).copied().unwrap_or(0))
            }
            SidebarRowKind::AccountLabel | SidebarRowKind::FavoriteLabel => {
                own(row.label.id.into())
            }
            _ => continue,
        };
        row.label.count = sidebar_badge_text(count as usize).into();
    }
}

fn make_filtered_sidebar_rows(
    mailboxes: Vec<MailboxRow>,
    labels: Vec<MailLabelRow>,
    query: &str,
    gmail_account_ids: &HashSet<i32>,
    mailbox_names: &MailboxNames,
) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;

    let query = query.to_lowercase();
    let mut accounts = Vec::new();
    let mut folders: HashMap<i32, Vec<MailboxRow>> = HashMap::new();
    for mut mailbox in mailboxes {
        if mailbox.is_account {
            // Search results show accounts open, with their folders' badges.
            mailbox.count = Default::default();
            accounts.push(mailbox);
        } else if mailbox.label.to_lowercase().contains(&query)
            || mailbox_names.matches(mailbox.role, &query)
        {
            folders.entry(mailbox.account_id).or_default().push(mailbox);
        }
    }

    let mut account_labels: HashMap<i32, Vec<MailLabelRow>> = HashMap::new();
    let mut global_labels = Vec::new();
    let mut categories = Vec::new();
    for mut label in labels.into_iter().filter(|label| {
        label.name.to_lowercase().contains(&query) || mailbox_names.matches(label.role, &query)
    }) {
        label.display_name = label.name.clone();
        label.depth = 0;
        label.has_children = false;
        label.expanded = true;
        label.can_create_children = gmail_account_ids.contains(&label.account_id);
        if label.is_auto {
            categories.push(label);
        } else if label.is_global {
            global_labels.push(label);
        } else {
            account_labels
                .entry(label.account_id)
                .or_default()
                .push(label);
        }
    }

    let mut rows = Vec::new();
    if !categories.is_empty() {
        rows.push(section(
            Kind::CategoriesSection,
            "categories",
            &HashSet::new(),
        ));
        rows.extend(categories.into_iter().map(|label| SidebarRow {
            key: format!("category:{}", label.id).into(),
            label,
            ..row(Kind::Category, "")
        }));
    }
    if !global_labels.is_empty() {
        rows.push(section(
            Kind::GlobalLabelsSection,
            "global-labels",
            &HashSet::new(),
        ));
        rows.extend(global_labels.into_iter().map(|label| SidebarRow {
            key: format!("global-label:{}", label.id).into(),
            label,
            ..row(Kind::GlobalLabel, "")
        }));
    }
    for account in accounts {
        let account_id = account.account_id;
        let matches = folders.remove(&account_id).unwrap_or_default();
        let label_matches = account_labels.remove(&account_id).unwrap_or_default();
        if matches.is_empty() && label_matches.is_empty() {
            continue;
        }
        rows.push(SidebarRow {
            open: true,
            mailbox: account,
            ..row(Kind::Account, format!("account:{account_id}"))
        });
        rows.extend(matches.into_iter().map(|mut mailbox| {
            // Search results are a flat projection; their original hierarchy
            // remains untouched and returns when the filter is cleared.
            mailbox.depth = 0;
            mailbox.has_children = false;
            let key = format!("mailbox:{account_id}:{}", mailbox.scope);
            SidebarRow {
                mailbox,
                ..row(Kind::Folder, key)
            }
        }));
        if !label_matches.is_empty() {
            rows.push(SidebarRow {
                mailbox: MailboxRow {
                    account_id,
                    ..Default::default()
                },
                open: true,
                ..row(
                    Kind::AccountLabelsSection,
                    format!("account-labels:{account_id}"),
                )
            });
            rows.extend(label_matches.into_iter().map(|label| SidebarRow {
                key: format!("account-label:{account_id}:{}", label.id).into(),
                label,
                ..row(Kind::AccountLabel, "")
            }));
        }
    }
    rows
}

fn row(kind: SidebarRowKind, key: impl Into<slint::SharedString>) -> SidebarRow {
    SidebarRow {
        kind,
        key: key.into(),
        show_row: true,
        ..Default::default()
    }
}

fn section(kind: SidebarRowKind, key: &str, collapsed: &HashSet<String>) -> SidebarRow {
    SidebarRow {
        open: !collapsed.contains(key),
        ..row(kind, key)
    }
}

fn account_label_rows(
    labels: &[MailLabelRow],
    account_id: i32,
    nested: bool,
    collapsed: &HashSet<String>,
) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;

    let account_labels = labels
        .iter()
        .filter(|label| label.account_id == account_id)
        .cloned()
        .collect::<Vec<_>>();
    if !nested {
        return account_labels
            .into_iter()
            .map(|mut label| {
                label.display_name = label.name.clone();
                SidebarRow {
                    key: format!("account-label:{account_id}:{}", label.id).into(),
                    label,
                    ..row(Kind::AccountLabel, "")
                }
            })
            .collect();
    }

    // As Gmail's label list shows them (#253): the labels it hides, and those
    // it shows only while they have unread mail when they have none, wait
    // under More with the labels in them.
    let more = labels_under_more(&account_labels);
    let (under_more, listed): (Vec<_>, Vec<_>) = account_labels
        .into_iter()
        .partition(|label| more.contains(&label.id));
    let mut rows = label_tree_rows(listed, account_id, collapsed);
    if !under_more.is_empty() {
        // Shut at first, below the labels it shows, and the others open
        // below it, as in Gmail.
        let key = format!("account-labels-more:{account_id}");
        let open = !collapsed.contains(&key);
        rows.push(SidebarRow {
            open,
            mailbox: MailboxRow {
                account_id,
                ..Default::default()
            },
            ..row(Kind::AccountLabelsMore, &key)
        });
        if open {
            rows.extend(label_tree_rows(under_more, account_id, collapsed));
        }
    }
    rows
}

/// The labels of one Gmail account that Gmail's label list doesn't show
/// now, with the labels in them (#253).
fn labels_under_more(labels: &[MailLabelRow]) -> HashSet<i32> {
    let has_unread = |label: &MailLabelRow| !label.count.is_empty() && label.count != "0";
    let not_shown = labels
        .iter()
        .filter(|label| {
            label.gmail
                && match label.listing {
                    LabelListing::Shown => false,
                    LabelListing::ShownIfUnread => !has_unread(label),
                    LabelListing::Hidden => true,
                }
        })
        .map(|label| label.name.as_str())
        .collect::<HashSet<_>>();
    labels
        .iter()
        .filter(|label| {
            let mut name = label.name.as_str();
            loop {
                if not_shown.contains(name) {
                    return true;
                }
                match name.rsplit_once('/') {
                    Some((parent, _)) => name = parent,
                    None => return false,
                }
            }
        })
        .map(|label| label.id)
        .collect()
}

/// One account's labels as a tree, a label in the one its name is in.
fn label_tree_rows(
    account_labels: Vec<MailLabelRow>,
    account_id: i32,
    collapsed: &HashSet<String>,
) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;

    let ids_by_name = account_labels
        .iter()
        .map(|label| (label.name.to_string(), label.id))
        .collect::<HashMap<_, _>>();
    let mut children: HashMap<Option<i32>, Vec<MailLabelRow>> = HashMap::new();
    for label in account_labels {
        let parent_id = label
            .name
            .rsplit_once('/')
            .and_then(|(parent, _)| ids_by_name.get(parent).copied());
        children.entry(parent_id).or_default().push(label);
    }

    let mut stack = children
        .remove(&None)
        .unwrap_or_default()
        .into_iter()
        .rev()
        .map(|label| (label, 0))
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    while let Some((mut label, depth)) = stack.pop() {
        let key = format!("gmail-label:{account_id}:{}", label.id);
        let descendants = children.remove(&Some(label.id)).unwrap_or_default();
        label.display_name = if depth > 0 {
            label
                .name
                .rsplit_once('/')
                .filter(|(_, leaf)| !leaf.is_empty())
                .map(|(_, leaf)| leaf.into())
                .unwrap_or_else(|| label.name.clone())
        } else {
            label.name.clone()
        };
        label.depth = depth;
        label.has_children = !descendants.is_empty();
        label.expanded = !collapsed.contains(&key);
        label.can_create_children = true;
        rows.push(SidebarRow {
            key: key.clone().into(),
            label,
            ..row(Kind::AccountLabel, "")
        });
        if !collapsed.contains(&key) {
            stack.extend(
                descendants
                    .into_iter()
                    .rev()
                    .map(|child| (child, depth.saturating_add(1))),
            );
        }
    }
    rows
}

/// Unified layout: shortcuts, shared navigation, then accounts. Single-account
/// layout: the account first, then the shared categories and labels that
/// remain reachable without the unified section.
fn make_sidebar_rows(
    profile: &SidebarAccounts,
    mailboxes: Vec<MailboxRow>,
    unified: Vec<MailboxRow>,
    labels: Vec<MailLabelRow>,
    gmail_account_ids: &HashSet<i32>,
    collapsed: &HashSet<String>,
) -> Vec<SidebarRow> {
    let shared = shared_navigation_rows(&labels, collapsed);
    let accounts = account_rows(mailboxes, &labels, gmail_account_ids, collapsed);
    // Local mail has its own section but doesn't need unified shortcuts.
    match profile.connected.len() {
        2.. => {
            let mut rows = unified_rows(unified);
            rows.extend(shared);
            rows.push(SidebarRow {
                open: profile.any_open(collapsed),
                ..row(SidebarRowKind::AccountsHeading, "accounts-heading")
            });
            rows.extend(accounts);
            rows
        }
        // Mail kept on this device comes last, after what the account shares.
        _ => {
            let (local, mut rows): (Vec<_>, Vec<_>) = accounts
                .into_iter()
                .partition(|row| Some(i64::from(row.mailbox.account_id)) == profile.local);
            // Snoozed follows the account's Starred and Scheduled its Sent,
            // as in the unified list.
            let after = |rows: &[SidebarRow], suffix: &str| {
                rows.iter()
                    .position(|row| row.mailbox.scope.ends_with(suffix))
                    .map(|found| found + 1)
            };
            // Without a Starred row, they lead the account's own rows,
            // under its header.
            let header = rows
                .iter()
                .position(|row| row.mailbox.is_account)
                .map_or(0, |found| found + 1);
            // They are the account's rows: a collapsed account hides them.
            let open = rows
                .iter()
                .find(|row| row.mailbox.is_account)
                .is_none_or(|account| account.open);
            if open {
                let snoozed = after(&rows, ":Starred").unwrap_or(header);
                rows.insert(snoozed, row(SidebarRowKind::Snoozed, "snoozed"));
                let scheduled = after(&rows, ":Sent").unwrap_or(snoozed + 1);
                rows.insert(scheduled, row(SidebarRowKind::Scheduled, "scheduled"));
            }
            rows.extend(shared);
            rows.extend(local);
            rows
        }
    }
}

fn unified_rows(unified: Vec<MailboxRow>) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;
    let mut rows = vec![
        row(Kind::UnifiedHeading, "unified-heading"),
        row(Kind::UnifiedInbox, "unified-inbox"),
    ];
    for mailbox in unified {
        let follower = match mailbox.scope.as_str() {
            // Snoozed mail of every account after Starred, and mail waiting
            // to be sent after Sent, as in Gmail.
            "Unified Starred" => Some(row(Kind::Snoozed, "snoozed")),
            "Unified Sent" => Some(row(Kind::Scheduled, "scheduled")),
            _ => None,
        };
        rows.push(SidebarRow {
            key: format!("unified:{}", mailbox.scope).into(),
            mailbox,
            ..row(Kind::UnifiedMailbox, "")
        });
        rows.extend(follower);
    }
    rows
}

fn shared_navigation_rows(labels: &[MailLabelRow], collapsed: &HashSet<String>) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;
    let mut rows = vec![section(Kind::CategoriesSection, "categories", collapsed)];
    if !collapsed.contains("categories") {
        rows.push(row(Kind::Important, "important"));
        rows.push(row(Kind::Other, "other"));
        rows.extend(
            labels
                .iter()
                .filter(|label| label.is_auto)
                .map(|label| SidebarRow {
                    label: label.clone(),
                    ..row(Kind::Category, format!("category:{}", label.id))
                }),
        );
    }
    if labels.iter().any(|label| label.is_global) {
        rows.push(section(
            Kind::GlobalLabelsSection,
            "global-labels",
            collapsed,
        ));
        if !collapsed.contains("global-labels") {
            rows.extend(
                labels
                    .iter()
                    .filter(|label| label.is_global)
                    .map(|label| SidebarRow {
                        key: format!("global-label:{}", label.id).into(),
                        label: label.clone(),
                        ..row(Kind::GlobalLabel, "")
                    }),
            );
        }
    }
    rows
}

fn account_rows(
    mailboxes: Vec<MailboxRow>,
    labels: &[MailLabelRow],
    gmail_account_ids: &HashSet<i32>,
    collapsed: &HashSet<String>,
) -> Vec<SidebarRow> {
    use SidebarRowKind as Kind;
    let mut rows = Vec::new();
    // Group once by stable account id, not display text. Preserve account and
    // folder order even when providers return interleaved mailbox entries.
    let mut accounts = Vec::new();
    let mut folders: HashMap<i32, Vec<MailboxRow>> = HashMap::new();
    for mailbox in mailboxes {
        if mailbox.is_account {
            accounts.push(mailbox);
        } else {
            folders.entry(mailbox.account_id).or_default().push(mailbox);
        }
    }
    for mut account in accounts {
        let account_id = account.account_id;
        let account_name = account.label.clone();
        let can_create_top_level_mailbox = account.can_create_children;
        let key = account_section_key(i64::from(account_id));
        let open = !collapsed.contains(&key);
        // An open account shows each folder's badge instead of their total.
        if open {
            account.count = Default::default();
        }
        rows.push(SidebarRow {
            mailbox: account,
            ..section(Kind::Account, &key, collapsed)
        });
        if open {
            rows.extend(
                folders
                    .remove(&account_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mailbox| SidebarRow {
                        key: format!("mailbox:{account_id}:{}", mailbox.scope).into(),
                        mailbox,
                        ..row(Kind::Folder, "")
                    }),
            );
            if !gmail_account_ids.contains(&account_id) && can_create_top_level_mailbox {
                rows.push(SidebarRow {
                    mailbox: MailboxRow {
                        account_id,
                        folder_id: -1,
                        // The New folder dialog can offer it as the place.
                        context: account_name.clone(),
                        ..Default::default()
                    },
                    ..row(Kind::NewFolder, format!("new-folder:{account_id}"))
                });
            }
            let label_key = format!("account-labels:{account_id}");
            if gmail_account_ids.contains(&account_id)
                || labels.iter().any(|label| label.account_id == account_id)
            {
                rows.push(SidebarRow {
                    mailbox: MailboxRow {
                        account_id,
                        ..Default::default()
                    },
                    ..section(Kind::AccountLabelsSection, &label_key, collapsed)
                });
                if !collapsed.contains(&label_key) {
                    rows.extend(account_label_rows(
                        labels,
                        account_id,
                        gmail_account_ids.contains(&account_id),
                        collapsed,
                    ));
                    if gmail_account_ids.contains(&account_id) {
                        rows.push(SidebarRow {
                            mailbox: MailboxRow {
                                account_id,
                                context: account_name.clone(),
                                ..Default::default()
                            },
                            ..row(Kind::NewLabel, format!("new-label:{account_id}"))
                        });
                    }
                }
            }
        }
    }
    rows
}

#[cfg(test)]
fn profile(count: i32) -> SidebarAccounts {
    SidebarAccounts {
        connected: (1..=i64::from(count)).collect(),
        local: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SidebarRowKind as Kind;
    use slint::private_unstable_api::re_exports::{
        ModelChangeListener, ModelChangeListenerContainer,
    };
    use std::pin::Pin;

    fn assert_rows_equal(actual: &[SidebarRow], expected: &[SidebarRow]) {
        assert_eq!(actual.len(), expected.len());
        for (a, b) in actual.iter().zip(expected) {
            assert!(same_row(a, b), "{a:?} != {b:?}");
        }
    }

    fn accounts(count: i32, folders: i32) -> Vec<MailboxRow> {
        (1..=count)
            .flat_map(|account_id| {
                let account = MailboxRow {
                    account_id,
                    is_account: true,
                    can_create_children: true,
                    label: "Same display name".into(),
                    context: "Same display name".into(),
                    ..Default::default()
                };
                std::iter::once(account).chain((0..folders).map(move |folder| MailboxRow {
                    account_id,
                    folder_id: account_id * folders + folder,
                    scope: format!("Folder:{}", account_id * folders + folder).into(),
                    label: format!("Folder {folder}").into(),
                    context: "Same display name".into(),
                    depth: folder % 3,
                    has_children: folder % 3 == 0,
                    expanded: true,
                    ..Default::default()
                }))
            })
            .collect()
    }

    fn defaults() -> HashSet<String> {
        HashSet::from(["categories".into(), "global-labels".into()])
    }

    #[test]
    fn label_rows_show_their_unread_mail_and_collapsed_ones_what_they_hide() {
        use flectar_mail_core::models::Label;
        let label = |id, name: &str, owner_account_id| Label {
            id,
            name: name.into(),
            color: "#6b7280".into(),
            keyword: name.into(),
            position: 0,
            owner_account_id,
            is_auto: false,
            list_visibility: Default::default(),
        };
        let labels = vec![
            Label {
                is_auto: true,
                ..label(1, "News", None)
            },
            label(20, "Work", None),
            label(30, "Travel", Some(2)),
            label(31, "Travel/2026", Some(2)),
            label(32, "Travel/2026/Spring", Some(2)),
            // Another account's label with the same path is not nested here.
            label(40, "Travel/2026", Some(3)),
        ];
        let badges = SidebarBadges {
            labels: HashMap::from([(1, 4), (20, 2), (30, 1), (31, 3), (32, 5), (40, 8)]),
            important: 7,
            other: 9,
        };
        let label_row = |kind, id, has_children, expanded| SidebarRow {
            label: MailLabelRow {
                id,
                has_children,
                expanded,
                ..Default::default()
            },
            ..row(kind, format!("label:{id}"))
        };
        let mut rows = vec![
            row(Kind::Important, "important"),
            row(Kind::Other, "other"),
            label_row(Kind::Category, 1, false, true),
            label_row(Kind::GlobalLabel, 20, false, true),
            label_row(Kind::AccountLabel, 30, true, false),
            label_row(Kind::AccountLabel, 31, true, true),
        ];

        set_label_badges(&mut rows, &labels, &badges);

        let counts = rows
            .iter()
            .map(|row| match row.kind {
                Kind::Important | Kind::Other => row.mailbox.count.to_string(),
                _ => row.label.count.to_string(),
            })
            .collect::<Vec<_>>();
        assert_eq!(counts, ["7", "9", "4", "2", "9", "3"]);
    }

    #[test]
    fn an_account_shows_its_total_only_while_collapsed() {
        let mut mailboxes = accounts(1, 2);
        mailboxes[0].count = "5".into();
        let account_count = |collapsed: &HashSet<String>| {
            make_sidebar_rows(
                &profile(1),
                mailboxes.clone(),
                Vec::new(),
                Vec::new(),
                &HashSet::new(),
                collapsed,
            )
            .into_iter()
            .find(|row| row.kind == Kind::Account)
            .unwrap()
            .mailbox
            .count
        };
        assert_eq!(account_count(&HashSet::new()), "");
        assert_eq!(account_count(&HashSet::from(["account:1".into()])), "5");
        // Search results show accounts open.
        let filtered = make_filtered_sidebar_rows(
            mailboxes.clone(),
            Vec::new(),
            "folder",
            &HashSet::new(),
            &MailboxNames::default(),
        );
        assert_eq!(filtered[0].kind, Kind::Account);
        assert_eq!(filtered[0].mailbox.count, "");
    }

    #[test]
    fn a_collapsed_single_account_hides_its_snoozed_and_scheduled_too() {
        let mailboxes = accounts(1, 7);
        let account = mailboxes
            .iter()
            .find(|mailbox| mailbox.is_account)
            .unwrap()
            .account_id;
        let shown = |collapsed: HashSet<String>| {
            make_sidebar_rows(
                &profile(1),
                accounts(1, 7),
                vec![],
                vec![],
                &HashSet::new(),
                &collapsed,
            )
            .iter()
            .filter(|row| matches!(row.kind, Kind::Snoozed | Kind::Scheduled))
            .count()
        };
        assert_eq!(shown(HashSet::new()), 2);
        assert_eq!(shown(HashSet::from([format!("account:{account}")])), 0);
    }

    #[test]
    fn single_account_folders_precede_shared_navigation_without_duplicates() {
        let labels = vec![
            MailLabelRow {
                id: 11,
                account_id: 1,
                name: "Travel".into(),
                ..Default::default()
            },
            MailLabelRow {
                id: 12,
                is_global: true,
                name: "Projects".into(),
                ..Default::default()
            },
            MailLabelRow {
                id: 13,
                is_auto: true,
                name: "Newsletters".into(),
                ..Default::default()
            },
        ];
        for count in 0..=2 {
            let rows = make_sidebar_rows(
                &profile(count),
                accounts(count, 7),
                vec![MailboxRow {
                    scope: "Unified Starred".into(),
                    ..Default::default()
                }],
                labels.clone(),
                &HashSet::new(),
                &HashSet::new(),
            );
            for kind in [
                Kind::UnifiedHeading,
                Kind::UnifiedInbox,
                Kind::UnifiedMailbox,
                Kind::AccountsHeading,
            ] {
                assert_eq!(
                    rows.iter().filter(|row| row.kind == kind).count(),
                    usize::from(count > 1)
                );
            }
            for kind in [
                Kind::Category,
                Kind::GlobalLabel,
                Kind::Important,
                Kind::Other,
            ] {
                assert_eq!(rows.iter().filter(|row| row.kind == kind).count(), 1);
            }
            assert_eq!(
                rows.iter().filter(|row| row.kind == Kind::Folder).count(),
                (count * 7) as usize
            );
            if count == 1 {
                assert_eq!(rows[0].kind, Kind::Account);
                let last_account_row = rows
                    .iter()
                    .rposition(|row| row.kind == Kind::AccountLabel)
                    .unwrap();
                let shared = rows
                    .iter()
                    .position(|row| row.kind == Kind::CategoriesSection)
                    .unwrap();
                assert!(last_account_row < shared);
            }
        }
    }

    #[test]
    fn changing_account_count_preserves_collapsed_sections_and_row_identity() {
        let collapsed = HashSet::from(["account:1".into(), "categories".into()]);
        let model = SidebarModel::default();
        for count in [2, 1, 2, 0, 1] {
            let rows = make_sidebar_rows(
                &profile(count),
                accounts(count, 7),
                vec![],
                vec![],
                &HashSet::new(),
                &collapsed,
            );
            model.reconcile(rows.clone());
            assert_rows_equal(&model.iter().collect::<Vec<_>>(), &rows);
            assert!(
                !rows
                    .iter()
                    .any(|row| row.kind == Kind::Folder && row.mailbox.account_id == 1)
            );
            assert!(!rows.iter().any(|row| row.kind == Kind::Important));
            if count > 0 {
                let account = rows.iter().find(|row| row.key == "account:1").unwrap();
                assert!(!account.open);
            }
        }
    }

    #[test]
    fn new_account_labels_start_collapsed_without_collapsing_accounts() {
        let mut initialized = HashSet::new();
        let mut collapsed = defaults();
        collapse_new_account_sections([1, 2], &mut initialized, &mut collapsed);
        assert!(!collapsed.contains("account:1"));
        assert!(collapsed.contains("account-labels:1"));
        assert!(!collapsed.contains("account:2"));
        assert!(collapsed.contains("account-labels:2"));

        collapsed.remove("account-labels:1");
        collapse_new_account_sections([1, 2, 3], &mut initialized, &mut collapsed);
        assert!(!collapsed.contains("account:1"));
        assert!(!collapsed.contains("account-labels:1"));
        assert!(!collapsed.contains("account:3"));
        assert!(collapsed.contains("account-labels:3"));
    }

    #[test]
    fn all_accounts_toggle_collapses_open_accounts_and_expands_them_again() {
        let mut collapsed = defaults();
        collapsed.insert("account:2".into());
        collapsed.insert("account-labels:1".into());
        collapsed.insert("account-labels-more:1".into());
        collapsed.insert("account-more:1".into());

        profile(3).toggle_all(&mut collapsed);
        for account_id in 1..=3 {
            assert!(collapsed.contains(&format!("account:{account_id}")));
        }
        // Expanding restores what each account showed inside it.
        assert!(collapsed.contains("account-labels:1"));
        assert!(collapsed.contains("account-labels-more:1"));
        assert!(collapsed.contains("account-more:1"));
        assert!(collapsed.contains("categories"));

        profile(3).toggle_all(&mut collapsed);
        for account_id in 1..=3 {
            assert!(!collapsed.contains(&format!("account:{account_id}")));
        }
        assert!(collapsed.contains("account-labels:1"));
        assert!(collapsed.contains("account-labels-more:1"));
        assert!(collapsed.contains("account-more:1"));
        assert!(collapsed.contains("categories"));
    }

    #[test]
    fn accounts_heading_shows_expand_all_only_when_every_account_is_collapsed() {
        let heading = |collapsed: &HashSet<String>| {
            make_sidebar_rows(
                &profile(2),
                accounts(2, 1),
                vec![],
                vec![],
                &HashSet::new(),
                collapsed,
            )
            .into_iter()
            .find(|row| row.kind == Kind::AccountsHeading)
            .unwrap()
            .open
        };
        assert!(heading(&defaults()));
        assert!(heading(&HashSet::from(["account:1".into()])));
        assert!(!heading(&HashSet::from([
            "account:1".into(),
            "account:2".into()
        ])));
    }

    #[test]
    fn toggling_during_a_profile_change_includes_accounts_still_loading() {
        let shown = SidebarAccounts {
            connected: vec![1, 2],
            local: Some(3),
        };
        let rows = |loaded, collapsed: &HashSet<String>| {
            make_sidebar_rows(
                &shown,
                accounts(loaded, 1),
                vec![],
                vec![],
                &HashSet::new(),
                collapsed,
            )
        };
        let heading_open = |rows: &[SidebarRow]| {
            rows.iter()
                .find(|row| row.kind == Kind::AccountsHeading)
                .unwrap()
                .open
        };
        // Only the first account carried over. Account 4 belongs to another profile.
        let mut collapsed = HashSet::from(["account:1".into(), "account:4".into()]);
        assert!(heading_open(&rows(1, &collapsed)));
        shown.toggle_all(&mut collapsed);
        assert!(!heading_open(&rows(1, &collapsed)));
        let loaded = rows(3, &collapsed);
        assert!(!heading_open(&loaded));
        assert_eq!(
            loaded
                .iter()
                .filter(|row| row.kind == Kind::Account)
                .map(|row| row.open)
                .collect::<Vec<_>>(),
            [false, false, false]
        );

        // With no rows loaded yet the same profile must still offer Expand all.
        assert!(!heading_open(&rows(0, &collapsed)));
        shown.toggle_all(&mut collapsed);
        assert_eq!(collapsed, HashSet::from(["account:4".into()]));
    }

    #[test]
    fn new_folder_branches_start_collapsed_without_overriding_user_expansion() {
        let mut initialized = HashSet::new();
        let mut collapsed = HashSet::new();
        collapse_new_folder_sections([10, 20], &mut initialized, &mut collapsed);
        assert_eq!(collapsed, HashSet::from([10, 20]));

        collapsed.remove(&10);
        collapse_new_folder_sections([10, 20, 30], &mut initialized, &mut collapsed);
        assert_eq!(collapsed, HashSet::from([20, 30]));
    }

    #[test]
    fn every_folder_occurs_once_and_stays_with_its_account() {
        for (account_count, folder_count) in [(1, 750), (5, 150), (50, 150)] {
            let rows = make_sidebar_rows(
                &profile(account_count),
                accounts(account_count, folder_count),
                vec![],
                vec![],
                &HashSet::new(),
                &defaults(),
            );
            assert_eq!(
                rows.iter().filter(|row| row.kind == Kind::Folder).count(),
                (account_count * folder_count) as usize
            );
            assert_eq!(
                rows.iter()
                    .map(|row| &row.key)
                    .collect::<HashSet<_>>()
                    .len(),
                rows.len()
            );
            let mut account = 0;
            for entry in rows {
                match entry.kind {
                    Kind::Account => account = entry.mailbox.account_id,
                    Kind::Folder | Kind::NewFolder => assert_eq!(entry.mailbox.account_id, account),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn account_order_and_interleaved_folders_use_ids_not_display_names() {
        let data = accounts(2, 2);
        let interleaved = [3, 1, 4, 0, 5, 2].map(|i| data[i].clone()).to_vec();
        let rows = make_sidebar_rows(
            &profile(2),
            interleaved,
            vec![],
            vec![],
            &HashSet::new(),
            &defaults(),
        );
        let ids: Vec<_> = rows
            .iter()
            .filter(|row| row.kind == Kind::Account || row.kind == Kind::Folder)
            .map(|row| (row.kind, row.mailbox.account_id, row.mailbox.folder_id))
            .collect();
        assert_eq!(
            ids,
            vec![
                (Kind::Account, 2, 0),
                (Kind::Folder, 2, 4),
                (Kind::Folder, 2, 5),
                (Kind::Account, 1, 0),
                (Kind::Folder, 1, 2),
                (Kind::Folder, 1, 3)
            ]
        );
    }

    #[test]
    fn same_named_labels_remain_distinct_under_their_accounts() {
        let labels = vec![
            MailLabelRow {
                id: 11,
                account_id: 1,
                name: "Travel".into(),
                ..Default::default()
            },
            MailLabelRow {
                id: 22,
                account_id: 2,
                name: "Travel".into(),
                ..Default::default()
            },
        ];
        let rows = make_sidebar_rows(
            &profile(2),
            accounts(2, 1),
            vec![],
            labels,
            &HashSet::new(),
            &HashSet::new(),
        );
        let account_labels = rows
            .iter()
            .filter(|row| row.kind == Kind::AccountLabel)
            .map(|row| (row.label.account_id, row.label.id, row.label.name.clone()))
            .collect::<Vec<_>>();

        assert_eq!(account_labels.len(), 2);
        assert_eq!(account_labels[0].0, 1);
        assert_eq!(account_labels[0].1, 11);
        assert_eq!(account_labels[0].2, "Travel");
        assert_eq!(account_labels[1].0, 2);
        assert_eq!(account_labels[1].1, 22);
        assert_eq!(account_labels[1].2, "Travel");
    }

    #[test]
    fn gmail_creates_labels_while_other_accounts_create_folders() {
        let rows = make_sidebar_rows(
            &profile(2),
            accounts(2, 0),
            vec![],
            vec![],
            &HashSet::from([1]),
            &HashSet::new(),
        );
        assert!(
            rows.iter()
                .any(|row| { row.kind == Kind::NewLabel && row.mailbox.account_id == 1 })
        );
        assert!(
            !rows
                .iter()
                .any(|row| { row.kind == Kind::NewFolder && row.mailbox.account_id == 1 })
        );
        // It names the account, which New folder can offer as the place.
        assert!(rows.iter().any(|row| {
            row.kind == Kind::NewFolder
                && row.mailbox.account_id == 2
                && row.mailbox.context == "Same display name"
        }));
        assert!(
            !rows
                .iter()
                .any(|row| { row.kind == Kind::NewLabel && row.mailbox.account_id == 2 })
        );
    }

    #[test]
    fn local_mail_follows_what_a_single_account_shares() {
        // One account, then local mail with one folder.
        let rows = make_sidebar_rows(
            &SidebarAccounts {
                local: Some(2),
                ..profile(1)
            },
            accounts(2, 1),
            vec![],
            vec![],
            &HashSet::new(),
            &defaults(),
        );
        let categories = rows
            .iter()
            .position(|row| row.kind == Kind::CategoriesSection)
            .unwrap();
        assert!(
            rows[..categories]
                .iter()
                .all(|row| row.mailbox.account_id != 2)
        );
        assert_eq!(rows[categories + 1].kind, Kind::Account);
        assert!(
            rows[categories + 1..]
                .iter()
                .all(|row| row.mailbox.account_id == 2)
        );

        // With several accounts it comes last already: the mailbox list puts
        // it after them.
        let rows = make_sidebar_rows(
            &SidebarAccounts {
                local: Some(3),
                ..profile(2)
            },
            accounts(3, 1),
            vec![],
            vec![],
            &HashSet::new(),
            &defaults(),
        );
        let local = rows
            .iter()
            .position(|row| row.mailbox.account_id == 3)
            .unwrap();
        assert!(
            rows[..local]
                .iter()
                .any(|row| row.kind == Kind::AccountsHeading)
        );
        assert!(rows[local..].iter().all(|row| row.mailbox.account_id == 3));
    }

    #[test]
    fn account_without_root_creation_right_has_no_new_folder_action() {
        let mut rows_input = accounts(1, 0);
        rows_input[0].can_create_children = false;
        let rows = make_sidebar_rows(
            &profile(1),
            rows_input,
            vec![],
            vec![],
            &HashSet::new(),
            &HashSet::new(),
        );
        assert!(!rows.iter().any(|row| row.kind == Kind::NewFolder));
    }

    #[test]
    fn gmail_labels_form_a_collapsible_tree_without_inventing_parents() {
        let label = |id, name: &str| MailLabelRow {
            id,
            account_id: 1,
            name: name.into(),
            display_name: name.into(),
            ..Default::default()
        };
        let labels = vec![
            label(1, "Projects"),
            label(2, "Projects/Launch"),
            label(3, "Projects/Launch/Design"),
            label(4, "Orphan/Child"),
        ];
        let rows = make_sidebar_rows(
            &profile(1),
            accounts(1, 0),
            vec![],
            labels.clone(),
            &HashSet::from([1]),
            &HashSet::new(),
        );
        let visible = rows
            .iter()
            .filter(|row| row.kind == Kind::AccountLabel)
            .map(|row| {
                (
                    row.label.id,
                    row.label.display_name.to_string(),
                    row.label.depth,
                    row.label.has_children,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            [
                (1, "Projects".into(), 0, true),
                (2, "Launch".into(), 1, true),
                (3, "Design".into(), 2, false),
                (4, "Orphan/Child".into(), 0, false),
            ]
        );

        let collapsed = make_sidebar_rows(
            &profile(1),
            accounts(1, 0),
            vec![],
            labels,
            &HashSet::from([1]),
            &HashSet::from(["gmail-label:1:1".into()]),
        );
        assert_eq!(
            collapsed
                .iter()
                .filter(|row| row.kind == Kind::AccountLabel)
                .map(|row| row.label.id)
                .collect::<Vec<_>>(),
            [1, 4]
        );
        assert!(
            !collapsed
                .iter()
                .find(|row| row.label.id == 1)
                .unwrap()
                .label
                .expanded
        );
    }

    #[test]
    fn gmail_labels_its_label_list_hides_wait_under_more() {
        let label = |id, name: &str, listing, count: &str| MailLabelRow {
            id,
            account_id: 1,
            name: name.into(),
            display_name: name.into(),
            gmail: true,
            listing,
            count: count.into(),
            ..Default::default()
        };
        let labels = vec![
            label(1, "Work", LabelListing::Shown, ""),
            label(2, "Old", LabelListing::Hidden, ""),
            label(3, "Old/2019", LabelListing::Shown, "3"),
            label(4, "Receipts", LabelListing::ShownIfUnread, ""),
            label(5, "Travel", LabelListing::ShownIfUnread, "2"),
        ];
        let rows = |collapsed: &HashSet<String>| {
            make_sidebar_rows(
                &profile(1),
                accounts(1, 0),
                vec![],
                labels.clone(),
                &HashSet::from([1]),
                collapsed,
            )
            .into_iter()
            .filter(|row| matches!(row.kind, Kind::AccountLabel | Kind::AccountLabelsMore))
            .map(|row| match row.kind {
                Kind::AccountLabel => row.label.display_name.to_string(),
                _ => format!("{} open={}", row.key, row.open),
            })
            .collect::<Vec<_>>()
        };
        // Shut, More follows the labels Gmail shows: one with unread mail
        // that shows only then, and not the labels in a hidden one.
        assert_eq!(
            rows(&HashSet::from(["account-labels-more:1".to_owned()])),
            ["Work", "Travel", "account-labels-more:1 open=false"]
        );
        // Open, the rest show below it, as a tree of their own.
        assert_eq!(
            rows(&HashSet::new()),
            [
                "Work",
                "Travel",
                "account-labels-more:1 open=true",
                "Old",
                "2019",
                "Receipts",
            ]
        );
        // Other accounts' labels show whatever their listing.
        let other = vec![MailLabelRow {
            gmail: false,
            listing: LabelListing::Hidden,
            ..label(6, "Kept", LabelListing::Hidden, "")
        }];
        let kept = make_sidebar_rows(
            &profile(1),
            accounts(1, 0),
            vec![],
            other,
            &HashSet::new(),
            &HashSet::new(),
        );
        assert!(kept.iter().any(|row| row.label.id == 6));
        assert!(!kept.iter().any(|row| row.kind == Kind::AccountLabelsMore));
    }

    #[test]
    fn a_new_accounts_more_rows_start_shut() {
        let mut initialized = HashSet::new();
        let mut collapsed = HashSet::new();
        collapse_new_account_sections([1], &mut initialized, &mut collapsed);
        assert!(collapsed.contains("account-labels-more:1"));
        assert!(collapsed.contains("mailboxes-more:1"));
        // Opened later, they stay open.
        collapsed.remove("account-labels-more:1");
        collapsed.remove("mailboxes-more:1");
        collapse_new_account_sections([1], &mut initialized, &mut collapsed);
        assert!(!collapsed.contains("account-labels-more:1"));
        assert!(!collapsed.contains("mailboxes-more:1"));
    }

    #[test]
    fn sidebar_filter_finds_account_and_global_labels() {
        let labels = vec![
            MailLabelRow {
                id: 11,
                account_id: 1,
                name: "Travel".into(),
                ..Default::default()
            },
            MailLabelRow {
                id: 22,
                name: "Travel plans".into(),
                is_global: true,
                ..Default::default()
            },
        ];
        let rows = make_filtered_sidebar_rows(
            accounts(2, 0),
            labels,
            "travel",
            &HashSet::new(),
            &MailboxNames::default(),
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == Kind::AccountLabel && row.label.id == 11)
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == Kind::GlobalLabel && row.label.id == 22)
        );
    }

    fn category_rows() -> Vec<MailLabelRow> {
        vec![
            MailLabelRow {
                id: 1,
                name: "Marketing".into(),
                is_auto: true,
                role: MailboxRole::Marketing,
                ..Default::default()
            },
            // A category with a name of its own has no role to be named by.
            MailLabelRow {
                id: 2,
                name: "Offers".into(),
                is_auto: true,
                ..Default::default()
            },
            MailLabelRow {
                id: 3,
                name: "Social".into(),
                is_auto: true,
                role: MailboxRole::Social,
                ..Default::default()
            },
            MailLabelRow {
                id: 4,
                name: "Marketing plans".into(),
                is_global: true,
                ..Default::default()
            },
        ]
    }

    #[test]
    fn category_rows_keep_their_roles_and_stored_names() {
        let rows = shared_navigation_rows(&category_rows(), &HashSet::new());
        let categories = rows
            .iter()
            .filter(|row| row.kind == Kind::Category)
            .map(|row| (row.label.id, row.label.role, row.label.name.to_string()))
            .collect::<Vec<_>>();
        assert_eq!(
            categories,
            [
                (1, MailboxRole::Marketing, "Marketing".into()),
                (2, MailboxRole::None, "Offers".into()),
                (3, MailboxRole::Social, "Social".into()),
            ]
        );

        let filtered = make_filtered_sidebar_rows(
            accounts(1, 0),
            category_rows(),
            "marketing",
            &HashSet::new(),
            &MailboxNames::default(),
        );
        let roles = filtered
            .iter()
            .filter(|row| row.kind == Kind::Category)
            .map(|row| (row.label.id, row.label.role))
            .collect::<Vec<_>>();
        assert_eq!(roles, [(1, MailboxRole::Marketing)]);
    }

    #[test]
    fn category_filter_matches_the_names_the_window_shows() {
        // The window's names stand for the roles, not for the names stored.
        let names = MailboxNames(vec![
            (MailboxRole::Marketing, "营销".into()),
            (MailboxRole::Social, "社交".into()),
        ]);
        let found = |query| {
            make_filtered_sidebar_rows(
                accounts(1, 0),
                category_rows(),
                query,
                &HashSet::new(),
                &names,
            )
            .into_iter()
            .filter(|row| matches!(row.kind, Kind::Category | Kind::GlobalLabel))
            .map(|row| row.label.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(found("营销"), [1]);
        assert_eq!(found("社交"), [3]);
        // The stored English names still find them, as folders' do, and a
        // renamed category is found by its own name only.
        assert_eq!(found("marketing"), [1, 4]);
        assert_eq!(found("offers"), [2]);
        assert!(found("推销").is_empty());
    }

    #[test]
    fn section_state_survives_parent_collapse_refresh_and_reorder() {
        let labels = vec![
            MailLabelRow {
                id: 1,
                is_auto: true,
                ..Default::default()
            },
            MailLabelRow {
                id: 2,
                is_global: true,
                ..Default::default()
            },
        ];
        let mut collapsed = HashSet::from(["account:1".into()]);
        let open = make_sidebar_rows(
            &profile(2),
            accounts(2, 3),
            vec![],
            labels.clone(),
            &HashSet::new(),
            &collapsed,
        );
        assert!(open.iter().any(|row| row.kind == Kind::Category));
        assert!(open.iter().any(|row| row.kind == Kind::GlobalLabel));
        assert!(
            !open.iter().any(|row| row.mailbox.account_id == 1
                && matches!(row.kind, Kind::Folder | Kind::NewFolder))
        );
        collapsed.insert("categories".into());
        collapsed.insert("global-labels".into());
        let closed = make_sidebar_rows(
            &profile(2),
            accounts(2, 3),
            vec![],
            labels.clone(),
            &HashSet::new(),
            &collapsed,
        );
        assert!(
            !closed
                .iter()
                .any(|row| matches!(row.kind, Kind::Category | Kind::GlobalLabel))
        );
        collapsed.remove("categories");
        collapsed.remove("global-labels");
        assert_rows_equal(
            &open,
            &make_sidebar_rows(
                &profile(2),
                accounts(2, 3),
                vec![],
                labels,
                &HashSet::new(),
                &collapsed,
            ),
        );
        let mut reordered = accounts(2, 3);
        reordered.rotate_left(4);
        let rows = make_sidebar_rows(
            &profile(2),
            reordered,
            vec![],
            vec![],
            &HashSet::new(),
            &collapsed,
        );
        assert!(!rows.iter().find(|row| row.key == "account:1").unwrap().open);
        assert!(rows.iter().find(|row| row.key == "account:2").unwrap().open);
    }

    #[test]
    fn folder_filter_matches_standard_mailboxes_by_their_shown_names() {
        // The account's Archive mailbox, and a folder of its own that is
        // also called Archive.
        let mut data = accounts(1, 2);
        data[1].label = "Archive".into();
        data[1].role = MailboxRole::Archive;
        data[2].label = "Archive".into();
        let names = MailboxNames(vec![(MailboxRole::Archive, "归档".into())]);
        let filter = |query| {
            make_filtered_sidebar_rows(data.clone(), vec![], query, &HashSet::new(), &names)
                .into_iter()
                .filter(|row| row.kind == Kind::Folder)
                .map(|row| row.mailbox.folder_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(filter("归档"), [data[1].folder_id]);
        assert_eq!(filter("archive"), [data[1].folder_id, data[2].folder_id]);
    }

    #[test]
    fn folder_filter_is_case_insensitive_and_keeps_account_context() {
        let mut data = accounts(2, 3);
        data[2].label = "Receipts".into();
        data[5].label = "RECEIPTS 2025".into();

        let rows = make_filtered_sidebar_rows(
            data,
            vec![],
            "receipts",
            &HashSet::new(),
            &MailboxNames::default(),
        );
        assert_eq!(
            rows.iter().map(|row| row.kind).collect::<Vec<_>>(),
            vec![Kind::Account, Kind::Folder, Kind::Account, Kind::Folder]
        );
        assert!(
            rows.iter()
                .filter(|row| row.kind == Kind::Account)
                .all(|row| row.open)
        );
        assert!(
            rows.iter()
                .filter(|row| row.kind == Kind::Folder)
                .all(|row| { row.mailbox.depth == 0 && !row.mailbox.has_children })
        );
    }

    #[derive(Debug, PartialEq)]
    enum Event {
        Added(usize, usize),
        Removed(usize, usize),
        Changed(usize),
    }
    struct Observer {
        model: Rc<SidebarModel>,
        events: Rc<RefCell<Vec<Event>>>,
    }
    impl Observer {
        fn record(&self, event: Event) {
            // Notifications must arrive after mutation with no outstanding borrow.
            for i in 0..self.model.row_count() {
                assert!(self.model.row_data(i).is_some());
            }
            self.events.borrow_mut().push(event);
        }
    }
    impl ModelChangeListener for Observer {
        fn row_changed(self: Pin<&Self>, row: usize) {
            self.record(Event::Changed(row));
        }
        fn row_added(self: Pin<&Self>, index: usize, count: usize) {
            self.record(Event::Added(index, count));
        }
        fn row_removed(self: Pin<&Self>, index: usize, count: usize) {
            self.record(Event::Removed(index, count));
        }
        fn reset(self: Pin<&Self>) {
            panic!("sidebar must not reset its model");
        }
    }

    #[test]
    fn refresh_is_silent_and_large_expansion_uses_one_range_notification() {
        let model = Rc::new(SidebarModel::default());
        let events = Rc::new(RefCell::new(Vec::new()));
        let observer = Box::pin(ModelChangeListenerContainer::new(Observer {
            model: model.clone(),
            events: events.clone(),
        }));
        model
            .model_tracker()
            .attach_peer(observer.as_ref().model_peer());
        let closed = vec![
            section(
                Kind::Account,
                "account:1",
                &HashSet::from(["account:1".into()]),
            ),
            row(Kind::Folder, "tail"),
        ];
        model.reconcile(closed.clone());
        events.borrow_mut().clear();
        model.reconcile(closed.clone());
        assert!(events.borrow().is_empty());
        let mut expanded = vec![section(Kind::Account, "account:1", &HashSet::new())];
        expanded.extend((0..10_000).map(|id| row(Kind::Folder, format!("folder:{id}"))));
        expanded.push(row(Kind::Folder, "tail"));
        model.reconcile(expanded.clone());
        assert_eq!(
            *events.borrow(),
            vec![Event::Added(1, 10_000), Event::Changed(0)]
        );
        events.borrow_mut().clear();
        expanded[500].mailbox.count = "99".into();
        model.reconcile(expanded.clone());
        assert_eq!(*events.borrow(), vec![Event::Changed(500)]);
        events.borrow_mut().clear();
        model.reconcile(closed.clone());
        assert_eq!(
            *events.borrow(),
            vec![Event::Removed(1, 10_000), Event::Changed(0)]
        );
        assert_rows_equal(&model.iter().collect::<Vec<_>>(), &closed);
    }

    #[test]
    fn reconciliation_handles_empty_replacement_and_reordering() {
        let model = SidebarModel::default();
        for keys in [
            vec![],
            vec!["a", "b", "c"],
            vec!["c", "a", "b"],
            vec!["x", "y"],
            vec![],
            vec!["tail"],
        ] {
            let rows: Vec<_> = keys.into_iter().map(|key| row(Kind::Folder, key)).collect();
            model.reconcile(rows.clone());
            assert_rows_equal(&model.iter().collect::<Vec<_>>(), &rows);
        }
    }

    #[test]
    fn accordion_transition_keeps_closing_rows_in_order_and_reveals_new_rows() {
        let account = section(Kind::Account, "account:1", &HashSet::new());
        let mut closed_account = account.clone();
        closed_account.open = false;
        let category = section(Kind::CategoriesSection, "categories", &HashSet::new());
        let mut closed_category = category.clone();
        closed_category.open = false;
        let open = vec![
            category.clone(),
            row(Kind::Category, "category:1"),
            account.clone(),
            row(Kind::Folder, "folder:1"),
            row(Kind::Folder, "folder:2"),
            row(Kind::Account, "account:2"),
        ];
        let closed = vec![
            closed_category,
            closed_account,
            row(Kind::Account, "account:2"),
        ];
        assert!(accordion_changed(&open, &closed));
        let closing = transition_rows(open.clone(), closed.clone(), true);
        assert_eq!(
            closing
                .iter()
                .map(|row| row.key.as_str())
                .collect::<Vec<_>>(),
            [
                "categories",
                "category:1",
                "account:1",
                "folder:1",
                "folder:2",
                "account:2"
            ]
        );
        assert!(
            closing
                .iter()
                .filter(|row| !row.show_row)
                .all(|row| { matches!(row.key.as_str(), "category:1" | "folder:1" | "folder:2") })
        );
        assert_eq!(closing.iter().filter(|row| !row.show_row).count(), 3);

        let reopening = transition_rows(closing, open, true);
        assert!(reopening.iter().all(|row| row.show_row && !row.reveal_row));
        let fresh = transition_rows(closed, reopening, true);
        assert!(
            fresh
                .iter()
                .filter(|row| row.reveal_row)
                .all(|row| { matches!(row.key.as_str(), "category:1" | "folder:1" | "folder:2") })
        );
        assert_eq!(fresh.iter().filter(|row| row.reveal_row).count(), 3);

        let mut folder = row(Kind::Folder, "folder:tree");
        folder.mailbox.expanded = true;
        let mut collapsed_folder = folder.clone();
        collapsed_folder.mailbox.expanded = false;
        assert!(accordion_changed(&[folder], &[collapsed_folder]));

        let mut label = row(Kind::AccountLabel, "gmail-label:1:7");
        label.label.expanded = true;
        let mut collapsed_label = label.clone();
        collapsed_label.label.expanded = false;
        assert!(accordion_changed(&[label], &[collapsed_label]));
    }

    #[test]
    fn large_accordion_uses_batched_model_reconciliation() {
        let model = Rc::new(SidebarModel::default());
        let animation = Rc::new(SidebarAnimation::default());
        let mut open = vec![section(Kind::Account, "account:1", &HashSet::new())];
        open.extend((0..1_000).map(|id| row(Kind::Folder, format!("folder:{id}"))));
        animation.reconcile(&model, open, false);
        let closed = vec![section(
            Kind::Account,
            "account:1",
            &HashSet::from(["account:1".into()]),
        )];
        animation.reconcile(&model, closed.clone(), true);
        assert_eq!(model.row_count(), 1);
        assert_rows_equal(&model.iter().collect::<Vec<_>>(), &closed);
    }

    #[test]
    fn large_same_size_replacement_does_not_retain_old_rows() {
        let model = Rc::new(SidebarModel::default());
        let animation = Rc::new(SidebarAnimation::default());
        let mut previous = vec![section(Kind::Account, "account:1", &HashSet::new())];
        previous.extend((0..300).map(|id| row(Kind::Folder, format!("old:{id}"))));
        animation.reconcile(&model, previous, false);
        let mut replacement = vec![section(
            Kind::Account,
            "account:1",
            &HashSet::from(["account:1".into()]),
        )];
        replacement.extend((0..300).map(|id| row(Kind::Folder, format!("new:{id}"))));
        animation.reconcile(&model, replacement.clone(), true);
        assert_rows_equal(&model.iter().collect::<Vec<_>>(), &replacement);
    }

    #[test]
    fn refresh_cancels_closing_rows_and_rapid_reopen_restores_them() {
        let model = Rc::new(SidebarModel::default());
        let animation = Rc::new(SidebarAnimation::default());
        let open = vec![
            section(Kind::CategoriesSection, "categories", &HashSet::new()),
            row(Kind::Important, "important"),
            row(Kind::Other, "other"),
            row(Kind::AccountsHeading, "accounts-heading"),
        ];
        let closed = vec![
            section(
                Kind::CategoriesSection,
                "categories",
                &HashSet::from(["categories".into()]),
            ),
            row(Kind::AccountsHeading, "accounts-heading"),
        ];
        animation.reconcile(&model, open.clone(), false);
        animation.reconcile(&model, closed.clone(), true);
        assert_eq!(model.iter().filter(|row| !row.show_row).count(), 2);
        animation.reconcile(&model, open.clone(), true);
        assert_rows_equal(&model.iter().collect::<Vec<_>>(), &open);

        animation.reconcile(&model, closed, true);
        let filtered = vec![row(Kind::Account, "account:1")];
        animation.reconcile(&model, filtered.clone(), false);
        assert_rows_equal(&model.iter().collect::<Vec<_>>(), &filtered);
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};

    struct Headless(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
        fn duration_since_start(&self) -> Duration {
            self.1.get()
        }
    }

    /// The visible button or checkbox named `label`.
    fn find_control(app: &AppWindow, label: &str) -> Option<i_slint_core::item_tree::ItemRc> {
        use i_slint_core::accessibility::AccessibleStringProperty;
        use i_slint_core::item_tree::ItemRc;
        use i_slint_core::items::AccessibleRole;
        use i_slint_core::window::WindowInner;
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                if item.is_visible()
                    && matches!(
                        item.accessible_role(),
                        AccessibleRole::Button | AccessibleRole::Checkbox
                    )
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some(label)
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
    }

    /// Bounds of the visible control in window coordinates.
    fn control_bounds(app: &AppWindow, label: &str) -> [f32; 4] {
        let item =
            find_control(app, label).unwrap_or_else(|| panic!("no control labelled {label:?}"));
        let geometry = item.geometry();
        let origin = item.map_to_window(geometry.origin);
        [origin.x, origin.y, geometry.width(), geometry.height()]
    }

    fn control_centre(app: &AppWindow, label: &str) -> (f32, f32) {
        let [x, y, width, height] = control_bounds(app, label);
        (x + width / 2., y + height / 2.)
    }

    #[test]
    fn workspace_sidebars_survive_scrolling_and_layout_recreation() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless(window.clone(), clock.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![
            AccountRow {
                id: 1,
                ..Default::default()
            },
            AccountRow {
                id: 2,
                ..Default::default()
            },
        ])));
        app.window().set_size(slint::PhysicalSize::new(1320, 800));
        let mut mailboxes = vec![MailboxRow {
            account_id: 1,
            label: "Large account".into(),
            is_account: true,
            ..Default::default()
        }];
        mailboxes.extend((0..1_000).map(|id| MailboxRow {
            account_id: 1,
            folder_id: id,
            scope: format!("Folder:{id}").into(),
            label: format!("Folder {id}").into(),
            expanded: true,
            ..Default::default()
        }));
        mailboxes.push(MailboxRow {
            account_id: 2,
            label: "Second account".into(),
            is_account: true,
            ..Default::default()
        });
        let collapsed = Rc::new(RefCell::new(HashSet::from([
            "categories".into(),
            "global-labels".into(),
        ])));
        let model = Rc::new(SidebarModel::default());
        let animation = Rc::new(SidebarAnimation::default());
        animation.reconcile(
            &model,
            make_sidebar_rows(
                &profile(2),
                mailboxes.clone(),
                vec![],
                vec![],
                &HashSet::new(),
                &collapsed.borrow(),
            ),
            false,
        );
        app.set_sidebar_rows(model.clone().into());
        let model_for_click = model.clone();
        let animation_for_click = animation.clone();
        let collapsed_for_click = collapsed.clone();
        let motion_for_click = app.as_weak();
        app.on_toggle_sidebar_section(move |key, open| {
            if open {
                collapsed_for_click.borrow_mut().remove(key.as_str());
            } else {
                collapsed_for_click.borrow_mut().insert(key.to_string());
            }
            let animate = motion_for_click
                .upgrade()
                .is_some_and(|app| app.global::<MotionSettings>().get_movement());
            animation_for_click.reconcile(
                &model_for_click,
                make_sidebar_rows(
                    &profile(2),
                    mailboxes.clone(),
                    vec![],
                    vec![],
                    &HashSet::new(),
                    &collapsed_for_click.borrow(),
                ),
                animate,
            );
        });
        app.show().unwrap();
        let draw_after = |elapsed: Duration| {
            clock.set(clock.get() + elapsed);
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let mut frame = Vec::new();
            window.draw_if_needed(|renderer| {
                let size = window.size();
                let mut pixels =
                    vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
                renderer.render(&mut pixels, size.width as usize);
                if let Some(directory) = std::env::var_os("FLECTAR_SIDEBAR_TEST_SCREENSHOTS") {
                    let directory = PathBuf::from(directory);
                    std::fs::create_dir_all(&directory).unwrap();
                    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                    image::save_buffer(
                        directory.join(format!("frame-{:05}.png", clock.get().as_millis())),
                        &bytes,
                        size.width,
                        size.height,
                        image::ColorType::Rgb8,
                    )
                    .unwrap();
                }
                frame = pixels;
            });
            frame
        };
        let draw = || {
            draw_after(Duration::from_secs(1));
        };
        let dispatch_click = |x, y| {
            let position = slint::LogicalPosition::new(x, y);
            app.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            app.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        let click = |x, y| {
            dispatch_click(x, y);
            draw();
        };
        let closed_frame = draw_after(Duration::from_secs(1));
        assert!(model.row_count() > 1_000);
        let categories = control_centre(&app, "Categories");
        dispatch_click(categories.0, categories.1);
        assert!(!collapsed.borrow().contains("categories"));
        assert!(
            model
                .iter()
                .any(|row| row.kind == SidebarRowKind::Important && row.reveal_row)
        );
        draw_after(Duration::from_millis(16));
        let opening_frame = draw_after(Duration::from_millis(100));
        let opened_frame = draw_after(Duration::from_millis(250));
        let sidebar_region = |pixels: &[slint::Rgb8Pixel]| {
            pixels
                .chunks(1320)
                .skip(180)
                .take(130)
                .flat_map(|line| line[..250].iter().map(|pixel| (pixel.r, pixel.g, pixel.b)))
                .collect::<Vec<_>>()
        };
        assert_ne!(
            sidebar_region(&opening_frame),
            sidebar_region(&closed_frame)
        );
        assert_ne!(
            sidebar_region(&opening_frame),
            sidebar_region(&opened_frame)
        );
        dispatch_click(categories.0, categories.1);
        assert!(collapsed.borrow().contains("categories"));
        assert!(
            model
                .iter()
                .any(|row| row.kind == SidebarRowKind::Important && !row.show_row)
        );
        let closing_frame = draw_after(Duration::from_millis(100));
        assert_ne!(
            sidebar_region(&closing_frame),
            sidebar_region(&closed_frame)
        );
        assert_ne!(
            sidebar_region(&closing_frame),
            sidebar_region(&opened_frame)
        );
        draw();
        app.global::<MotionSettings>().set_enabled(false);
        dispatch_click(categories.0, categories.1);
        assert!(!collapsed.borrow().contains("categories"));
        assert!(model.iter().all(|row| !row.reveal_row));
        dispatch_click(categories.0, categories.1);
        assert!(collapsed.borrow().contains("categories"));
        assert!(model.iter().all(|row| row.show_row));
        app.global::<MotionSettings>().set_enabled(true);
        draw();
        let account = control_centre(&app, "Large account");
        click(account.0, account.1);
        assert!(collapsed.borrow().contains("account:1"));
        assert!(model.row_count() < 10);
        // Hiding/showing the whole sidebar and switching desktop layouts
        // destroys delegates, but must retain the same account expansion state.
        app.set_mail_sidebar_collapsed(true);
        draw();
        app.set_mail_sidebar_collapsed(false);
        app.set_workspace_layout("minimal".into());
        draw();
        app.set_workspace_layout("default".into());
        draw();
        assert!(collapsed.borrow().contains("account:1"));
        let account = control_centre(&app, "Large account");
        click(account.0, account.1);
        assert!(!collapsed.borrow().contains("account:1"));
        assert!(model.row_count() > 1_000);
        // Virtualized rows are recreated after scrolling in both directions.
        // Variable-height ListView estimates can change while scrolling. Use
        // a delta larger than the whole tree when returning to the top.
        for delta_y in [-10_000., 1_000_000.] {
            app.window().dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(140., 500.),
                delta_x: 0.,
                delta_y,
            });
            draw();
        }
        let categories = control_centre(&app, "Categories");
        click(categories.0, categories.1);
        assert!(!collapsed.borrow().contains("categories"));
        app.window().set_size(slint::PhysicalSize::new(390, 844));
        draw();
        click(31., 29.); // Open the compact folder drawer.
        let categories = control_centre(&app, "Categories");
        click(categories.0, categories.1);
        assert!(collapsed.borrow().contains("categories"));
        let target = app.global::<LayoutMetrics>().get_touch_target();
        let [x, y, width, height] = control_bounds(&app, "Collapse all accounts");
        let [add_x, _, add_width, add_height] = control_bounds(&app, "Add account");
        assert!(width >= target && height >= target);
        assert!(add_width >= target && add_height >= target);
        assert!(x + width <= add_x);
        // A clipped heading can report the right size but lose the tap.
        let toggled = Rc::new(Cell::new(false));
        let clicked = toggled.clone();
        app.on_toggle_all_accounts(move || clicked.set(true));
        click(x + 1., y + 1.);
        assert!(toggled.get());
        click(340., 200.); // Close the drawer through its backdrop.
        click(31., 29.);
        let account = control_centre(&app, "Large account");
        click(account.0, account.1);
        assert!(collapsed.borrow().contains("account:1"));
        // Contacts uses the same retained update machinery and shared row controls.
        app.window().set_size(slint::PhysicalSize::new(1320, 800));
        app.set_active_view("contacts".into());
        app.set_connected_accounts(ModelRc::new(VecModel::from(
            (1..=750)
                .map(|id| AccountRow {
                    id,
                    name: format!("Account {id}").into(),
                    email: format!("account{id}@example.com").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )));
        let contacts = Rc::new(RefCell::new(contacts::ContactDirectoryState::new(
            vec![],
            false,
        )));
        app.set_contact_sidebar_rows(contacts.borrow().sidebar_rows.clone().into());
        contacts::apply_contact_rows(&app, &contacts);
        let contacts_for_click = contacts.clone();
        let weak = app.as_weak();
        app.on_toggle_contact_section(move |key, open| {
            if open {
                contacts_for_click
                    .borrow_mut()
                    .collapsed_sections
                    .remove(key.as_str());
            } else {
                contacts_for_click
                    .borrow_mut()
                    .collapsed_sections
                    .insert(key.to_string());
            }
            contacts::refresh_contact_sidebar(&weak.unwrap(), &contacts_for_click);
        });
        let selected_scope = Rc::new(RefCell::new(String::new()));
        let selected_for_click = selected_scope.clone();
        app.on_select_contact_scope(move |scope| {
            *selected_for_click.borrow_mut() = scope.to_string()
        });
        draw();
        let favorites = control_centre(&app, "Favorites");
        click(favorites.0, favorites.1);
        assert_eq!(*selected_scope.borrow(), "Favorites");
        let account = control_centre(&app, "Account 1");
        click(account.0, account.1);
        assert!(contacts.borrow().collapsed_sections.contains("account:1"));
        for delta_y in [-10_000., 1_000_000.] {
            app.window().dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(140., 500.),
                delta_x: 0.,
                delta_y,
            });
            draw();
        }
        app.set_contacts_sidebar_collapsed(true);
        draw();
        app.set_contacts_sidebar_collapsed(false);
        draw();
        assert!(contacts.borrow().collapsed_sections.contains("account:1"));
        let account = control_centre(&app, "Account 1");
        click(account.0, account.1);
        assert!(!contacts.borrow().collapsed_sections.contains("account:1"));

        // Calendar source toggles survive recycling and unrelated date changes.
        let today = chrono::NaiveDate::from_ymd_opt(2026, 9, 8).unwrap();
        let mut calendar = calendar::LocalCalendarState::new(today);
        calendar.sources = (1..=750)
            .map(|id| calendar::LocalCalendarSource {
                id,
                account_id: 1,
                provider: "generic",
                name: format!("Calendar {id}"),
                color: String::new(),
                color_here: false,
                read_only: false,
                enabled: true,
                is_default: id == 1,
                last_synced_at: None,
                connection_id: 1,
                owner: None,
                plain_events_only: false,
                shared_in: false,
                others: false,
            })
            .collect();
        let calendar = Rc::new(RefCell::new(calendar));
        app.set_calendar_sources(calendar.borrow().source_rows.clone().into());
        app.set_calendar_sidebar_sources(calendar.borrow().sidebar_rows.clone().into());
        calendar::apply_calendar(&app, &calendar.borrow(), today);
        app.set_active_view("calendar".into());
        let calendar_for_click = calendar.clone();
        let weak = app.as_weak();
        app.on_calendar_set_source_enabled(move |id, enabled| {
            let mut state = calendar_for_click.borrow_mut();
            state
                .sources
                .iter_mut()
                .find(|source| source.id == i64::from(id))
                .unwrap()
                .enabled = enabled;
            calendar::apply_calendar(&weak.unwrap(), &state, today);
        });
        draw();
        let toggle = control_centre(&app, "Hide Calendar 1");
        click(toggle.0, toggle.1);
        assert!(!calendar.borrow().sources[0].enabled);
        for delta_y in [-10_000., 1_000_000.] {
            app.window().dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(140., 500.),
                delta_x: 0.,
                delta_y,
            });
            draw();
        }
        calendar.borrow_mut().selected_date += chrono::Duration::days(1);
        calendar::apply_calendar(&app, &calendar.borrow(), today);
        app.set_calendar_sidebar_collapsed(true);
        draw();
        app.set_calendar_sidebar_collapsed(false);
        draw();
        app.set_active_view("contacts".into());
        draw();
        app.set_active_view("calendar".into());
        draw();
        assert!(!calendar.borrow().source_rows.row_data(0).unwrap().enabled);
        let toggle = control_centre(&app, "Show Calendar 1");
        click(toggle.0, toggle.1);
        assert!(calendar.borrow().sources[0].enabled);

        // A Google account's "Other calendars" closes and opens again.
        {
            let mut calendar = calendar.borrow_mut();
            calendar.sources.truncate(2);
            calendar.sources[0].provider = "gmail";
            calendar.sources[1].provider = "gmail";
            calendar.sources[1].others = true;
            calendar::apply_calendar(&app, &calendar, today);
        }
        let data = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        crate::sidebar_state::install(data.path(), runtime.handle());
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let inbox = RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), data.path().join("warm.json")),
        ));
        let calendar_for_lists = calendar.clone();
        let weak = app.as_weak();
        app.on_toggle_sidebar_section(move |key, open| {
            let mut inbox = inbox.borrow_mut();
            if open {
                inbox.collapsed_sidebar_sections.remove(key.as_str());
            } else {
                inbox.collapsed_sidebar_sections.insert(key.to_string());
            }
            crate::sidebar_state::changed(&inbox);
            calendar::apply_calendar(&weak.unwrap(), &calendar_for_lists.borrow(), today);
        });
        draw();
        control_centre(&app, "My calendars");
        let others = control_centre(&app, "Other calendars");
        click(others.0, others.1);
        for gone in ["Hide Calendar 2", "View details for Calendar 2"] {
            assert!(find_control(&app, gone).is_none(), "{gone}");
        }
        control_centre(&app, "Hide Calendar 1");
        assert!(calendar.borrow().sources[1].enabled, "closing hides no events");
        let others = control_centre(&app, "Other calendars");
        click(others.0, others.1);
        control_centre(&app, "Hide Calendar 2");
        control_centre(&app, "View details for Calendar 2");
        app.hide().unwrap();
    }
}
