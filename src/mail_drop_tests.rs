//! Drag-and-drop destinations resolved from typed sidebar scopes.
use super::*;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

pub(super) fn mailbox(scope: Scope, folder_id: i64, label: &str) -> MailboxEntry {
    MailboxEntry {
        account_id: 1,
        folder_id,
        parent_folder_id: -1,
        depth: 0,
        has_children: false,
        is_standard: matches!(scope, Scope::Account { .. }),
        is_selectable: true,
        can_create_children: false,
        can_rename: false,
        can_delete: false,
        can_hide: false,
        label: label.into(),
        scope: Some(scope),
        context: "Person".into(),
        detail: String::new(),
        avatar: String::new(),
        is_account: false,
        spam_trash_overlap: 0,
        count: 0,
        mail_rights: Default::default(),
    }
}

fn account(mailbox: StandardMailbox) -> Scope {
    Scope::Account {
        account_id: 1,
        mailbox,
    }
}

/// The Inbox of an account with a message in it, after what must outlive it.
pub(super) fn inbox() -> (
    (tempfile::TempDir, tokio::runtime::Runtime, AppWindow),
    InboxState,
) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let core = runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(dir.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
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
    state.core = Some(core);
    state.using_core = true;
    state.mailboxes = vec![
        mailbox(account(StandardMailbox::Inbox), 10, "Inbox"),
        mailbox(account(StandardMailbox::Trash), 11, "Trash"),
        mailbox(account(StandardMailbox::Sent), 13, "Sent"),
        // A custom folder that merely shares the Trash mailbox's name.
        mailbox(Scope::Folder(12), 12, "Trash"),
    ];
    let mut message = mail::fixture_messages().remove(0);
    message.account_id = 1;
    message.thread_id = Some(77);
    message.folder = "Inbox".into();
    message.starred = false;
    state.messages = vec![message];
    state.set_scope(account(StandardMailbox::Inbox));
    ((dir, runtime, app), state)
}

#[test]
fn drops_resolve_by_scope_not_by_mailbox_name() {
    let (_alive, mut state) = inbox();
    let item = MailDragItem {
        message_id: state.messages[0].id,
        account_id: 1,
    };
    let drop = |scope, account_id, folder_id| {
        resolve_single_mail_drop(&state, &item, scope, account_id, folder_id)
            .map(|(_, _, destination)| destination)
    };

    assert_eq!(
        drop(Scope::Folder(12), 1, 12),
        Ok(MailDropDestination::Folder {
            id: 12,
            from: Some(10),
        })
    );
    assert_eq!(
        drop(account(StandardMailbox::Trash), 1, 11),
        Ok(MailDropDestination::Action("trash"))
    );
    assert_eq!(
        drop(Scope::Unified(StandardMailbox::Trash), -1, -1),
        Ok(MailDropDestination::Action("trash"))
    );
    assert_eq!(
        drop(Scope::Unified(StandardMailbox::Starred), -1, -1),
        Ok(MailDropDestination::Action("star"))
    );
    assert!(drop(account(StandardMailbox::Sent), 1, 13).is_err());
    assert!(drop(Scope::Unified(StandardMailbox::Sent), -1, -1).is_err());
    assert!(drop(account(StandardMailbox::Inbox), 1, 10).is_err());
    assert!(drop(Scope::Folder(12), 2, 12).is_err());
    assert!(
        drop(
            Scope::Label {
                kind: mail_scope::LabelKind::Global,
                id: 99,
            },
            -1,
            -1,
        )
        .is_err()
    );

    // Any list of a folder's mail names that folder as the one mail leaves,
    // and other lists name none.
    for (listed, from) in [
        (Scope::Unified(StandardMailbox::Inbox), Some(10)),
        (Scope::Important, Some(10)),
        (Scope::Folder(14), Some(14)),
        (Scope::Unified(StandardMailbox::Starred), None),
        (Scope::Snoozed, None),
    ] {
        state.set_scope(listed);
        assert_eq!(
            resolve_single_mail_drop(&state, &item, Scope::Folder(12), 1, 12)
                .map(|(_, _, destination)| destination),
            Ok(MailDropDestination::Folder { id: 12, from }),
            "{listed:?}"
        );
    }

    // Shown in the custom folder, the mail can still go to the Trash
    // mailbox of the same name.
    state.set_scope(Scope::Folder(12));
    state.messages[0].folder = "Trash".into();
    let drop = |scope, account_id, folder_id| {
        resolve_single_mail_drop(&state, &item, scope, account_id, folder_id)
            .map(|(_, _, destination)| destination)
    };
    assert_eq!(
        drop(account(StandardMailbox::Trash), 1, 11),
        Ok(MailDropDestination::Action("trash"))
    );
    assert!(drop(Scope::Folder(12), 1, 12).is_err());

    // Another account's folder gets a copy, and the original goes once it
    // is there; its Sent and Starred take no mail.
    let other = |scope, folder_id, label| MailboxEntry {
        account_id: 2,
        ..mailbox(scope, folder_id, label)
    };
    let other_sent = Scope::Account {
        account_id: 2,
        mailbox: StandardMailbox::Sent,
    };
    state.mailboxes.push(other(Scope::Folder(30), 30, "Travel"));
    state.mailboxes.push(other(other_sent, 31, "Sent"));
    let drop = |scope, account_id, folder_id| {
        resolve_single_mail_drop(&state, &item, scope, account_id, folder_id)
            .map(|(_, _, destination)| destination)
    };
    assert_eq!(
        drop(Scope::Folder(30), 2, 30),
        Ok(MailDropDestination::Transfer(30))
    );
    assert!(drop(other_sent, 2, 31).is_err());
}

/// A folder such as Projects/Archive is no Archive, though its list has that
/// name. Its mail goes to the Inbox and to the Archive as out of any folder.
#[test]
fn mail_of_a_folder_named_like_a_mailbox_goes_where_other_mail_does() {
    let (_alive, mut state) = inbox();
    for (standard, id) in [(StandardMailbox::Archive, 15), (StandardMailbox::Spam, 16)] {
        let entry = mailbox(account(standard), id, standard.label());
        state.mailboxes.push(entry);
    }
    let item = MailDragItem {
        message_id: state.messages[0].id,
        account_id: 1,
    };
    let unified = |mailbox| (Scope::Unified(mailbox), -1, -1);
    let own_inbox = (account(StandardMailbox::Inbox), 1, 10);
    let inboxes = [own_inbox, unified(StandardMailbox::Inbox)];
    let mut dropped = |listed, name: &str, (scope, account_id, folder_id)| {
        state.scope = listed;
        state.messages[0].folder = name.into();
        resolve_single_mail_drop(&state, &item, scope, account_id, folder_id)
            .map(|(_, _, destination)| destination)
    };
    let moves = |id| {
        let from = Some(20);
        Ok(MailDropDestination::Folder { id, from })
    };
    for name in ["Archive", "Spam", "Inbox"] {
        for to in inboxes {
            assert_eq!(dropped(Scope::Folder(20), name, to), moves(10), "{name}");
        }
    }
    let archive = unified(StandardMailbox::Archive);
    assert_eq!(dropped(Scope::Folder(20), "Archive", archive), moves(15));
    for (listed, action) in [
        (StandardMailbox::Archive, "unarchive"),
        (StandardMailbox::Spam, "not_spam"),
    ] {
        for to in inboxes {
            assert_eq!(
                dropped(account(listed), listed.label(), to),
                Ok(MailDropDestination::Action(action))
            );
        }
    }
}

/// Drafts can't go to another account, so nothing of their conversation does.
#[test]
fn drafts_are_dropped_only_in_their_account() {
    let (_alive, mut state) = inbox();
    let mut other = mailbox(Scope::Folder(20), 20, "Projects");
    other.account_id = 2;
    state.mailboxes.push(other);
    let dropped = |state: &InboxState, scope, account_id, folder_id| {
        let item = MailDragItem {
            message_id: state.messages[0].id,
            account_id: 1,
        };
        resolve_single_mail_drop(state, &item, scope, account_id, folder_id)
            .map(|(_, target, _)| target)
    };
    let elsewhere = Scope::Folder(20);
    assert_eq!(
        dropped(&state, elsewhere, 2, 20),
        Ok(MailTarget::Thread(77))
    );
    state.messages[0].label = "DRAFT".into();
    assert!(dropped(&state, elsewhere, 2, 20).is_err());
    assert_eq!(
        dropped(&state, account(StandardMailbox::Trash), 1, 11),
        Ok(MailTarget::Drafts(77))
    );
    // Nor to an archive or to Spam while they are in Drafts.
    let archive = account(StandardMailbox::Archive);
    state.mailboxes.push(mailbox(archive, 15, "Archive"));
    assert!(dropped(&state, archive, 1, 15).is_ok());
    state.messages[0].rights = RowRights::ALL.for_drafts(false);
    assert!(dropped(&state, archive, 1, 15).is_err());
}

/// Of a selection with a draft, the draft stays where it can't go and the rest
/// goes.
#[test]
fn a_draft_does_not_keep_other_mail_from_moving() {
    let (_alive, mut state) = inbox();
    let archive = account(StandardMailbox::Archive);
    let spam = account(StandardMailbox::Spam);
    let mut elsewhere = mailbox(Scope::Folder(20), 20, "Projects");
    elsewhere.account_id = 2;
    state.mailboxes.extend([
        mailbox(archive, 15, "Archive"),
        mailbox(spam, 16, "Spam"),
        elsewhere,
    ]);
    let received = state.messages[0].clone();
    let draft = MailMessage::from(MailContent {
        id: received.id + 1,
        thread_id: Some(78),
        rights: RowRights::ALL.for_drafts(false),
        ..(*received).clone()
    });
    state.messages.push(draft.clone());
    let targets = [
        (archive, 1, 15),
        (Scope::Unified(StandardMailbox::Archive), -1, -1),
        (spam, 1, 16),
        (Scope::Unified(StandardMailbox::Spam), -1, -1),
        (Scope::Folder(20), 2, 20),
    ];
    let goes = |state: &InboxState, rows: &[&MailMessage], (scope, account_id, folder_id)| {
        let payload = MailDragPayload {
            items: rows
                .iter()
                .map(|row| MailDragItem {
                    message_id: row.id,
                    account_id: 1,
                })
                .collect(),
            past_loaded: false,
            copies: false,
            drafts: Default::default(),
            filed: Default::default(),
        };
        let operations = resolve_mail_drop(state, &payload, scope, account_id, folder_id)?;
        Ok::<_, String>(
            operations
                .into_iter()
                .map(|(id, ..)| id)
                .collect::<Vec<_>>(),
        )
    };
    for target in targets {
        let both = goes(&state, &[&draft, &received], target);
        assert_eq!(both, Ok(vec![received.id]), "{target:?}");
        assert!(goes(&state, &[&draft], target).is_err(), "{target:?}");
        // Past the loaded rows there may be mail that goes.
        let payload = MailDragPayload {
            items: vec![MailDragItem {
                message_id: draft.id,
                account_id: 1,
            }],
            past_loaded: true,
            copies: false,
            drafts: Default::default(),
            filed: Default::default(),
        };
        let (scope, account_id, folder_id) = target;
        let loaded = resolve_mail_drop(&state, &payload, scope, account_id, folder_id);
        assert!(loaded.unwrap().is_empty(), "{target:?}");
    }
    // A folder of its own account takes both.
    let folder = (Scope::Folder(12), 1, 12);
    assert_eq!(
        goes(&state, &[&draft, &received], folder),
        Ok(vec![draft.id, received.id])
    );

    // The move picker goes by the same.
    let state = Rc::new(RefCell::new(state));
    for (scope, account_id, folder_id) in targets {
        let moved = perform_mail_move(
            &state,
            std::slice::from_ref(&draft),
            Some(Scope::UNIFIED_INBOX),
            &Filed::default(),
            (scope, account_id, folder_id),
        );
        assert!(moved.is_err(), "{scope:?}");
    }
}

/// A selection from the Inboxes of two accounts at once. Each conversation
/// leaves the Inbox of its own account.
#[test]
fn mail_of_two_accounts_leaves_the_inbox_of_its_own() {
    let (_alive, mut state) = inbox();
    let archive = account(StandardMailbox::Archive);
    state.mailboxes.push(mailbox(archive, 14, "Archive"));
    for (standard, id) in [(StandardMailbox::Inbox, 20), (StandardMailbox::Archive, 24)] {
        let scope = Scope::Account {
            account_id: 2,
            mailbox: standard,
        };
        let mut theirs = mailbox(scope, id, standard.label());
        theirs.account_id = 2;
        state.mailboxes.push(theirs);
    }
    let mut other = state.messages[0].clone();
    other.id += 1;
    other.account_id = 2;
    other.thread_id = Some(78);
    state.messages.push(other);
    state.scope = Scope::UNIFIED_INBOX;
    state.checked_ids = state.messages.iter().map(|message| message.id).collect();
    let payload = dragged_mail(&state, state.messages[0].id, 1);
    let archives = Scope::Unified(StandardMailbox::Archive);
    let operations = resolve_mail_drop(&state, &payload, archives, -1, -1).unwrap();
    let mut moves = operations
        .into_iter()
        .map(|(_, target, operation)| (target.thread_id(), operation))
        .collect::<Vec<_>>();
    moves.sort_by_key(|(thread, _)| *thread);
    let out_of = |from, id| {
        let from = Some(from);
        mail_work::Operation::Drop(MailDropDestination::Folder { id, from })
    };
    assert_eq!(moves, [(77, out_of(10, 14)), (78, out_of(20, 24))]);
}

/// Mail of a mailbox someone shares, whose Inbox (10) keeps its mail and whose
/// folder 14 takes none: a drop copies it to where other mail would move.
#[test]
fn a_drop_copies_mail_that_its_folder_keeps() {
    let (_alive, mut state) = inbox();
    let mut closed = mailbox(Scope::Folder(14), 14, "Policies");
    closed.mail_rights.add = false;
    state.mailboxes.push(closed);
    let mut elsewhere = mailbox(Scope::Folder(30), 30, "Travel");
    elsewhere.account_id = 2;
    state.mailboxes.push(elsewhere);
    let their_trash = Scope::Account {
        account_id: 2,
        mailbox: StandardMailbox::Trash,
    };
    let mut trash = mailbox(their_trash, 31, "Trash");
    trash.account_id = 2;
    state.mailboxes.push(trash);
    let read_only = RowRights {
        archive: false,
        spam: false,
        trash: false,
        remove: false,
        ..RowRights::ALL
    };
    state.messages[0].rights = read_only;
    let mut other = state.messages[0].clone();
    other.id += 1;
    state.messages.push(other);
    let first = state.messages[0].id;
    let drop = |state: &InboxState, scope, account_id, folder_id| {
        let payload = dragged_mail(state, first, 1);
        let operations = resolve_mail_drop(state, &payload, scope, account_id, folder_id)?;
        let operations = operations.into_iter().map(|(_, _, operation)| operation);
        Ok::<_, String>((payload.copies, operations.collect::<Vec<_>>()))
    };
    let copy = |folder_id, other_account| mail_work::Operation::Copy {
        folder_id,
        other_account,
        from: (!other_account).then_some(10),
    };
    let star = || mail_work::Operation::Drop(MailDropDestination::Action("star"));

    assert_eq!(
        drop(&state, Scope::Folder(12), 1, 12),
        Ok((true, vec![copy(12, false)]))
    );
    assert_eq!(
        drop(&state, Scope::Folder(30), 2, 30),
        Ok((true, vec![copy(30, true)]))
    );
    // Its server lets it be starred, but not thrown away.
    let starred = Scope::Unified(StandardMailbox::Starred);
    assert_eq!(drop(&state, starred, -1, -1), Ok((true, vec![star()])));
    assert!(drop(&state, account(StandardMailbox::Trash), 1, 11).is_err());
    assert!(drop(&state, Scope::Unified(StandardMailbox::Trash), -1, -1).is_err());
    // A copy in another account's Trash would throw nothing away.
    assert!(drop(&state, their_trash, 2, 31).is_err());
    // A folder that takes no mail is no target for any.
    assert!(drop(&state, Scope::Folder(14), 1, 14).is_err());
    state.messages[0].rights = RowRights::ALL;
    assert!(drop(&state, Scope::Folder(14), 1, 14).is_err());

    // Of the checked messages the second stays, which the core sees to, and
    // the first moves.
    state.checked_ids = state.messages.iter().map(|message| message.id).collect();
    let moved = || {
        mail_work::Operation::Drop(MailDropDestination::Folder {
            id: 12,
            from: Some(10),
        })
    };
    assert_eq!(
        drop(&state, Scope::Folder(12), 1, 12),
        Ok((false, vec![moved(), moved()]))
    );
    state.messages[0].rights = read_only;
    assert_eq!(
        drop(&state, Scope::Folder(12), 1, 12),
        Ok((true, vec![copy(12, false), copy(12, false)]))
    );
    // One of them can be starred, then neither.
    state.messages[0].rights.set_keywords = false;
    assert_eq!(
        drop(&state, starred, -1, -1),
        Ok((true, vec![star(), star()]))
    );
    state.messages[1].rights.set_keywords = false;
    assert!(drop(&state, starred, -1, -1).is_err());
    // Other mail may, when more than the loaded rows is dragged.
    let mut payload = dragged_mail(&state, first, 1);
    payload.past_loaded = true;
    assert!(resolve_mail_drop(&state, &payload, starred, -1, -1).is_ok());
}

/// Mail from a mailbox whose owner shares no Inbox can't go to the unified
/// one. The rest of a selection still does.
#[test]
fn mail_whose_account_shows_no_inbox_stays_as_the_rest_goes_there() {
    let (_alive, mut state) = inbox();
    state.set_scope(Scope::Unified(StandardMailbox::Starred));
    state.messages[0].folder = "Projects".into();
    let mut shared = state.messages[0].clone();
    shared.id += 1;
    shared.account_id = 2;
    state.messages.push(shared);
    state.connected_accounts = vec![Account {
        shared: true,
        mail_protocol: MailProtocol::Jmap,
        ..account_removal_tests::account(2)
    }];
    let (own, shared) = (state.messages[0].id, state.messages[1].id);
    let drop = |state: &InboxState, id| {
        let payload = dragged_mail(state, id, 1);
        let inbox = Scope::Unified(StandardMailbox::Inbox);
        let operations = resolve_mail_drop(state, &payload, inbox, -1, -1)?;
        let operations = operations.into_iter().map(|(id, _, does)| (id, does));
        Ok::<_, String>(operations.collect::<Vec<_>>())
    };
    assert!(drop(&state, shared).is_err());

    state.checked_ids = state.messages.iter().map(|message| message.id).collect();
    let goes = MailDropDestination::Folder { id: 10, from: None };
    let stays = MailDropDestination::Action("unarchive");
    assert_eq!(
        drop(&state, own),
        Ok(vec![
            (own, mail_work::Operation::Drop(goes)),
            (shared, mail_work::Operation::Drop(stays)),
        ])
    );

    // Mail kept on this device has no Inbox either, and the core would call
    // that an error, so a selection with some isn't dropped there.
    state.connected_accounts.clear();
    state.local_mail = Some(flectar_mail_core::models::LocalMail {
        account_id: 2,
        messages: 1,
        bytes: 1,
    });
    assert!(drop(&state, own).is_err());
}

/// Dragged mail lands on Drafts when all of it is drafts, in Trash too
/// (#1370).
#[test]
fn only_drafts_drop_on_drafts() {
    let (alive, mut state) = inbox();
    let runtime = alive.1.handle().clone();
    let core = state.core.clone().unwrap();
    alive
        .1
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   VALUES (1, 'me@example.test', 'generic', 'password', 'me', 'imap.example.test',
                           993, 'smtp.example.test', 465, 0, 'imap',
                           '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                 INSERT INTO folders (id, account_id, path, role)
                   VALUES (11, 1, 'Trash', 'trash'), (15, 1, 'Drafts', 'drafts');
                 INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                   VALUES (77, 1, 'plans', 1), (78, 1, 'lunch', 1);
                 INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date, is_draft)
                   VALUES (1, 1, 77, 11, 'Plans', 1, 1), (2, 1, 78, 11, 'Lunch', 1, 0);",
            )?)
        }))
        .unwrap();
    let drafts = account(StandardMailbox::Drafts);
    state.mailboxes.push(mailbox(drafts, 15, "Drafts"));
    state.set_scope(account(StandardMailbox::Trash));
    state.messages[0].folder = "Trash".into();
    let mut other = state.messages[0].clone();
    other.id += 1;
    other.thread_id = Some(78);
    state.messages.push(other);
    let ids = [state.messages[0].id, state.messages[1].id];

    let lands = |state: &InboxState, id, scope| {
        may_enter(state, &runtime, &dragged_mail(state, id, 1), scope)
    };
    let unified = Scope::Unified(StandardMailbox::Drafts);
    for scope in [drafts, unified] {
        assert!(lands(&state, ids[0], scope));
        assert!(!lands(&state, ids[1], scope));
    }
    assert!(lands(&state, ids[1], account(StandardMailbox::Inbox)));
    let payload = dragged_mail(&state, ids[0], 1);
    for (scope, account_id, folder_id) in [(drafts, 1, 15), (unified, -1, -1)] {
        let operations = resolve_mail_drop(&state, &payload, scope, account_id, folder_id).unwrap();
        assert_eq!(
            operations[0].2,
            mail_work::Operation::Drop(MailDropDestination::Folder {
                id: 15,
                from: Some(11),
            })
        );
    }
    // With other mail among them, none of it lands there.
    state.checked_ids = ids.into();
    assert!(!lands(&state, ids[0], drafts));
}

/// Two conversations a search in the Inbox found, "Plans" in Archive and
/// "Lunch" in the Inbox with the user's reply in Sent. The sidebar lists
/// another account first.
fn found_by_a_search() -> (
    (tempfile::TempDir, tokio::runtime::Runtime, AppWindow),
    InboxState,
) {
    let (alive, mut state) = inbox();
    let core = state.core.clone().unwrap();
    alive
        .1
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   VALUES (1, 'me@example.test', 'generic', 'password', 'me', 'imap.example.test',
                           993, 'smtp.example.test', 465, 0, 'imap',
                           '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                 INSERT INTO folders (id, account_id, path, role)
                   VALUES (10, 1, 'INBOX', 'inbox'), (13, 1, 'Sent', 'sent'),
                          (15, 1, 'Archive', 'archive');
                 INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                   VALUES (77, 1, 'plans', 1), (78, 1, 'lunch', 1);
                 INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date)
                   VALUES (1, 1, 77, 15, 'Plans', 1), (2, 1, 78, 10, 'Lunch', 1),
                          (3, 1, 78, 13, 'Lunch', 2);",
            )?)
        }))
        .unwrap();
    let archive = account(StandardMailbox::Archive);
    state.mailboxes.push(mailbox(archive, 15, "Archive"));
    let their_inbox = Scope::Account {
        account_id: 2,
        mailbox: StandardMailbox::Inbox,
    };
    let mut theirs = mailbox(their_inbox, 20, "Inbox");
    theirs.account_id = 2;
    theirs.context = "Home".into();
    state.mailboxes.insert(0, theirs);
    let mut lunch = state.messages[0].clone();
    lunch.id += 1;
    lunch.thread_id = Some(78);
    state.messages.push(lunch);
    state.query = "example".into();
    (alive, state)
}

/// Where mail lies says whether Move to offers a folder, and the mail's own
/// account comes first.
#[test]
fn move_to_offers_the_inbox_to_mail_that_a_search_found_elsewhere() {
    let (alive, state) = found_by_a_search();
    let (runtime, app) = (alive.1.handle().clone(), &alive.2);
    let ids = [state.messages[0].id, state.messages[1].id];
    let state = Rc::new(RefCell::new(state));
    move_picker::register(app, &state, &runtime);
    let picker = app.global::<MovePickerUi>();
    let inboxes = |source: &str, id| {
        picker.set_open(false);
        picker.invoke_request("move".into(), source.into(), id);
        assert!(picker.get_open());
        picker.invoke_search("inbox".into());
        let rows = picker.get_rows();
        rows.iter()
            .map(|row| row.detail.to_string())
            .collect::<Vec<_>>()
    };
    let starred = Scope::Unified(StandardMailbox::Starred);
    for (scope, query) in [
        (account(StandardMailbox::Inbox), "example"),
        (Scope::UNIFIED_INBOX, "example"),
        (starred, ""),
    ] {
        state.borrow_mut().scope = scope;
        state.borrow_mut().query = query.into();
        assert_eq!(inboxes("row", ids[0]), ["Person", "Home"], "{scope:?}");
        // The reply in Sent doesn't take the conversation out of the Inbox.
        assert_eq!(inboxes("row", ids[1]), ["Home"], "{scope:?}");
        state.borrow_mut().checked_ids = ids.into();
        assert_eq!(inboxes("checked", -1), ["Person", "Home"], "{scope:?}");
        state.borrow_mut().clear_checks();
    }
}

/// So does it say whether the mail moves there, from the picker and dragged.
#[test]
fn mail_that_a_search_found_moves_to_the_inbox_unless_it_is_there() {
    let (alive, mut state) = found_by_a_search();
    let runtime = alive.1.handle().clone();
    let [plans, lunch] = [0, 1].map(|index: usize| state.messages[index].clone());
    let own_inbox = (account(StandardMailbox::Inbox), 1, 10);
    let unified = (Scope::UNIFIED_INBOX, -1, -1);
    let dropped = |state: &InboxState, id, (scope, account_id, folder_id)| {
        let payload = dragged_mail(state, id, 1);
        find_dragged(state, &runtime, &payload);
        let operations = resolve_mail_drop(state, &payload, scope, account_id, folder_id)?;
        let operations = operations.into_iter().map(|(id, _, does)| (id, does));
        Ok::<_, String>(operations.collect::<Vec<_>>())
    };
    let moves = || {
        let inbox = MailDropDestination::Folder { id: 10, from: None };
        Ok(vec![(plans.id, mail_work::Operation::Drop(inbox))])
    };
    let there = "message is already in this destination";
    for inbox in [own_inbox, unified] {
        assert_eq!(dropped(&state, plans.id, inbox), moves());
        assert_eq!(dropped(&state, lunch.id, inbox), Err(there.into()));
        // Of both, the one that isn't there goes.
        state.checked_ids = [plans.id, lunch.id].into();
        assert_eq!(dropped(&state, plans.id, inbox), moves());
        state.clear_checks();
    }
    // A search in Trash finds only what is there, and the Inbox's own list
    // only what the Inbox has.
    state.scope = account(StandardMailbox::Trash);
    assert_eq!(state.listed_in(), Some(state.scope));
    state.scope = account(StandardMailbox::Inbox);
    state.query.clear();
    assert_eq!(dropped(&state, plans.id, own_inbox), Err(there.into()));

    let filed = Filed::of(
        [
            (MailTarget::Thread(77), vec![15]),
            (MailTarget::Thread(78), vec![10]),
        ]
        .into_iter(),
    );
    let state = Rc::new(RefCell::new(state));
    let picked = |rows: &[MailMessage]| {
        perform_mail_move(&state, rows, None, &filed, own_inbox).unwrap_err()
    };
    assert_eq!(picked(std::slice::from_ref(&lunch)), there);
    // It would go, if this test had workers.
    let queued = "mail workers are unavailable";
    assert_eq!(picked(std::slice::from_ref(&plans)), queued);
    assert_eq!(picked(&[plans, lunch]), queued);
}
