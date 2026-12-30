//! A second view of a profile's visible folders (#262). Keep the original
//! folders for all actions, and only combine their lists and unread counts.

use super::*;
use flectar_mail_core::models::folder_name_key;

struct Branch<'a> {
    // The lowest folder id keeps tabs and expansion stable through reordering.
    anchor: &'a MailboxEntry,
    depth: usize,
    sources: Vec<(i64, i64)>,
    unread: usize,
    children: Vec<usize>,
}

/// Mailbox entries are already in parent-first order. Match children of
/// the same branch by their leaf names, never by splitting a path on
/// a separator that can be a valid character on another server. A standard
/// mailbox only provides a parent, since its mail has a unified view already.
fn branches<'a>(
    mailboxes: &'a [MailboxEntry],
    profile: Option<&[i64]>,
    local: Option<i64>,
) -> Vec<Branch<'a>> {
    let Some(profile) = profile else {
        return Vec::new();
    };
    let accounts = profile
        .iter()
        .copied()
        .filter(|id| Some(*id) != local)
        .collect::<HashSet<_>>();
    // A profile may still name an account that has just been removed.
    let mut present = mailboxes
        .iter()
        .map(|m| m.account_id)
        .filter(|id| accounts.contains(id));
    let Some(first) = present.next() else {
        return Vec::new();
    };
    if !present.any(|id| id != first) {
        return Vec::new();
    }
    let visible = || {
        mailboxes.iter().filter(|m| {
            m.folder_id >= 0
                && accounts.contains(&m.account_id)
                && (!m.is_standard || m.has_children)
        })
    };
    // Some accounts put every personal folder below Inbox (RFC 2342,
    // section 5). Remove that extra level only in the combined view.
    let inbox = |m: &MailboxEntry| {
        m.is_standard
            && m.scope
                .is_some_and(|s| s.mailbox_role() == MailboxRole::Inbox)
    };
    // The sidebar brings standard mailboxes to the top even when the
    // server keeps them under Inbox, for example INBOX.Archive.2025.
    let beside = visible()
        .filter(|m| m.parent_folder_id < 0 && !m.is_standard)
        .map(|m| m.account_id)
        .collect::<HashSet<_>>();
    let prefixes = visible()
        .filter(|m| inbox(m) && !beside.contains(&m.account_id))
        .map(|m| m.folder_id)
        .collect::<HashSet<_>>();
    let mut level = Vec::<(Option<usize>, &MailboxEntry)>::new();
    let mut children = HashMap::<_, Vec<_>>::new();
    for m in visible() {
        if prefixes.contains(&m.folder_id) {
            continue;
        }
        if m.parent_folder_id < 0 || prefixes.contains(&m.parent_folder_id) {
            level.push((None, m));
        } else {
            children
                .entry((m.account_id, m.parent_folder_id))
                .or_default()
                .push(m);
        }
    }

    // Work a level at a time. Only after matching the parents can we tell
    // which siblings need an exact spelling across all the accounts.
    let mut branches = Vec::<Branch>::new();
    let mut depth = 0;
    while !level.is_empty() {
        let named = std::mem::take(&mut level)
            .into_iter()
            .map(|(parent, m)| (parent, m, folder_name_key(&m.label)))
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        let mut exact = HashSet::new();
        let mut copies = HashMap::new();
        for &(parent, m, ref folded) in &named {
            let group = (parent, m.is_standard, folded);
            if !seen.insert((m.account_id, group)) {
                exact.insert(group);
            }
            *copies
                .entry((m.account_id, parent, m.is_standard, &m.label))
                .or_insert(0) += 1;
        }
        let mut names = HashMap::new();
        for &(parent, m, ref folded) in &named {
            // Neither identical sibling nor its descendants can be given
            // an unambiguous counterpart.
            if copies[&(m.account_id, parent, m.is_standard, &m.label)] != 1 {
                continue;
            }
            let name = if exact.contains(&(parent, m.is_standard, folded)) {
                &m.label
            } else {
                folded
            };
            let index = *names
                .entry((parent, m.is_standard, name))
                .or_insert_with(|| {
                    let index = branches.len();
                    if let Some(parent) = parent {
                        branches[parent].children.push(index);
                    }
                    branches.push(Branch {
                        anchor: m,
                        depth,
                        sources: Vec::new(),
                        unread: 0,
                        children: Vec::new(),
                    });
                    index
                });
            if let Some(next) = children.remove(&(m.account_id, m.folder_id)) {
                level.extend(next.into_iter().map(|child| (Some(index), child)));
            }
            let branch = &mut branches[index];
            if m.folder_id < branch.anchor.folder_id {
                branch.anchor = m;
            }
            if !m.is_standard && m.is_selectable {
                branch.sources.push((m.account_id, m.folder_id));
                branch.unread += m.count as usize;
            }
        }
        depth += 1;
    }
    branches
}

/// Re-resolve every read against the folders still visible in this profile.
/// A stale or forged key cannot turn an empty list into a search of all mail.
pub(super) fn sources(
    mailboxes: &[MailboxEntry],
    profile: Option<&[i64]>,
    local: Option<i64>,
    id: i64,
) -> Vec<(i64, i64)> {
    branches(mailboxes, profile, local)
        .into_iter()
        .find(|b| b.anchor.folder_id == id)
        .map_or_else(Vec::new, |b| b.sources)
}

// A drag or a whole-list action looks up the source of each selected row.
// Build the index only once, and discard it with the profile or its mailboxes.
pub(super) type Sources = std::cell::OnceCell<HashMap<i64, Vec<(i64, i64)>>>;

pub(super) fn shown(state: &InboxState, id: i64) -> &[(i64, i64)] {
    let index = state.profile_folders.get_or_init(|| {
        branches(
            &state.mailboxes,
            state.profile_accounts.as_deref(),
            state.local_mail.map(|local| local.account_id),
        )
        .into_iter()
        .map(|b| (b.anchor.folder_id, b.sources))
        .collect()
    });
    index.get(&id).map_or(&[], Vec::as_slice)
}

fn key(id: i64) -> String {
    format!("profile-folder:{id}")
}

pub(super) fn available(state: &InboxState, id: i64) -> bool {
    !shown(state, id).is_empty()
}

pub(super) fn source(state: &InboxState, id: i64, account: i64) -> Option<i64> {
    shown(state, id)
        .iter()
        .copied()
        .find(|&(owner, _)| owner == account)
        .map(|(_, folder)| folder)
}

pub(super) fn place(rows: &mut Vec<SidebarRow>, state: &InboxState) {
    let tree = branches(
        &state.mailboxes,
        state.profile_accounts.as_deref(),
        state.local_mail.map(|local| local.account_id),
    );
    // Keep an open tab usable even when the sidebar would only duplicate
    // individual accounts. Only the section itself needs a shared row.
    if !tree.iter().any(|b| b.sources.len() > 1) {
        return;
    }
    let query = folder_name_key(state.folder_filter.trim());
    let filtering = !query.is_empty();
    // Keep the ancestors of matches, including two equally named leaves
    // below different parents. Searching temporarily unfolds the tree.
    let mut keep = vec![false; tree.len()];
    let mut totals = vec![0usize; tree.len()];
    for (i, branch) in tree.iter().enumerate().rev() {
        totals[i] = branch.children.iter().fold(branch.unread, |sum, &child| {
            sum.saturating_add(totals[child])
        });
        keep[i] = (!branch.sources.is_empty()
            && (!filtering || folder_name_key(&branch.anchor.label).contains(&query)))
            || branch.children.iter().any(|&child| keep[child]);
    }
    let push = |pending: &mut Vec<usize>, indexes: &[usize]| {
        let start = pending.len();
        pending.extend(indexes.iter().copied().filter(|&i| keep[i]));
        pending[start..].sort_by_cached_key(|&i| {
            let m = tree[i].anchor;
            std::cmp::Reverse((folder_name_key(&m.label), &m.label, m.folder_id))
        });
    };
    let roots = tree
        .iter()
        .enumerate()
        .filter_map(|(i, b)| (b.depth == 0).then_some(i))
        .collect::<Vec<_>>();
    let mut pending = Vec::new();
    push(&mut pending, &roots);
    if pending.is_empty() {
        return;
    }
    let section = "profile-folders";
    let open = filtering || !state.collapsed_sidebar_sections.contains(section);
    let mut added = vec![SidebarRow {
        key: section.into(),
        kind: SidebarRowKind::ProfileFoldersSection,
        show_row: true,
        open,
        ..Default::default()
    }];
    if !open {
        pending.clear();
    }
    while let Some(index) = pending.pop() {
        let branch = &tree[index];
        let m = branch.anchor;
        let key = key(m.folder_id);
        let expanded = filtering || state.expanded_profile_folders.contains(&m.folder_id);
        let has_children = branch.children.iter().any(|&child| keep[child]);
        if expanded && has_children {
            push(&mut pending, &branch.children);
        }
        added.push(SidebarRow {
            key: key.into(),
            kind: SidebarRowKind::ProfileFolder,
            show_row: true,
            mailbox: MailboxRow {
                account_id: -1,
                folder_id: -1,
                parent_folder_id: -1,
                scope: Scope::ProfileFolder(m.folder_id).to_string().into(),
                label: m.label.as_str().into(),
                role: m.scope.map_or(MailboxRole::None, Scope::mailbox_role),
                depth: i32::try_from(branch.depth).unwrap_or_default(),
                refused: branch
                    .sources
                    .iter()
                    .any(|(_, id)| state.folder_refusals.contains_key(id)),
                count: sidebar_badge_text(if expanded {
                    branch.unread
                } else {
                    totals[index]
                })
                .into(),
                is_selectable: !branch.sources.is_empty(),
                no_marking: true,
                expanded,
                has_children,
                ..Default::default()
            },
            ..Default::default()
        });
    }
    let at = rows
        .iter()
        .position(|row| {
            matches!(
                row.kind,
                SidebarRowKind::AccountsHeading | SidebarRowKind::Account
            )
        })
        .unwrap_or(rows.len());
    rows.splice(at..at, added);
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::mail::ArchiveList;
    use crate::reader_window_tests::{inbox, write};

    fn folder(id: i64, account: i64, parent: i64, label: &str) -> MailboxEntry {
        let mut item = crate::mail_drop_tests::mailbox(Scope::Folder(id), id, label);
        item.account_id = account;
        item.parent_folder_id = parent;
        item
    }

    #[test]
    fn unrelated_folders_do_not_repeat_in_the_sidebar_but_an_open_tab_still_works() {
        let (_alive, mut state) = crate::mail_drop_tests::inbox();
        state.profile_accounts = Some(vec![1, 2]);
        state.set_mailboxes(vec![folder(1, 1, -1, "Work"), folder(2, 2, -1, "Home")]);
        let mut rows = Vec::new();
        place(&mut rows, &state);
        assert!(rows.is_empty());
        assert_eq!(shown(&state, 1), [(1, 1)]);
    }

    #[test]
    fn a_profile_compares_normalized_names_except_for_ambiguous_siblings() {
        let mut entries = vec![
            folder(1, 1, -1, "Work"),
            folder(2, 1, 1, "Été"),
            folder(3, 2, -1, "WORK"),
            folder(4, 2, 3, "e\u{301}te\u{301}"),
            folder(5, 2, 3, "Été "),
        ];
        let resolve = |entries: &[MailboxEntry], id| sources(entries, Some(&[1, 2]), None, id);
        assert_eq!(resolve(&entries, 1), [(1, 1), (2, 3)]);
        assert_eq!(resolve(&entries, 2), [(1, 2), (2, 4)]);
        assert_eq!(resolve(&entries, 5), [(2, 5)]);
        entries.push(folder(6, 2, 3, "Été"));
        assert_eq!(resolve(&entries, 2), [(1, 2), (2, 6)]);
        assert_eq!(resolve(&entries, 4), [(2, 4)]);
        entries.push(folder(7, 2, -1, "work"));
        assert_eq!(resolve(&entries, 1), [(1, 1)]);
        assert_eq!(resolve(&entries, 2), [(1, 2)]);
    }

    #[test]
    fn inbox_is_a_prefix_only_when_all_personal_folders_are_inside_it() {
        let mut inbox = crate::mail_drop_tests::mailbox(
            Scope::Account {
                account_id: 1,
                mailbox: StandardMailbox::Inbox,
            },
            1,
            "Inbox",
        );
        inbox.has_children = true;
        let mut entries = vec![
            inbox,
            folder(2, 1, 1, "Work"),
            folder(3, 1, 2, "Receipts"),
            folder(4, 2, -1, "Work"),
            folder(5, 2, 4, "Receipts"),
        ];
        let tree = branches(&entries, Some(&[1, 2]), None);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].depth, 0);
        assert_eq!(tree[0].sources, [(1, 2), (2, 4)]);
        assert_eq!(tree[1].depth, 1);
        assert_eq!(tree[1].sources, [(1, 3), (2, 5)]);

        let mut archive = crate::mail_drop_tests::mailbox(
            Scope::Account {
                account_id: 1,
                mailbox: StandardMailbox::Archive,
            },
            7,
            "Archive",
        );
        archive.has_children = true;
        entries.extend([archive, folder(8, 1, 7, "2025")]);
        let tree = branches(&entries, Some(&[1, 2]), None);
        assert_eq!(tree[0].sources, [(1, 2), (2, 4)]);
        let archive = tree.iter().find(|row| row.anchor.folder_id == 7).unwrap();
        let year = &tree[archive.children[0]];
        assert_eq!(year.depth, 1);
        assert_eq!(year.sources, [(1, 8)]);

        entries.push(folder(6, 1, -1, "Home"));
        assert_eq!(sources(&entries, Some(&[1, 2]), None, 2), [(1, 2)]);
        assert_eq!(sources(&entries, Some(&[1, 2]), None, 5), [(2, 5)]);
    }

    #[test]
    fn containers_keep_their_children_and_ambiguous_names_stay_under_the_account() {
        let mut container = folder(1, 1, -1, "Projects");
        container.is_selectable = false;
        container.has_children = true;
        let mut entries = vec![
            folder(4, 2, -1, "Projects"),
            folder(5, 2, 4, "Design"),
            container,
            folder(2, 1, 1, "Design"),
        ];
        let resolve = |entries: &[MailboxEntry], id| sources(entries, Some(&[1, 2]), None, id);
        assert_eq!(resolve(&entries, 1), [(2, 4)]);
        assert_eq!(resolve(&entries, 2), [(2, 5), (1, 2)]);
        entries.push(folder(3, 1, 1, "Design"));
        assert_eq!(resolve(&entries, 5), [(2, 5)]);
        assert!(resolve(&entries, 2).is_empty());
        assert!(resolve(&entries, 3).is_empty());
    }

    #[test]
    fn one_list_keeps_each_rows_folder_and_only_shows_the_active_profile() {
        let inbox = inbox();
        write(
            &inbox,
            "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
              SELECT 2,'team@example.test',provider,auth_kind,'team',incoming_host,incoming_port,smtp_host,smtp_port,0,mail_protocol,settings_json FROM accounts WHERE id=1;
             INSERT INTO folders (id,account_id,path,role) VALUES (2,2,'INBOX','inbox');
             INSERT INTO folders (id,account_id,path,delimiter) VALUES
              (3,1,'Work','/'), (4,2,'Work','.'), (5,1,'Work/Receipts','/'),
              (6,2,'Work.Receipts','.'), (7,2,'Home','.'), (8,2,'Home.Receipts','.'),
              (9,2,'work','.'), (10,2,'Work/Receipts','.'), (11,1,'Work/ Receipts','/');
             UPDATE messages SET folder_id=5 WHERE id=1;
             INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count,unread_count)
              VALUES (3,2,'Tickets',3,1,1),(4,2,'Groceries',4,1,1);
             INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
              VALUES (3,2,3,6,1,'Tickets','office@example.test',3,0,'cached'),
                     (4,2,4,8,2,'Groceries','shop@example.test',4,0,'cached');",
        );
        let core = &inbox.core;
        let scope = Scope::ProfileFolder(5);
        let read = |scope| {
            inbox
                .runtime
                .block_on(core.load_page(scope, "", None, 20, true))
                .unwrap()
        };
        core.set_profile_accounts(Some(vec![1, 2]));
        let page = read(scope);
        let actions = page
            .messages
            .iter()
            .map(|message| (message.account_id, message.archive_list))
            .collect::<Vec<_>>();
        assert_eq!(
            actions,
            [(2, ArchiveList::Folder(6)), (1, ArchiveList::Folder(5))]
        );
        assert!(inbox.runtime.block_on(core.mark_all_read(scope)).is_err());
        let shown = |id| sources(&page.mailboxes, Some(&[1, 2]), None, id);
        assert_eq!(shown(3), [(1, 3), (2, 4)]);
        assert_eq!(shown(5), [(1, 5), (2, 6)]);
        assert_eq!(shown(8), [(2, 8)]);
        assert_eq!(shown(9), [(2, 9)]);
        assert_eq!(shown(10), [(2, 10)]);
        assert_eq!(shown(11), [(1, 11)]);
        assert!(shown(1).is_empty());
        assert!(sources(&page.mailboxes, Some(&[1, 2]), Some(2), 5).is_empty());
        let startup = || {
            inbox
                .runtime
                .block_on(core.load_startup_page(scope, 20))
                .unwrap()
                .1
        };
        assert_eq!(startup(), scope);
        let mut state = inbox.state.borrow_mut();
        state.profile_accounts = Some(vec![1, 2]);
        state.set_mailboxes(page.mailboxes);
        assert!(state.shows_scope(scope));
        assert_eq!(listed_folder(&state, 2, Some(scope)), Some(6));
        let move_to = |state: &InboxState, target, folder| {
            resolve_mail_move(state, &page.messages[0], Some(scope), target, 2, folder)
        };
        assert!(move_to(&state, Scope::Folder(6), 6).is_err());
        assert!(move_to(&state, Scope::ProfileFolder(8), -1).is_err());
        assert!(matches!(
            move_to(&state, Scope::Folder(8), 8),
            Ok((
                _,
                MailDropDestination::Folder {
                    id: 8,
                    from: Some(6)
                }
            ))
        ));
        let rows = |state: &InboxState| {
            let mut rows = Vec::new();
            place(&mut rows, state);
            rows
        };
        let first = rows(&state);
        assert!(
            first
                .iter()
                .any(|row| row.key == "profile-folder:3" && !row.mailbox.expanded)
        );
        assert!(!first.iter().any(|row| row.key == "profile-folder:5"));
        state.expanded_profile_folders.insert(3);
        state.folder_refusals.insert(6, "Server refused".into());
        let open = rows(&state);
        assert_eq!(open[0].kind, SidebarRowKind::ProfileFoldersSection);
        let receipts = open
            .iter()
            .find(|row| row.key == "profile-folder:5")
            .unwrap();
        assert_eq!(receipts.mailbox.depth, 1);
        assert!(receipts.mailbox.refused);
        assert_eq!(receipts.mailbox.count, "2");
        assert_eq!(receipts.mailbox.scope, scope.to_string().as_str());
        assert_eq!(receipts.mailbox.folder_id, -1);
        let step = |key: &str, action: &str| {
            sidebar_navigation::target(
                ModelRc::new(slint::VecModel::from(open.clone())),
                key.into(),
                action.into(),
                1,
                scope.to_string().into(),
                -1,
            )
        };
        // The leading space sorts before the matching Receipts folders.
        assert_eq!(step("profile-folder:3", "in").key, "profile-folder:11");
        assert_eq!(
            step("profile-folder:11", "next").scope,
            receipts.mailbox.scope
        );
        assert_eq!(step("profile-folder:5", "out").key, "profile-folder:3");
        state.expanded_profile_folders.remove(&3);
        let closed = rows(&state);
        assert!(!closed.iter().any(|row| row.key == receipts.key));
        assert_eq!(
            closed
                .iter()
                .find(|row| row.key == "profile-folder:3")
                .unwrap()
                .mailbox
                .count,
            "2"
        );
        state.folder_filter = "receipts".into();
        assert!(rows(&state).iter().any(|row| row.key == receipts.key));
        assert!(!rows(&state).iter().any(|row| row.key == "profile-folder:9"));
        // Hiding the parent in one account removes only that account's mail.
        inbox
            .runtime
            .block_on(core.set_folder_hidden(4, true))
            .unwrap();
        let refreshed = read(scope);
        assert_eq!(refreshed.messages.len(), 1);
        assert_eq!(refreshed.messages[0].account_id, 1);
        let mut replacement = state.mailboxes.clone();
        state.set_mailboxes(refreshed.mailboxes);
        assert_eq!(listed_folder(&state, 2, Some(scope)), None);
        assert!(move_to(&state, Scope::Folder(8), 8).is_err());
        let changed = replacement
            .iter_mut()
            .find(|row| row.folder_id == 6)
            .unwrap();
        changed.folder_id = 12;
        changed.scope = Some(Scope::Folder(12));
        state.set_mailboxes(replacement);
        assert_eq!(listed_folder(&state, 2, Some(scope)), Some(12));
        assert!(move_to(&state, Scope::Folder(8), 8).is_err());
        for profile in [None, Some(vec![1]), Some(vec![2])] {
            state.profile_accounts = profile.clone();
            state.profile_folders.take();
            core.set_profile_accounts(profile);
            assert!(rows(&state).is_empty());
            assert!(!state.shows_scope(scope));
            assert_ne!(startup(), scope);
            assert!(read(scope).messages.is_empty());
        }
    }
}
