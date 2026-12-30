//! Move to and Copy to: moving or copying mail into a folder without
//! dragging it (WCAG 2.5.7).
//!
//! The picker lists the folders the mail could be dropped on in the sidebar,
//! and a move is carried out as that drop, so both always agree. A folder of
//! another account gets a copy there, and a move removes the original once
//! the copy is in place. A copy within an account is offered where a message
//! can be in several folders: JMAP. On desktops, "New folder…" also files
//! the mail in a new folder on this device, which starts the mail kept there
//! when there's none yet (#590).
use super::*;
use flectar_mail_core::events::TransferReport;

/// Folders listed under Recent, at most.
const RECENT_TARGETS: usize = 5;

/// What the picker does with the mail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PickerMode {
    #[default]
    Move,
    Copy,
}

/// A folder the picker offers: the sidebar row the mail would be dropped on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MoveTarget {
    pub(crate) scope: Scope,
    /// -1 for the unified mailboxes.
    pub(crate) account_id: i64,
    pub(crate) folder_id: i64,
    pub(crate) kind: &'static str,
    pub(crate) label: String,
    /// The folders it is in, outermost first.
    pub(crate) path: String,
    pub(crate) depth: usize,
    /// The name of its account; empty for the unified mailboxes.
    pub(crate) account: String,
}

/// One row of the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickerRow {
    Heading(&'static str),
    /// The account of the targets that follow, named by the first of them.
    Account(usize),
    Target {
        index: usize,
        /// Whether the row shows where the folder is, rather than its
        /// indentation in the folder tree.
        located: bool,
    },
    /// Names a new folder on this device to file the mail in.
    NewDeviceFolder,
}

/// Where mail of `mail_accounts` can go, in sidebar order: for mail of
/// several accounts the unified mailboxes, then the mail's own accounts and
/// every other one. A copy within an account is offered only where
/// `copies_within` says a message can be in several folders. Drafts is offered
/// for `drafts`, mail that is nothing else. These are the
/// sidebar's drop targets, less those that `holds_all` says all of the mail
/// is in already, by their mailbox and folder.
pub(crate) fn move_targets(
    mailboxes: &[MailboxEntry],
    mail_accounts: &[i64],
    holds_all: &dyn Fn(Scope, i64) -> bool,
    mode: PickerMode,
    drafts: bool,
    copies_within: &dyn Fn(i64) -> bool,
) -> Vec<MoveTarget> {
    let drafts = drafts && mode == PickerMode::Move;
    let mut targets = Vec::new();
    if mode == PickerMode::Move && mail_accounts.len() > 1 {
        targets.extend(
            StandardMailbox::ALL
                .into_iter()
                .filter_map(|mailbox| {
                    Some((Scope::Unified(mailbox), standard_kind(mailbox, drafts)?))
                })
                .filter(|(scope, _)| !holds_all(*scope, -1))
                .map(|(scope, kind)| MoveTarget {
                    scope,
                    account_id: -1,
                    folder_id: -1,
                    kind,
                    label: String::new(),
                    path: String::new(),
                    depth: 0,
                    account: String::new(),
                }),
        );
    }
    let mut accounts = Vec::new();
    for mailbox in mailboxes {
        if mailbox.account_id >= 0 && !accounts.contains(&mailbox.account_id) {
            accounts.push(mailbox.account_id);
        }
    }
    // The mail's own accounts first.
    accounts.sort_by_key(|account| !mail_accounts.contains(account));
    for account_id in accounts {
        let own = mail_accounts.contains(&account_id);
        if mode == PickerMode::Copy && own && !copies_within(account_id) {
            continue;
        }
        targets.extend(account_targets(
            mailboxes,
            account_id,
            holds_all,
            drafts && own,
        ));
    }
    targets
}

/// What a standard mailbox the picker offers shows as, Drafts only for
/// `drafts`.
fn standard_kind(mailbox: StandardMailbox, drafts: bool) -> Option<&'static str> {
    match mailbox {
        StandardMailbox::Inbox => Some("inbox"),
        StandardMailbox::Archive => Some("archive"),
        StandardMailbox::Spam => Some("spam"),
        StandardMailbox::Trash => Some("trash"),
        StandardMailbox::Drafts if drafts => Some("drafts"),
        StandardMailbox::Starred | StandardMailbox::Sent | StandardMailbox::Drafts => None,
    }
}

/// One account's folders that can take mail, but those that all of the mail
/// is in already (`holds_all`).
fn account_targets(
    mailboxes: &[MailboxEntry],
    account_id: i64,
    holds_all: &dyn Fn(Scope, i64) -> bool,
    drafts: bool,
) -> Vec<MoveTarget> {
    let labels = mailboxes
        .iter()
        .filter(|mailbox| mailbox.account_id == account_id && mailbox.folder_id >= 0)
        .map(|mailbox| {
            (
                mailbox.folder_id,
                (mailbox.parent_folder_id, mailbox.label.as_str()),
            )
        })
        .collect::<HashMap<_, _>>();
    mailboxes
        .iter()
        .filter(|mailbox| {
            mailbox.account_id == account_id
                && !mailbox.is_account
                && mailbox.is_selectable
                && mailbox.mail_rights.add
                && mailbox.folder_id >= 0
        })
        .filter_map(|mailbox| {
            let scope = mailbox.scope?;
            let kind = match scope {
                Scope::Account { mailbox, .. } => standard_kind(mailbox, drafts)?,
                Scope::Folder(_) => "folder",
                _ => return None,
            };
            if holds_all(scope, mailbox.folder_id) {
                return None;
            }
            Some(MoveTarget {
                scope,
                account_id,
                folder_id: mailbox.folder_id,
                kind,
                label: mailbox.label.clone(),
                path: folder_path(&labels, mailbox.parent_folder_id),
                depth: mailbox.depth,
                account: mailbox.context.clone(),
            })
        })
        .collect()
}

/// The names of a folder's parents, outermost first.
fn folder_path(labels: &HashMap<i64, (i64, &str)>, mut parent: i64) -> String {
    let mut names = Vec::new();
    // Broken provider data can loop; no real chain is longer than this.
    for _ in 0..labels.len() {
        let Some((grandparent, label)) = labels.get(&parent) else {
            break;
        };
        names.push(*label);
        parent = *grandparent;
    }
    names.reverse();
    names.join(" / ")
}

/// Whether rows name the targets' accounts: unless they are all of the one
/// account the mail is in.
pub(crate) fn names_accounts(targets: &[MoveTarget], mail_accounts: &[i64]) -> bool {
    !matches!(mail_accounts, [own] if targets.iter().all(|target| target.account_id == *own))
}

/// Whether `rows` are drafts, in Drafts or elsewhere.
fn are_drafts(rows: &[MailMessage]) -> bool {
    !rows.is_empty() && rows.iter().all(|row| row.is_draft() || row.rights.unsent)
}

/// Leaves out where drafts of `mail_accounts` can't go: they stay in their
/// account, and there is no archive or spam for those in Drafts (`unsent`),
/// which are there already.
fn keep_for_drafts(targets: &mut Vec<MoveTarget>, mail_accounts: &[i64], unsent: bool) {
    targets.retain(|target| {
        (target.account_id < 0 || mail_accounts == [target.account_id])
            && !(unsent && matches!(target.kind, "archive" | "spam" | "drafts"))
    });
}

/// Whether "New folder…" can file the mail of `mail_accounts` on this
/// device: on desktops, for a move, or for a copy of mail that isn't kept
/// there already, as local mail copies nothing within itself.
pub(crate) fn offers_device_folder(
    mode: PickerMode,
    mail_accounts: &[i64],
    local: Option<i64>,
) -> bool {
    cfg!(desktop)
        && (mode == PickerMode::Move || local.is_none_or(|local| !mail_accounts.contains(&local)))
}

/// The picker's rows: with no search, the recent folders and then every
/// folder as a tree, under its account's name where rows are `named`; with
/// one, the folders whose location, name and account have every word of it, in
/// any order. With no search, `new_device_folder` adds "New folder…" after the
/// folders of local mail (`local`), or under their heading while none are
/// listed.
pub(crate) fn picker_rows(
    targets: &[MoveTarget],
    recent: &[i64],
    query: &str,
    named: bool,
    new_device_folder: bool,
    local: Option<i64>,
) -> Vec<PickerRow> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    if !words.is_empty() {
        return targets
            .iter()
            .enumerate()
            .filter(|(_, target)| {
                let account = if named { target.account.as_str() } else { "" };
                let place = [target.path.as_str(), target.label.as_str(), account]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" / ")
                    .to_lowercase();
                words.iter().all(|word| place.contains(word))
            })
            .map(|(index, _)| PickerRow::Target {
                index,
                located: true,
            })
            .collect();
    }
    let recent = recent
        .iter()
        .filter_map(|folder_id| {
            targets
                .iter()
                .position(|target| target.folder_id == *folder_id)
        })
        .take(RECENT_TARGETS)
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(targets.len() + recent.len() + 8);
    if !recent.is_empty() {
        rows.push(PickerRow::Heading("recent"));
        rows.extend(recent.into_iter().map(|index| PickerRow::Target {
            index,
            located: true,
        }));
        if !named {
            rows.push(PickerRow::Heading("folders"));
        }
    }
    for (index, target) in targets.iter().enumerate() {
        if named
            && targets
                .get(index.wrapping_sub(1))
                .is_none_or(|previous| previous.account_id != target.account_id)
        {
            rows.push(PickerRow::Account(index));
        }
        rows.push(PickerRow::Target {
            index,
            located: false,
        });
    }
    if new_device_folder {
        let last_local = rows.iter().rposition(|row| match row {
            PickerRow::Target {
                index,
                located: false,
            } => Some(targets[*index].account_id) == local,
            _ => false,
        });
        match last_local {
            Some(position) => rows.insert(position + 1, PickerRow::NewDeviceFolder),
            None => rows.extend([PickerRow::Heading("device"), PickerRow::NewDeviceFolder]),
        }
    }
    rows
}

fn slint_rows(
    targets: &[MoveTarget],
    rows: Vec<PickerRow>,
    local: Option<i64>,
    named: bool,
) -> Vec<MoveTargetRow> {
    rows.into_iter()
        .filter_map(|row| match row {
            PickerRow::Heading(kind) => Some(MoveTargetRow {
                key: -1,
                kind: kind.into(),
                ..Default::default()
            }),
            PickerRow::Account(index) => {
                let target = targets.get(index)?;
                Some(MoveTargetRow {
                    key: -1,
                    kind: if target.account_id < 0 {
                        "unified"
                    } else if Some(target.account_id) == local {
                        "device"
                    } else {
                        "account"
                    }
                    .into(),
                    label: target.account.clone().into(),
                    ..Default::default()
                })
            }
            PickerRow::Target { index, located } => {
                let target = targets.get(index)?;
                let detail = if !located {
                    String::new()
                } else if named && target.account_id >= 0 {
                    let account = if Some(target.account_id) == local {
                        String::new()
                    } else {
                        target.account.clone()
                    };
                    [target.path.as_str(), account.as_str()]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                } else {
                    target.path.clone()
                };
                Some(MoveTargetRow {
                    key: i32::try_from(index).ok()?,
                    kind: target.kind.into(),
                    label: target.label.clone().into(),
                    detail: detail.into(),
                    depth: if located {
                        0
                    } else {
                        i32::try_from(target.depth).unwrap_or(0)
                    },
                })
            }
            // Past every destination's key: the dialog asks for a name
            // rather than choosing it.
            PickerRow::NewDeviceFolder => Some(MoveTargetRow {
                key: i32::try_from(targets.len()).ok()?,
                kind: "new-folder".into(),
                ..Default::default()
            }),
        })
        .collect()
}

/// What to say once mail copied or moved to other accounts got there, or
/// didn't.
pub(super) fn transfer_message(report: &TransferReport) -> UiMessage {
    if report.failed > 0 {
        return UiMessage::arguments(
            "Could not move or copy {} messages: {}",
            report.failed,
            report.error.as_deref().unwrap_or_default(),
        );
    }
    match (report.moved, report.copied) {
        (0, 0) if report.present > 0 => {
            UiMessage::detail("The other account had {} messages already.", report.present)
        }
        (moved, 0) => UiMessage::detail("Moved {} messages to the other account.", moved),
        (0, copied) => UiMessage::detail("Copied {} messages to the other account.", copied),
        (moved, copied) => UiMessage::detail(
            "Moved or copied {} messages to the other account.",
            moved + copied,
        ),
    }
}

/// The open picker: what it does, the mail it acts on and where to.
#[derive(Default)]
struct MovePicker {
    mode: PickerMode,
    /// The rows of the mail to move or copy, the mailbox that lists them,
    /// unless it is a search, and where their mail is already.
    rows: Vec<MailMessage>,
    from: Option<Scope>,
    filed: Rc<Filed>,
    targets: Vec<MoveTarget>,
    recent: Vec<i64>,
    local: Option<i64>,
    named: bool,
    new_device_folder: bool,
    /// It acts on a selection that reaches past the loaded rows, which
    /// `rows` leaves out: the choice asks first (#710).
    past_loaded: bool,
}

/// The mail the picker acts on: a list row and the rows checked along with
/// it, the checked rows, or the open conversation.
pub(super) fn picker_ids(state: &InboxState, source: &str, id: i32) -> Vec<i32> {
    match source {
        "row" => mail_operation_ids(&state.messages, &state.checked_ids, id),
        "checked" => state
            .messages
            .iter()
            .filter(|message| state.checked_ids.contains(&message.id))
            .map(|message| message.id)
            .collect(),
        "open" => state.selected_id.into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The rows of the mail a picker of `reader` acts on: the open
/// conversation's, or, in the main window, a list row and the rows checked
/// along with it, or the checked rows.
pub(super) fn picker_rows_of(
    state: &RefCell<InboxState>,
    reader: ReaderKey,
    source: &str,
    id: i32,
) -> Vec<MailMessage> {
    if source == "open" {
        let Some(mut row) = crate::reader_host::row(state, reader) else {
            return Vec::new();
        };
        // A draft shown outside Drafts moves by itself, not with the mail
        // around it.
        let draft = crate::reader_host::shown_message(state, reader)
            .filter(MailMessage::is_draft_elsewhere)
            .and_then(|_| crate::reader_host::shown_conversation_message(state, reader));
        if draft.is_some() {
            row.message_id = draft;
            // The row's own drafts can be in Drafts, which this one is not.
            row.rights.unsent = false;
            row.rights.remove |= row.account_uses_labels;
        }
        return vec![row];
    }
    let state = state.borrow();
    picker_ids(&state, source, id)
        .iter()
        .filter_map(|id| state.messages.iter().find(|message| message.id == *id))
        .cloned()
        .collect()
}

/// The mail to move, that of `rows` or with `past_loaded` all of a selection
/// past the loaded rows, each with the folder of its account that `from` shows.
fn listed_mail(
    state: &InboxState,
    rows: &[MailMessage],
    from: Option<Scope>,
    past_loaded: bool,
) -> Vec<(MailTarget, Option<i64>)> {
    if past_loaded {
        return whole_list::filed_mail(state);
    }
    rows.iter()
        .filter_map(|row| {
            let folder = listed_folder(state, row.account_id, from);
            Some((MailTarget::of(row)?, folder))
        })
        .collect()
}

/// Whether the mailbox `from`, if it is a folder, still has any of the mail of
/// each of `rows`.
fn still_lists(
    state: &InboxState,
    runtime: &tokio::runtime::Handle,
    from: Scope,
    rows: &[MailMessage],
) -> bool {
    rows.iter().all(|row| {
        let folder = listed_folder(state, row.account_id, Some(from));
        match (&state.core, MailTarget::of(row), folder) {
            (Some(core), Some(mail), Some(folder)) => {
                runtime.block_on(core.folder_lists(mail, folder))
            }
            _ => true,
        }
    })
}

pub(super) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    attach(&ReaderRef::main(app), state, runtime);
}

/// The move and copy picker of a reader's window.
pub(super) fn attach(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let picker = Rc::new(RefCell::new(MovePicker::default()));
    // Counts the pickers opened, so a folder created for one never takes
    // the mail of a later one.
    let openings = Rc::new(Cell::new(0_u64));
    let ui = reader.global::<MovePickerUi>();

    let host = reader.host();
    let request_state = state.clone();
    let request_runtime = runtime.clone();
    let request_picker = picker.clone();
    let request_openings = openings.clone();
    ui.on_request(move |mode, source, id| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let past_loaded =
            whole_list::picks_past_loaded(&request_state.borrow(), reader.key(), &source, id);
        // The folders to offer follow from the accounts of all of it.
        let (same_mode, same_source) = (mode.clone(), source.clone());
        if past_loaded
            && whole_list::once_read(&request_state, move |app| {
                app.global::<MovePickerUi>()
                    .invoke_request(same_mode, same_source, id);
            })
        {
            return;
        }
        let mode = if mode == "copy" {
            PickerMode::Copy
        } else {
            PickerMode::Move
        };
        if !request_state.borrow().using_core {
            return;
        }
        let mail = if past_loaded {
            Vec::new()
        } else {
            picker_rows_of(&request_state, reader.key(), &source, id)
        };
        // The menus leave Copy out for drafts, and Move for mail that stays in
        // its folder, but their keys ask still.
        let only_drafts = if past_loaded {
            request_state.borrow().selected_rights().unsent
        } else {
            !mail.is_empty() && mail.iter().all(|message| message.rights.unsent)
        };
        if mode == PickerMode::Copy && only_drafts {
            return;
        }
        let leaves = if past_loaded {
            request_state.borrow().selected_rights().remove
        } else {
            mail.is_empty() || mail.iter().any(|message| message.rights.remove)
        };
        if mode == PickerMode::Move && !leaves {
            let state = request_state.borrow();
            let rows = if past_loaded { &state.messages } else { &mail };
            if !rows.is_empty() && rows.iter().all(|row| row.drafts_lack("move")) {
                return;
            }
            drop(state);
            crate::undo::not_allowed(reader.app());
            return;
        }
        let from = crate::reader_host::listed_in(&request_state, reader.key());
        // A window shows its conversation, wherever that went since.
        let from = from.filter(|from| {
            reader.key() == ReaderKey::Main
                || still_lists(&request_state.borrow(), &request_runtime, *from, &mail)
        });
        let (core, listed) = {
            let state = request_state.borrow();
            let listed = listed_mail(&state, &mail, from, past_loaded);
            (state.core.clone(), listed)
        };
        let filed = Filed::read(core.as_ref(), &request_runtime, listed.iter().copied());
        let into_drafts = mode == PickerMode::Move
            && core.is_some_and(|core| request_runtime.block_on(core.all_drafts(listed)));
        let (targets, core, local, named, new_device_folder) = {
            let state = request_state.borrow();
            let mut account_ids = if past_loaded {
                whole_list::accounts(&state)
            } else {
                mail.iter().map(|message| message.account_id).collect()
            };
            account_ids.sort_unstable();
            account_ids.dedup();
            if account_ids.is_empty() {
                return;
            }
            let jmap = |account_id: i64| {
                state.connected_accounts.iter().any(|account| {
                    account.id == account_id
                        && account.mail_protocol == flectar_mail_core::models::MailProtocol::Jmap
                })
            };
            let holds_all = |scope, folder_id| filed.holds_all(&state.mailboxes, scope, folder_id);
            let mut targets = move_targets(
                &state.mailboxes,
                &account_ids,
                &holds_all,
                mode,
                into_drafts,
                &jmap,
            );
            let rows = if past_loaded { &state.messages } else { &mail };
            let drafts = into_drafts || mode == PickerMode::Move && are_drafts(rows);
            if drafts {
                let unsent = rows.iter().all(|row| row.rights.unsent);
                keep_for_drafts(&mut targets, &account_ids, unsent);
            }
            let named = names_accounts(&targets, &account_ids);
            let local = state.local_mail.map(|local| local.account_id);
            (
                targets,
                state.core.clone(),
                local,
                named,
                !drafts && offers_device_folder(mode, &account_ids, local),
            )
        };
        let Some(core) = core else {
            return;
        };
        if targets.is_empty() && !new_device_folder {
            crate::undo::tell(
                reader.app(),
                match mode {
                    PickerMode::Move => UiMessage::plain("No other folder to move this mail to."),
                    PickerMode::Copy => UiMessage::plain("No folder to copy this mail to."),
                },
            );
            return;
        }
        // Search matches the names shown, and standard mailboxes show
        // translated ones.
        let ui = reader.global::<MovePickerUi>();
        let targets = targets
            .into_iter()
            .map(|mut target| {
                target.label = ui
                    .invoke_display_name(target.kind.into(), target.label.as_str().into())
                    .into();
                target
            })
            .collect::<Vec<_>>();
        let recent = request_runtime
            .block_on(core.recent_move_targets(4 * RECENT_TARGETS))
            .unwrap_or_default();
        let rows = slint_rows(
            &targets,
            picker_rows(&targets, &recent, "", named, new_device_folder, local),
            local,
            named,
        );
        *request_picker.borrow_mut() = MovePicker {
            mode,
            rows: mail,
            from,
            filed: Rc::new(filed),
            targets,
            recent,
            local,
            named,
            new_device_folder,
            past_loaded,
        };
        request_openings.set(request_openings.get() + 1);
        ui.set_mode(match mode {
            PickerMode::Move => "move".into(),
            PickerMode::Copy => "copy".into(),
        });
        ui.set_query(Default::default());
        ui.set_folder_error(Default::default());
        ui.set_creating(false);
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_open(true);
    });

    let host = reader.host();
    let search_picker = picker.clone();
    ui.on_search(move |query| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let picker = search_picker.borrow();
        let rows = slint_rows(
            &picker.targets,
            picker_rows(
                &picker.targets,
                &picker.recent,
                &query,
                picker.named,
                picker.new_device_folder,
                picker.local,
            ),
            picker.local,
            picker.named,
        );
        reader
            .global::<MovePickerUi>()
            .set_rows(ModelRc::new(VecModel::from(rows)));
    });

    let host = reader.host();
    let choose_state = state.clone();
    let choose_picker = picker.clone();
    ui.on_choose(move |key| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let MovePicker {
            mode,
            rows,
            from,
            filed,
            targets,
            past_loaded,
            ..
        } = std::mem::take(&mut *choose_picker.borrow_mut());
        let Some(target) = usize::try_from(key)
            .ok()
            .and_then(|index| targets.into_iter().nth(index))
        else {
            return;
        };
        if past_loaded {
            let intent = whole_list::Intent::Pick {
                mode,
                target,
                from,
                filed,
            };
            whole_list::ask(reader.app(), &choose_state, intent);
            return;
        }
        let result = match mode {
            PickerMode::Move => perform_mail_move(
                &choose_state,
                &rows,
                from,
                &filed,
                (
                    target.scope,
                    i32::try_from(target.account_id).unwrap_or(-1),
                    i32::try_from(target.folder_id).unwrap_or(-1),
                ),
            ),
            PickerMode::Copy => copy_mail(&choose_state, &rows, from, &target),
        };
        match result {
            Ok(()) if mode == PickerMode::Move => {
                crate::reader_host::conversation_left(reader.key());
            }
            Ok(()) => {}
            Err(error) => crate::undo::warn(
                reader.app(),
                match mode {
                    PickerMode::Move => UiMessage::detail("Could not move mail: {}", error),
                    PickerMode::Copy => UiMessage::detail("Could not copy mail: {}", error),
                },
            ),
        }
    });

    // "New folder…": the dialog stays open while the folder is created, and
    // says why it couldn't be.
    let host = reader.host();
    let create_state = state.clone();
    let create_runtime = runtime.clone();
    ui.on_create_folder(move |name| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let Some(core) = create_state.borrow().core.clone() else {
            return;
        };
        let ui = reader.global::<MovePickerUi>();
        ui.set_creating(true);
        ui.set_folder_error(Default::default());
        let opening = openings.get();
        let name = name.to_string();
        let named = name.clone();
        let request: documents::DocumentFuture<i64> =
            Box::pin(async move { core.create_device_folder(name).await });
        let host = reader.host();
        let state = create_state.clone();
        let picker = picker.clone();
        let openings = openings.clone();
        documents::run_request(&create_runtime, request, move |created| {
            let Some(reader) = host.upgrade() else {
                return;
            };
            let ui = reader.global::<MovePickerUi>();
            ui.set_creating(false);
            let folder_id = match created {
                Ok(folder_id) => folder_id,
                Err(error) => {
                    let message = UiMessage::detail("Could not create folder: {}", error);
                    ui.set_folder_error(translated(reader.app(), &message));
                    return;
                }
            };
            // Closed, or opened for other mail, since.
            if !ui.get_open() || openings.get() != opening {
                return;
            }
            ui.set_open(false);
            let MovePicker {
                mode,
                rows,
                from,
                local,
                past_loaded,
                ..
            } = std::mem::take(&mut *picker.borrow_mut());
            if past_loaded {
                let intent = whole_list::Intent::DeviceFolder {
                    mode,
                    from,
                    local,
                    folder_id,
                    name: named,
                };
                whole_list::ask(reader.app(), &state, intent);
                return;
            }
            match file_in_device_folder(&state, &rows, mode, from, (local, folder_id)) {
                Ok(()) if mode == PickerMode::Move => {
                    crate::reader_host::conversation_left(reader.key());
                }
                Ok(()) => {}
                Err(error) => crate::undo::warn(
                    reader.app(),
                    match mode {
                        PickerMode::Move => UiMessage::detail("Could not move mail: {}", error),
                        PickerMode::Copy => UiMessage::detail("Could not copy mail: {}", error),
                    },
                ),
            }
        });
    });
}

/// Whether `message` is a draft that a move to the new folder of this device
/// leaves where it is, with `local` the account of the mail kept here.
pub(crate) fn stays_off_device(
    message: &MailMessage,
    mode: PickerMode,
    local: Option<i64>,
    folder_id: i64,
) -> bool {
    let account_id = local.and_then(|id| i32::try_from(id).ok()).unwrap_or(-1);
    mode == PickerMode::Move && draft_stays(message, Scope::Folder(folder_id), account_id)
}

/// What copies mail of account `account_id`, which `from` shows, into the
/// folder `folder_id` of its own account or another.
pub(crate) fn copy_into(
    state: &InboxState,
    account_id: i64,
    from: Option<Scope>,
    (folder_id, other_account): (i64, bool),
) -> mail_work::Operation {
    let from = listed_folder(state, account_id, from).filter(|_| !other_account);
    mail_work::Operation::Copy {
        folder_id,
        other_account,
        from,
    }
}

/// What files mail of account `account_id`, which `from` shows, in the folder
/// `folder_id` of this device: a move goes there as a drop on it would, within
/// local mail (`local`) or from another account, and a copy from another
/// account.
pub(crate) fn into_device_folder(
    state: &InboxState,
    account_id: i64,
    mode: PickerMode,
    from: Option<Scope>,
    (local, folder_id): (Option<i64>, i64),
) -> mail_work::Operation {
    let other_account = Some(account_id) != local;
    match mode {
        PickerMode::Move if other_account => {
            mail_work::Operation::Drop(MailDropDestination::Transfer(folder_id))
        }
        PickerMode::Move => mail_work::Operation::Drop(MailDropDestination::Folder {
            id: folder_id,
            from: listed_folder(state, account_id, from),
        }),
        PickerMode::Copy => copy_into(state, account_id, from, (folder_id, other_account)),
    }
}

/// Files the mail of `rows`, which `from` shows, in a folder just created on
/// this device, which the sidebar may not list yet (see
/// [`into_device_folder`]).
fn file_in_device_folder(
    state: &Rc<RefCell<InboxState>>,
    rows: &[MailMessage],
    mode: PickerMode,
    from: Option<Scope>,
    there: (Option<i64>, i64),
) -> Result<(), String> {
    let (local, folder_id) = there;
    let (core, operations) = {
        let state = state.borrow();
        let operations = rows
            .iter()
            .filter(|message| !stays_off_device(message, mode, local, folder_id))
            .map(|message| {
                let mail = MailTarget::of(message)
                    .ok_or_else(|| "message thread is unavailable".to_owned())?;
                let account_id = message.account_id;
                let operation = into_device_folder(&state, account_id, mode, from, there);
                Ok((message.id, mail, operation))
            })
            .collect::<Result<Vec<_>, String>>()?;
        (
            state
                .core
                .clone()
                .ok_or_else(|| "mail core is unavailable".to_owned())?,
            operations,
        )
    };
    mail_work::enqueue(state, core, operations)
}

/// Copies the mail of `rows`, which `from` shows, to the target: to another
/// folder of a JMAP account, or another account.
fn copy_mail(
    state: &Rc<RefCell<InboxState>>,
    rows: &[MailMessage],
    from: Option<Scope>,
    target: &MoveTarget,
) -> Result<(), String> {
    let (core, operations) = {
        let state = state.borrow();
        let operations = rows
            .iter()
            .map(|message| {
                let mail = MailTarget::of(message)
                    .ok_or_else(|| "message thread is unavailable".to_owned())?;
                let account_id = message.account_id;
                let there = (target.folder_id, account_id != target.account_id);
                Ok((message.id, mail, copy_into(&state, account_id, from, there)))
            })
            .collect::<Result<Vec<_>, String>>()?;
        (
            state
                .core
                .clone()
                .ok_or_else(|| "mail core is unavailable".to_owned())?,
            operations,
        )
    };
    mail_work::enqueue(state, core, operations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        account_id: i64,
        scope: Scope,
        folder_id: i64,
        parent: i64,
        depth: usize,
        label: &str,
    ) -> MailboxEntry {
        MailboxEntry {
            account_id,
            folder_id,
            parent_folder_id: parent,
            depth,
            has_children: false,
            is_standard: matches!(scope, Scope::Account { .. }),
            is_selectable: true,
            can_create_children: false,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            label: label.into(),
            scope: Some(scope),
            context: match account_id {
                1 => "Work",
                2 => "Home",
                _ => "",
            }
            .into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
            mail_rights: Default::default(),
        }
    }

    fn account(account_id: i64, mailbox: StandardMailbox) -> Scope {
        Scope::Account {
            account_id,
            mailbox,
        }
    }

    /// Two accounts' sidebar: Work's standard mailboxes and a folder tree
    /// with a hierarchy container and two folders of the same name, and
    /// Home's Inbox and one folder.
    fn sidebar() -> Vec<MailboxEntry> {
        let mut container = entry(1, Scope::Folder(20), 20, -1, 0, "Projects");
        container.is_selectable = false;
        let mut heading = entry(1, account(1, StandardMailbox::Inbox), -1, -1, 0, "Work");
        heading.is_account = true;
        heading.scope = None;
        vec![
            heading,
            entry(1, account(1, StandardMailbox::Inbox), 10, -1, 0, "Inbox"),
            entry(
                1,
                account(1, StandardMailbox::Starred),
                -1,
                -1,
                0,
                "Starred",
            ),
            entry(1, account(1, StandardMailbox::Sent), 11, -1, 0, "Sent"),
            entry(
                1,
                account(1, StandardMailbox::Archive),
                12,
                -1,
                0,
                "Archive",
            ),
            entry(1, account(1, StandardMailbox::Spam), 13, -1, 0, "Spam"),
            entry(1, account(1, StandardMailbox::Trash), 14, -1, 0, "Trash"),
            entry(1, account(1, StandardMailbox::Drafts), 15, -1, 0, "Drafts"),
            container,
            entry(1, Scope::Folder(21), 21, 20, 1, "Work"),
            entry(1, Scope::Folder(22), 22, 21, 2, "2024"),
            entry(1, Scope::Folder(23), 23, 20, 1, "2024"),
            entry(2, account(2, StandardMailbox::Inbox), 40, -1, 0, "Inbox"),
            entry(2, Scope::Folder(41), 41, -1, 0, "Travel"),
        ]
    }

    /// Where each target is, as "Account: path / label".
    fn labels(targets: &[MoveTarget]) -> Vec<String> {
        targets
            .iter()
            .map(|target| {
                let name = match target.path.as_str() {
                    "" => target.label.clone(),
                    path => format!("{path} / {}", target.label),
                };
                match target.account.as_str() {
                    "" => name,
                    account => format!("{account}: {name}"),
                }
            })
            .collect()
    }

    fn not_jmap(_: i64) -> bool {
        false
    }

    /// Where mail of `accounts` can go from the list `viewed`, which shows
    /// what one folder of each account has.
    fn targets_in(
        mailboxes: &[MailboxEntry],
        accounts: &[i64],
        viewed: Scope,
        mode: PickerMode,
        drafts: bool,
        copies_within: &dyn Fn(i64) -> bool,
    ) -> Vec<MoveTarget> {
        let filed = |account_id: &i64| {
            let folder = mailboxes.iter().find(|entry| {
                entry.account_id == *account_id
                    && entry.folder_id >= 0
                    && entry.scope.is_some_and(|scope| viewed.shows_mail_in(scope))
            });
            let folder = folder.map(|entry| entry.folder_id);
            (
                MailTarget::Thread(*account_id),
                folder.into_iter().collect(),
            )
        };
        let filed = Filed::of(accounts.iter().map(filed));
        let holds_all = |scope, folder_id| filed.holds_all(mailboxes, scope, folder_id);
        move_targets(mailboxes, accounts, &holds_all, mode, drafts, copies_within)
    }

    /// Drafts is offered for drafts alone, in their own account, and not
    /// where they are already (#1370).
    #[test]
    fn only_drafts_are_offered_drafts() {
        let offered = |accounts: &[i64], viewed, mode, drafts| {
            targets_in(&sidebar(), accounts, viewed, mode, drafts, &|_| true)
                .into_iter()
                .filter(|target| target.kind == "drafts")
                .map(|target| target.scope)
                .collect::<Vec<_>>()
        };
        let trash = account(1, StandardMailbox::Trash);
        let drafts = account(1, StandardMailbox::Drafts);
        assert_eq!(offered(&[1], trash, PickerMode::Move, true), [drafts]);
        assert!(offered(&[1], trash, PickerMode::Move, false).is_empty());
        assert!(offered(&[1], trash, PickerMode::Copy, true).is_empty());
        assert!(offered(&[1], drafts, PickerMode::Move, true).is_empty());
        assert!(offered(&[2], trash, PickerMode::Move, true).is_empty());
        assert_eq!(
            offered(&[1, 2], trash, PickerMode::Move, true),
            [Scope::Unified(StandardMailbox::Drafts), drafts]
        );
    }

    #[test]
    fn mail_moves_to_its_accounts_folders_and_then_to_the_others() {
        let targets = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert_eq!(
            labels(&targets),
            [
                "Work: Archive",
                "Work: Spam",
                "Work: Trash",
                "Work: Projects / Work",
                "Work: Projects / Work / 2024",
                "Work: Projects / 2024",
                "Home: Inbox",
                "Home: Travel",
            ],
            "not the list's own mailbox, Starred, Sent, Drafts or a container"
        );
        assert_eq!(targets[4].scope, Scope::Folder(22));
        assert_eq!(targets[4].depth, 2);

        // A folder named like the one shown is still another folder.
        let from_folder = targets_in(
            &sidebar(),
            &[1],
            Scope::Folder(23),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert!(from_folder.iter().any(|target| target.folder_id == 22));
        assert!(!from_folder.iter().any(|target| target.folder_id == 23));

        // Home's mail lists Home first, and Work's Inbox: it isn't in it.
        let home = targets_in(
            &sidebar(),
            &[2],
            Scope::Unified(StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert_eq!(labels(&home)[0], "Home: Travel");
        assert!(home.iter().any(|target| target.folder_id == 10));
        assert!(!home.iter().any(|target| target.folder_id == 40));

        // Nor is a folder that takes no mail, as in a shared mailbox.
        let mut mailboxes = sidebar();
        for mailbox in &mut mailboxes {
            mailbox.mail_rights.add = mailbox.folder_id != 10;
        }
        let home = targets_in(
            &mailboxes,
            &[2],
            Scope::Unified(StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert!(!home.iter().any(|target| target.folder_id == 10));
        assert!(home.iter().any(|target| target.folder_id == 22));
    }

    #[test]
    fn copies_go_to_other_accounts_or_within_one_that_keeps_mail_in_several() {
        let copies = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Copy,
            false,
            &not_jmap,
        );
        assert_eq!(labels(&copies), ["Home: Inbox", "Home: Travel"]);
        // The rows say whose folders they are.
        assert!(names_accounts(&copies, &[1]));
        let jmap = |account_id: i64| account_id == 1;
        let within = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Copy,
            false,
            &jmap,
        );
        assert_eq!(within.len(), 8);
    }

    #[test]
    fn mail_of_several_accounts_moves_to_unified_mailboxes_too() {
        let targets = targets_in(
            &sidebar(),
            &[1, 2],
            Scope::Unified(StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert_eq!(
            targets[..3]
                .iter()
                .map(|target| target.scope)
                .collect::<Vec<_>>(),
            [
                Scope::Unified(StandardMailbox::Archive),
                Scope::Unified(StandardMailbox::Spam),
                Scope::Unified(StandardMailbox::Trash),
            ]
        );
        // Each account's mail is in its own Inbox, but not in the other's.
        let inboxes = targets.iter().filter(|target| target.kind == "inbox");
        assert_eq!(
            inboxes.map(|target| target.account_id).collect::<Vec<_>>(),
            [1, 2]
        );
        // The mail's own accounts come before any other.
        let mut mailboxes = sidebar();
        mailboxes.push(entry(3, Scope::Folder(51), 51, -1, 0, "Kept"));
        let mut accounts = targets_in(
            &mailboxes,
            &[1, 3],
            Scope::Unified(StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        )
        .into_iter()
        .map(|target| target.account_id)
        .collect::<Vec<_>>();
        accounts.dedup();
        assert_eq!(accounts, [-1, 1, 3, 2]);
        let important = targets_in(
            &sidebar(),
            &[1],
            Scope::Important,
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert!(!important.iter().any(|target| target.folder_id == 10));
    }

    #[test]
    fn drafts_move_within_their_account() {
        let targets = |accounts: &[i64], viewed| {
            let mut targets = targets_in(
                &sidebar(),
                accounts,
                viewed,
                PickerMode::Move,
                true,
                &not_jmap,
            );
            keep_for_drafts(&mut targets, accounts, true);
            targets
        };
        let one = targets(&[1], account(1, StandardMailbox::Drafts));
        assert!(one.iter().any(|target| target.folder_id == 14));
        assert!(one.iter().all(|target| target.account_id == 1));
        let elsewhere = |target: &MoveTarget| matches!(target.kind, "archive" | "spam" | "drafts");
        assert!(!one.iter().any(elsewhere));
        let both = targets(&[1, 2], Scope::Unified(StandardMailbox::Drafts));
        assert!(!both.is_empty());
        assert!(both.iter().all(|target| target.account_id < 0));
        assert!(!both.iter().any(elsewhere));
        // One that somebody moved to a folder is mail like any other there.
        let mut filed = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Drafts),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        keep_for_drafts(&mut filed, &[1], false);
        assert!(filed.iter().any(elsewhere));

        let row = |label: &str| MailMessage {
            label: label.into(),
            ..MailMessage::default()
        };
        assert!(are_drafts(&[row("DRAFT"), row("DRAFT")]));
        // A conversation of nothing else, in another list than Drafts.
        let alone = MailMessage {
            rights: RowRights::ALL.for_drafts(false),
            ..row("MAIL")
        };
        assert!(are_drafts(&[alone]));
        assert!(!are_drafts(&[row("DRAFT"), row("MAIL")]));
        assert!(!are_drafts(&[]));
    }

    #[test]
    fn recent_folders_come_first_and_search_finds_names_locations_and_accounts() {
        let targets = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        let named = names_accounts(&targets, &[1]);
        assert!(named, "Home's folders are listed too");
        let shown = |rows: Vec<PickerRow>| {
            slint_rows(&targets, rows, None, named)
                .into_iter()
                .map(|row| match (row.key, row.detail.as_str()) {
                    (-1, _) => format!("[{} {}]", row.kind, row.label).replace(" ]", "]"),
                    (_, "") => format!("{}{}", "  ".repeat(row.depth as usize), row.label),
                    (_, detail) => format!("{} ({detail})", row.label),
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(
            shown(picker_rows(&targets, &[], "", named, false, None)),
            [
                "[account Work]",
                "Archive",
                "Spam",
                "Trash",
                "  Work",
                "    2024",
                "  2024",
                "[account Home]",
                "Inbox",
                "Travel",
            ]
        );
        // Recent folders that are no destination now are left out: the
        // inbox shown, a folder deleted since.
        assert_eq!(
            shown(picker_rows(
                &targets,
                &[41, 23, 10, 99],
                "",
                named,
                false,
                None
            ))[..4],
            [
                "[recent]",
                "Travel (Home)",
                "2024 (Projects · Work)",
                "[account Work]",
            ]
        );
        let many = [12, 13, 14, 21, 22, 23];
        assert_eq!(
            picker_rows(&targets, &many, "", named, false, None)
                .iter()
                .take_while(|row| !matches!(row, PickerRow::Account(_)))
                .count(),
            1 + RECENT_TARGETS
        );
        assert_eq!(
            shown(picker_rows(&targets, &[], " 2024 ", named, false, None)),
            ["2024 (Projects / Work · Work)", "2024 (Projects · Work)"]
        );
        assert_eq!(
            shown(picker_rows(&targets, &[], "home", named, false, None)),
            ["Inbox (Home)", "Travel (Home)"]
        );
        for query in [
            "projects 2024 work",
            "WORK  2024 pro",
            "projects / work / 2024",
        ] {
            assert_eq!(
                shown(picker_rows(&targets, &[], query, named, false, None)),
                ["2024 (Projects / Work · Work)", "2024 (Projects · Work)"],
                "{query}"
            );
        }
        assert_eq!(
            shown(picker_rows(
                &targets,
                &[],
                "travel home",
                named,
                false,
                None
            )),
            ["Travel (Home)"]
        );
        // Every word counts, and accounts only where rows name them.
        for (query, named) in [
            ("travel 2024", true),
            ("travel work", true),
            ("travel home", false),
        ] {
            assert!(
                picker_rows(&targets, &[], query, named, false, None).is_empty(),
                "{query}"
            );
        }
        assert!(picker_rows(&targets, &[], "nothing like it", named, false, None).is_empty());

        // One account's folders need no names, but a heading for the rest.
        let one = targets_in(
            &sidebar()[..12],
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert!(!names_accounts(&one, &[1]));
        let rows = slint_rows(
            &one,
            picker_rows(&one, &[23], "", false, false, None),
            None,
            false,
        );
        assert_eq!(rows[0].kind, "recent");
        assert_eq!(rows[1].detail, "Projects");
        assert_eq!(rows[2].kind, "folders");
    }

    #[test]
    fn a_new_folder_on_this_device_follows_its_folders_or_starts_them() {
        // Desktops offer one for a move, and for a copy of mail that isn't
        // kept on this device already.
        assert_eq!(
            offers_device_folder(PickerMode::Move, &[1, 3], Some(3)),
            cfg!(desktop)
        );
        assert_eq!(
            offers_device_folder(PickerMode::Copy, &[1], None),
            cfg!(desktop)
        );
        assert_eq!(
            offers_device_folder(PickerMode::Copy, &[1], Some(3)),
            cfg!(desktop)
        );
        assert!(!offers_device_folder(PickerMode::Copy, &[1, 3], Some(3)));

        let shown = |targets: &[MoveTarget], rows: Vec<PickerRow>| {
            slint_rows(targets, rows, Some(3), true)
                .into_iter()
                .map(|row| match row.kind.as_str() {
                    "new-folder" => "New folder…".to_owned(),
                    kind if row.key < 0 => format!("[{kind}]"),
                    _ => row.label.to_string(),
                })
                .collect::<Vec<_>>()
        };

        // With nothing kept there yet, it starts a group of its own, last,
        // and its key is past every destination's.
        let targets = targets_in(
            &sidebar(),
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        let rows = shown(&targets, picker_rows(&targets, &[23], "", true, true, None));
        assert_eq!(
            rows[rows.len() - 4..],
            ["Inbox", "Travel", "[device]", "New folder…"]
        );
        let last = slint_rows(
            &targets,
            picker_rows(&targets, &[], "", true, true, None),
            None,
            true,
        )
        .pop()
        .unwrap();
        assert_eq!(last.key, i32::try_from(targets.len()).unwrap());
        // A search lists folders only.
        assert!(
            !picker_rows(&targets, &[], "2024", true, true, None)
                .contains(&PickerRow::NewDeviceFolder)
        );

        // Then it follows the folders kept there: last for other mail,
        // first for their own, and never among the recent ones.
        let mut kept = sidebar();
        kept.extend([
            entry(3, Scope::Folder(51), 51, -1, 0, "Kept"),
            entry(3, account(3, StandardMailbox::Trash), 52, -1, 0, "Trash"),
        ]);
        let targets = targets_in(
            &kept,
            &[1],
            account(1, StandardMailbox::Inbox),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        let rows = shown(
            &targets,
            picker_rows(&targets, &[51], "", true, true, Some(3)),
        );
        assert_eq!(rows[..2], ["[recent]", "Kept"]);
        assert_eq!(
            rows[rows.len() - 4..],
            ["[device]", "Kept", "Trash", "New folder…"]
        );
        let own = targets_in(
            &kept,
            &[3],
            Scope::Folder(51),
            PickerMode::Move,
            false,
            &not_jmap,
        );
        assert_eq!(
            shown(&own, picker_rows(&own, &[], "", true, true, Some(3)))[..4],
            ["[device]", "Trash", "New folder…", "[account]"]
        );
    }

    #[test]
    fn a_finished_transfer_says_what_became_of_it() {
        let report = |moved, copied, present, failed| TransferReport {
            moved,
            copied,
            present,
            failed,
            error: (failed > 0).then(|| "refused".to_owned()),
        };
        assert_eq!(
            transfer_message(&report(2, 0, 1, 0)).english(),
            "Moved 2 messages to the other account."
        );
        assert_eq!(
            transfer_message(&report(0, 1, 0, 0)).english(),
            "Copied 1 messages to the other account."
        );
        assert_eq!(
            transfer_message(&report(0, 0, 3, 0)).english(),
            "The other account had 3 messages already."
        );
        assert_eq!(
            transfer_message(&report(1, 1, 0, 2)).english(),
            "Could not move or copy 2 messages: refused"
        );
    }
}
