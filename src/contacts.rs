//! Contact directory view-model and Slint model projection.

use crate::{
    AppWindow, ContactAccountRow, ContactEditor, ContactNameForm, ContactRow, ContactSidebarRow,
    ContactSidebarRowKind, I18n,
    avatar_tone::avatar_tone,
    date_format::{self, DateStyle},
    mail_render_projection::avatar_initials,
    paged_visible_count,
    ui_message::{AppWindowMessages, UiMessage},
};
use chrono::{Local, TimeZone};
use flectar_mail_core::{
    contact_name,
    models::{
        ContactName, ContactRecord, ContactRecordCursor, ContactRecordPage, ContactSharer,
        ContactSync, ContactsOf, NewContactsFor,
    },
};
use slint::{ComponentHandle, Model, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

/// Reads a contact with the parts of its name, which lists leave out. `None`
/// for one that no longer exists.
pub(crate) type ContactReader = Rc<dyn Fn(i64) -> Result<Option<ContactRecord>, String>>;

/// The address book a new contact goes to, by name. `None` when it stays on
/// this device.
pub(crate) type ContactDestination = Rc<dyn Fn(NewContactsFor) -> Option<String>>;

pub(crate) struct ContactDirectoryState {
    pub(crate) contacts: Vec<ContactRecord>,
    pub(crate) photos: HashMap<String, (slint::Image, slint::Image)>,
    pub(crate) rows: Rc<VecModel<ContactRow>>,
    pub(crate) sidebar_rows: Rc<crate::retained_model::RetainedModel<ContactSidebarRow>>,
    pub(crate) collapsed_sections: HashSet<String>,
    pub(crate) selected_id: Option<i64>,
    pub(crate) query: String,
    pub(crate) scope: String,
    pub(crate) page: usize,
    pub(crate) next_cursor: Option<ContactRecordCursor>,
    pub(crate) total_count: usize,
    pub(crate) favorite_count: usize,
    pub(crate) suggestion_count: usize,
    pub(crate) account_counts: HashMap<i64, usize>,
    /// Everyone who shares contacts with an account.
    pub(crate) sharers: Vec<ContactSharer>,
    pub(crate) editing_new: bool,
    pub(crate) using_core: bool,
    pub(crate) reader: Option<ContactReader>,
    pub(crate) destination: Option<ContactDestination>,
    /// The contact in the form as it was opened, a blank one with id 0 for a
    /// new contact.
    pub(crate) opened: Option<ContactRecord>,
    /// The full name in the form was typed, so it doesn't follow its parts.
    pub(crate) full_name_typed: bool,
    /// A name filled in from elsewhere, and the parts filled in with it.
    pub(crate) filled_name: Option<(String, ContactName)>,
    /// The contact in the form was deleted while it had unsaved changes, so
    /// saving adds it as a new one.
    pub(crate) deleted_meanwhile: bool,
}

impl ContactDirectoryState {
    pub(crate) fn new(contacts: Vec<ContactRecord>, using_core: bool) -> Self {
        Self {
            selected_id: contacts.first().map(|contact| contact.id),
            contacts,
            photos: HashMap::new(),
            rows: Rc::new(VecModel::default()),
            sidebar_rows: Rc::default(),
            collapsed_sections: HashSet::new(),
            query: String::new(),
            scope: "All contacts".to_owned(),
            page: 1,
            next_cursor: None,
            total_count: 0,
            favorite_count: 0,
            suggestion_count: 0,
            account_counts: HashMap::new(),
            sharers: Vec::new(),
            editing_new: false,
            using_core,
            reader: None,
            destination: None,
            opened: None,
            full_name_typed: false,
            filled_name: None,
            deleted_meanwhile: false,
        }
    }

    /// Empty the list to load it again. The contact in the form stays.
    pub(crate) fn begin_core_query(&mut self) {
        self.contacts.clear();
        self.page = 1;
        self.next_cursor = None;
        self.using_core = true;
    }

    /// Load the list again from its start, as contacts changed. It shows what
    /// it has until then.
    pub(crate) fn begin_core_reload(&mut self) {
        if !self.using_core {
            self.begin_core_query();
        }
        self.page = 1;
        self.next_cursor = None;
    }

    /// Leave the contact in the form, with whatever was changed in it.
    pub(crate) fn close_form(&mut self) {
        self.selected_id = None;
        self.editing_new = false;
        self.opened = None;
        self.full_name_typed = false;
        self.filled_name = None;
        self.deleted_meanwhile = false;
    }

    /// Whose section shows, which is whose a contact made there is to be, or
    /// `None` while everyone's contacts show.
    pub(crate) fn section(&self) -> Option<NewContactsFor> {
        let (account_id, shared_by) = match contacts_of(&self.scope)? {
            ContactsOf::Account(id) => (id, None),
            ContactsOf::Sharer(id) => {
                let sharer = self.sharers.iter().find(|sharer| sharer.id == id)?;
                (sharer.account_id, Some(id))
            }
        };
        Some(NewContactsFor {
            account_id,
            shared_by,
        })
    }

    /// Turns to everyone's contacts once whoever's section shows shares none
    /// any more, as `page` says.
    pub(crate) fn leaves_section(&mut self, page: &ContactRecordPage) -> bool {
        let Some(ContactsOf::Sharer(id)) = contacts_of(&self.scope) else {
            return false;
        };
        let gone = !page.sharers.iter().any(|sharer| sharer.id == id);
        if gone {
            self.scope = "All contacts".to_owned();
            self.begin_core_query();
        }
        gone
    }

    /// Whether the section that shows has `contact`. One made in someone
    /// else's is the account's own when none of their address books takes it.
    pub(crate) fn lists(&self, contact: &ContactRecord) -> bool {
        match contacts_of(&self.scope) {
            Some(ContactsOf::Sharer(id)) => contact.details.shared_by == Some(id),
            _ => true,
        }
    }

    fn read(&self, id: i64) -> Option<ContactRecord> {
        let listed = || {
            self.contacts
                .iter()
                .find(|contact| contact.id == id)
                .cloned()
        };
        match &self.reader {
            Some(reader) if self.using_core => reader(id).unwrap_or_else(|_| {
                // Without the parts of its name an edit could not be told
                // from what the contact has.
                let mut contact = listed()?;
                contact.details.read_only = true;
                Some(contact)
            }),
            _ => listed(),
        }
    }

    pub(crate) fn apply_core_page(
        &mut self,
        cursor: Option<&ContactRecordCursor>,
        page: ContactRecordPage,
    ) -> bool {
        if cursor.is_some() && self.next_cursor.as_ref() != cursor {
            return false;
        }
        if cursor.is_none() {
            self.contacts = page.records;
        } else {
            let mut known = self
                .contacts
                .iter()
                .map(|contact| contact.id)
                .collect::<std::collections::HashSet<_>>();
            self.contacts.extend(
                page.records
                    .into_iter()
                    .filter(|contact| known.insert(contact.id)),
            );
        }
        self.next_cursor = page.next_cursor;
        self.total_count = page.total_count;
        self.favorite_count = page.favorite_count;
        self.suggestion_count = page.suggestion_count;
        self.account_counts = page.account_counts.into_iter().collect();
        self.sharers = page.sharers;
        if self.selected_id.is_none() && !self.editing_new {
            self.selected_id = self.contacts.first().map(|contact| contact.id);
        }
        true
    }
}

fn contact_avatar_tone(contact: &ContactRecord) -> i32 {
    // The address keeps the color when the name is edited; a contact without
    // one keeps its id's.
    if contact.email.is_empty() {
        avatar_tone(&contact.id.to_string())
    } else {
        avatar_tone(&contact.email)
    }
}

fn record_initials(contact: &ContactRecord) -> String {
    let source = if contact.name.trim().is_empty() {
        contact.email.as_str()
    } else {
        contact.name.as_str()
    };
    let mut initials = source
        .split_whitespace()
        .filter_map(|part| part.chars().next())
        .take(2)
        .collect::<String>();
    if initials.is_empty() {
        initials.push('@');
    }
    initials.to_uppercase()
}

fn contact_last_interacted(app: &AppWindow, value: Option<i64>) -> String {
    let Some(value) = value else {
        return app.global::<I18n>().invoke_no_contact_history().into();
    };
    Local
        .timestamp_millis_opt(value)
        .single()
        .map(|time| {
            let date = date_format::current().date(DateStyle::Medium, time.date_naive());
            app.global::<I18n>()
                .invoke_last_contacted(date.into())
                .into()
        })
        .unwrap_or_else(|| {
            app.global::<I18n>()
                .invoke_contact_history_available()
                .into()
        })
}

fn contact_matches(contact: &ContactRecord, query: &str) -> bool {
    if query.split_whitespace().next().is_none() {
        return true;
    }
    let fields = [
        contact.name.as_str(),
        contact.email.as_str(),
        contact.phone.as_str(),
        contact.company.as_str(),
        contact.job_title.as_str(),
        contact.website.as_str(),
        contact.tags.as_str(),
        contact.postal_address.as_str(),
    ];
    let mut haystack = String::with_capacity(
        fields.iter().map(|field| field.len()).sum::<usize>() + fields.len() - 1,
    );
    for (index, field) in fields.into_iter().enumerate() {
        if index > 0 {
            haystack.push(' ');
        }
        haystack.push_str(field);
    }
    if haystack.is_ascii() {
        haystack.make_ascii_lowercase();
    } else {
        haystack = haystack.to_lowercase();
    }
    query
        .to_lowercase()
        .split_whitespace()
        .all(|token| haystack.contains(token))
}

/// Whose contacts a scope shows, or `None` for everyone's.
pub(crate) fn contacts_of(scope: &str) -> Option<ContactsOf> {
    let (kind, id) = scope.split_once(':')?;
    let id = id.parse().ok()?;
    match kind {
        "Account" => Some(ContactsOf::Account(id)),
        "Owner" => Some(ContactsOf::Sharer(id)),
        _ => None,
    }
}

fn contact_belongs_to_account(contact: &ContactRecord, account_id: i64) -> bool {
    contact.is_managed || contact.account_ids.contains(&account_id)
}

fn visible_contact_ids(directory: &ContactDirectoryState) -> Vec<i64> {
    if directory.using_core {
        return directory
            .contacts
            .iter()
            .map(|contact| contact.id)
            .collect();
    }
    directory
        .contacts
        .iter()
        .filter(|contact| {
            if directory.scope == "Favorites" {
                contact.is_managed && contact.is_favorite
            } else if directory.scope == "Suggestions" {
                !contact.is_managed
            } else if let Some(ContactsOf::Account(account_id)) = contacts_of(&directory.scope) {
                contact.is_managed && contact_belongs_to_account(contact, account_id)
            } else {
                contact.is_managed
            }
        })
        .filter(|contact| contact_matches(contact, &directory.query))
        .map(|contact| contact.id)
        .collect()
}

pub(crate) fn apply_contact_rows(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let directory = state.borrow();
    let visible = visible_contact_ids(&directory);
    let shown_count = if directory.using_core {
        visible.len()
    } else {
        paged_visible_count(directory.page, visible.len())
    };
    let rows = visible
        .iter()
        .take(shown_count)
        .filter_map(|id| directory.contacts.iter().find(|contact| contact.id == *id))
        .filter_map(|contact| {
            Some(ContactRow {
                id: i32::try_from(contact.id).ok()?,
                name: contact.name.clone().into(),
                email: contact.email.clone().into(),
                initials: record_initials(contact).into(),
                avatar_tone: contact_avatar_tone(contact),
                avatar: contact
                    .details
                    .photo_hash
                    .as_ref()
                    .and_then(|h| directory.photos.get(h))
                    .map(|p| p.0.clone())
                    .unwrap_or_default(),
                has_avatar: app.get_show_avatars()
                    && contact
                        .details
                        .photo_hash
                        .as_ref()
                        .is_some_and(|h| directory.photos.contains_key(h)),
                source: contact.details.source.clone().unwrap_or_default().into(),
                company: contact.company.clone().into(),
                detail: match (contact.company.is_empty(), contact.job_title.is_empty()) {
                    (false, false) => format!("{} · {}", contact.company, contact.job_title),
                    (false, true) => contact.company.clone(),
                    (true, false) => contact.job_title.clone(),
                    (true, true) => contact.details.source.clone().unwrap_or_default(),
                }
                .into(),
                last_contacted: contact_last_interacted(app, contact.last_interacted).into(),
                favorite: contact.is_favorite,
                suggested: !contact.is_managed,
                selected: directory.selected_id == Some(contact.id) && !directory.editing_new,
            })
        })
        .collect::<Vec<_>>();
    crate::reconcile_model_rows(&directory.rows, rows, |row| row.id);
    let account_rows = contact_account_rows(app, &directory);
    app.set_contact_scope(directory.scope.clone().into());
    app.set_contact_search_query(directory.query.clone().into());
    let total_count = if directory.using_core {
        directory.total_count
    } else {
        directory.contacts.len()
    };
    let favorite_count = if directory.using_core {
        directory.favorite_count
    } else {
        directory
            .contacts
            .iter()
            .filter(|contact| contact.is_favorite)
            .count()
    };
    app.set_contact_total_count(total_count.min(i32::MAX as usize) as i32);
    app.set_contact_favorite_count(favorite_count.min(i32::MAX as usize) as i32);
    let suggestion_count = if directory.using_core {
        directory.suggestion_count
    } else {
        directory
            .contacts
            .iter()
            .filter(|contact| !contact.is_managed)
            .count()
    };
    app.set_contact_suggestion_count(suggestion_count.min(i32::MAX as usize) as i32);
    app.set_contact_can_load_more(if directory.using_core {
        directory.next_cursor.is_some()
    } else {
        shown_count < visible.len()
    });
    let sidebar_rows = make_contact_sidebar_rows(account_rows, &directory.collapsed_sections);
    let sidebar_model = Rc::clone(&directory.sidebar_rows);
    drop(directory);
    sidebar_model.reconcile_by(sidebar_rows, |row| row.key.clone(), same_sidebar_row);
}

fn show_name_parts(app: &AppWindow, full: &str, parts: &ContactName) {
    let form = app.global::<ContactNameForm>();
    form.set_prefix(parts.prefix.as_str().into());
    form.set_given(parts.given.as_str().into());
    form.set_middle(parts.middle.as_str().into());
    form.set_surname(parts.surname.as_str().into());
    form.set_second_surname(parts.second_surname.as_str().into());
    form.set_suffix(parts.suffix.as_str().into());
    form.set_has_prefix(!parts.prefix.is_empty());
    form.set_has_middle(!parts.middle.is_empty());
    form.set_has_second_surname(!parts.second_surname.is_empty());
    form.set_has_suffix(!parts.suffix.is_empty());
    form.set_has_full(contact_name::says_more(full, parts));
    app.set_contact_name(full.into());
}

fn name_parts(app: &AppWindow) -> ContactName {
    let form = app.global::<ContactNameForm>();
    ContactName {
        prefix: form.get_prefix().into(),
        given: form.get_given().into(),
        middle: form.get_middle().into(),
        surname: form.get_surname().into(),
        second_surname: form.get_second_surname().into(),
        suffix: form.get_suffix().into(),
    }
    .trimmed()
}

/// Keep the full name in step with its parts, until it is typed itself.
pub(crate) fn install_name_form(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let form = app.global::<ContactNameForm>();
    let weak = app.as_weak();
    let directory = Rc::clone(state);
    form.on_part_edited(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let directory = directory.borrow();
        if directory.full_name_typed {
            return;
        }
        let (full, parts) = directory.filled_name.clone().unwrap_or_else(|| {
            directory
                .opened
                .as_ref()
                .map_or_else(Default::default, |opened| {
                    (
                        opened.name.clone(),
                        opened.details.name_parts.clone().unwrap_or_default(),
                    )
                })
        });
        app.set_contact_name(contact_name::follow(&full, &parts, &name_parts(&app)).into());
    });
    let weak = app.as_weak();
    let directory = Rc::clone(state);
    form.on_full_edited(move || {
        if let Some(app) = weak.upgrade() {
            // Emptied, it follows its parts again.
            directory.borrow_mut().full_name_typed = !app.get_contact_name().trim().is_empty();
        }
    });
}

/// Fill in the name of someone found elsewhere, with the parts it has there
/// or else the ones it suggests.
pub(crate) fn fill_in_name(
    app: &AppWindow,
    state: &Rc<RefCell<ContactDirectoryState>>,
    name: &str,
    parts: ContactName,
) {
    let parts = if parts.is_empty() {
        contact_name::suggest(name).unwrap_or_default()
    } else {
        parts
    };
    let name = if name.is_empty() {
        contact_name::full_name(&parts)
    } else {
        name.to_owned()
    };
    show_name_parts(app, &name, &parts);
    state.borrow_mut().filled_name = Some((name, parts));
}

/// Open a blank form for a new contact, which stays on this device unless it
/// is for someone.
pub(crate) fn open_new_contact(
    app: &AppWindow,
    directory: &mut ContactDirectoryState,
    new: Option<NewContactsFor>,
) {
    clear_contact_form(app);
    directory.close_form();
    directory.editing_new = true;
    directory.opened = Some(ContactRecord {
        details: flectar_mail_core::models::ContactDetails {
            name_parts: Some(ContactName::default()),
            shared_by: new.and_then(|new| new.shared_by),
            ..Default::default()
        },
        id: 0,
        name: String::new(),
        email: String::new(),
        phone: String::new(),
        company: String::new(),
        job_title: String::new(),
        website: String::new(),
        birthday: String::new(),
        postal_address: String::new(),
        notes: String::new(),
        tags: String::new(),
        is_favorite: false,
        interactions: 0,
        last_interacted: None,
        account_ids: new.iter().map(|new| new.account_id).collect(),
        is_managed: true,
    });
}

pub(crate) fn clear_contact_form(app: &AppWindow) {
    show_name_parts(app, "", &ContactName::default());
    app.set_contact_emails(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::ContactValueRow::default(),
    ])));
    app.set_contact_phones(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::ContactValueRow::default(),
    ])));
    app.set_contact_id(0);
    app.set_contact_read_only(false);
    app.set_contact_source("".into());
    app.set_contact_in_shared_address_book(false);
    app.set_contact_sync(crate::ContactSyncState::Local);
    app.set_contact_sync_detail("".into());
    app.set_contact_has_photo(false);
    app.set_contact_photo(Default::default());
    app.set_contact_company("".into());
    app.set_contact_job_title("".into());
    app.set_contact_website("".into());
    app.set_contact_birthday("".into());
    app.set_contact_address("".into());
    app.set_contact_notes("".into());
    app.set_contact_tags("".into());
    app.set_contact_favorite(false);
    app.set_contact_is_suggested(false);
    app.set_contact_initials("?".into());
    app.set_contact_avatar_tone(-1);
    app.set_contact_interactions(app.global::<I18n>().invoke_new_contact_entry());
    app.set_contact_last_interacted("".into());
}

pub(crate) fn contact_values(
    model: slint::ModelRc<crate::ContactValueRow>,
) -> Vec<flectar_mail_core::models::ContactValue> {
    model
        .iter()
        .filter(|r| !r.value.trim().is_empty())
        .map(|r| flectar_mail_core::models::ContactValue {
            key: r.key.to_string(),
            value: r.value.trim().to_owned(),
            label: r.label.trim().to_owned(),
            preference: if r.preference <= 0 {
                100
            } else {
                r.preference.min(100) as u8
            },
        })
        .collect()
}

fn editable_values(
    values: &[flectar_mail_core::models::ContactValue],
    primary: &str,
) -> Vec<flectar_mail_core::models::ContactValue> {
    if values.is_empty() && !primary.is_empty() {
        vec![flectar_mail_core::models::ContactValue {
            value: primary.into(),
            preference: 100,
            ..Default::default()
        }]
    } else {
        values.to_vec()
    }
}

fn contact_sync_state(sync: &ContactSync) -> (crate::ContactSyncState, &str) {
    use crate::ContactSyncState as State;
    match sync {
        ContactSync::Local => (State::Local, ""),
        ContactSync::Detached => (State::Detached, ""),
        ContactSync::Synced => (State::Synced, ""),
        ContactSync::Pending => (State::Pending, ""),
        ContactSync::Conflict => (State::Conflict, ""),
        ContactSync::Unavailable => (State::Unavailable, ""),
        ContactSync::Failed(detail) => (State::Failed, detail),
    }
}

fn apply_contact_form(app: &AppWindow, contact: &ContactRecord) {
    let rows = |values: &[flectar_mail_core::models::ContactValue], primary: &str| {
        let mut rows = values
            .iter()
            .map(|v| crate::ContactValueRow {
                key: v.key.clone().into(),
                value: v.value.clone().into(),
                label: v.label.clone().into(),
                preference: i32::from(v.preference),
            })
            .collect::<Vec<_>>();
        if rows.is_empty() {
            rows.push(crate::ContactValueRow {
                value: primary.into(),
                ..Default::default()
            });
        }
        slint::ModelRc::new(slint::VecModel::from(rows))
    };
    app.set_contact_emails(rows(&contact.details.emails, &contact.email));
    app.set_contact_phones(rows(&contact.details.phones, &contact.phone));
    app.set_contact_id(i32::try_from(contact.id).unwrap_or(i32::MAX));
    app.set_contact_read_only(contact.details.read_only);
    app.set_contact_source(contact.details.source.clone().unwrap_or_default().into());
    app.set_contact_in_shared_address_book(contact.details.shared_in);
    let (sync, detail) = contact_sync_state(&contact.details.sync);
    app.set_contact_sync(sync);
    app.set_contact_sync_detail(detail.into());
    show_name_parts(
        app,
        &contact.name,
        contact
            .details
            .name_parts
            .as_ref()
            .unwrap_or(&ContactName::default()),
    );
    app.set_contact_company(contact.company.clone().into());
    app.set_contact_job_title(contact.job_title.clone().into());
    app.set_contact_website(contact.website.clone().into());
    app.set_contact_birthday(contact.birthday.clone().into());
    app.set_contact_address(contact.postal_address.clone().into());
    app.set_contact_notes(contact.notes.clone().into());
    app.set_contact_tags(contact.tags.clone().into());
    app.set_contact_favorite(contact.is_favorite);
    app.set_contact_is_suggested(!contact.is_managed);
    app.set_contact_initials(record_initials(contact).into());
    app.set_contact_avatar_tone(contact_avatar_tone(contact));
    app.set_contact_interactions(
        app.global::<I18n>()
            .invoke_interaction_count(contact.interactions as i32),
    );
    app.set_contact_last_interacted(contact_last_interacted(app, contact.last_interacted).into());
    app.set_contact_has_selection(true);
}

/// A contact as the form shows it when it opens. Someone who isn't saved yet
/// gets the first and last name that their name suggests.
fn as_opened(mut contact: ContactRecord) -> ContactRecord {
    contact.details.name_parts.get_or_insert_default();
    contact.details.emails = editable_values(&contact.details.emails, &contact.email);
    contact.details.phones = editable_values(&contact.details.phones, &contact.phone);
    contact.clear_stand_in_name();
    if !contact.is_managed
        && let Some(parts) = &mut contact.details.name_parts
        && parts.is_empty()
        && let Some(suggested) = contact_name::suggest(&contact.name)
    {
        *parts = suggested;
    }
    contact
}

/// The opened contact with what the form holds now.
pub(crate) fn form_record(app: &AppWindow, opened: &ContactRecord) -> ContactRecord {
    let text = |value: slint::SharedString| value.trim().to_owned();
    let mut record = opened.clone();
    record.name = text(app.get_contact_name());
    record.details.name_parts = Some(name_parts(app));
    record.company = text(app.get_contact_company());
    record.job_title = text(app.get_contact_job_title());
    record.website = text(app.get_contact_website());
    record.birthday = text(app.get_contact_birthday());
    record.postal_address = text(app.get_contact_address());
    record.notes = text(app.get_contact_notes());
    record.tags = text(app.get_contact_tags());
    record.is_favorite = app.get_contact_favorite();
    record.details.emails = contact_values(app.get_contact_emails());
    record.details.phones = contact_values(app.get_contact_phones());
    record
}

/// Whether the form holds changes that haven't been saved. Nothing may
/// discard them without asking.
pub(crate) fn has_unsaved_edits(app: &AppWindow, state: &ContactDirectoryState) -> bool {
    state
        .opened
        .as_ref()
        .is_some_and(|opened| form_record(app, opened) != *opened)
}

/// Keep the editor's source record while it has unsaved input.
pub(crate) fn release_directory(app: &AppWindow, state: &mut ContactDirectoryState) -> bool {
    if has_unsaved_edits(app, state) {
        return false;
    }
    state.contacts = Vec::new();
    state.photos.clear();
    state.rows.set_vec(Vec::new());
    state.next_cursor = None;
    true
}

/// What the form says once the list has loaded.
pub(crate) fn standing_status(state: &ContactDirectoryState) -> UiMessage {
    if state.deleted_meanwhile {
        UiMessage::plain("This contact was deleted meanwhile. Save it to add it as a new contact.")
    } else {
        UiMessage::EMPTY
    }
}

/// Name the address book that saving puts the new contact in the form in.
pub(crate) fn show_destination(app: &AppWindow, directory: &ContactDirectoryState) {
    let new = directory
        .opened
        .as_ref()
        .and_then(|new| match new.account_ids[..] {
            [account_id] => Some(NewContactsFor {
                account_id,
                shared_by: new.details.shared_by,
            }),
            _ => None,
        });
    let destination = match (new, &directory.destination) {
        (Some(new), Some(destination)) => destination(new),
        _ => None,
    };
    app.set_contact_source(destination.unwrap_or_default().into());
}

/// The contact in the form is gone, and what was typed into it is not:
/// saving adds it as a new contact.
pub(crate) fn keep_as_new_contact(app: &AppWindow, directory: &mut ContactDirectoryState) {
    let Some(opened) = &mut directory.opened else {
        return;
    };
    opened.id = 0;
    opened.details.revision = 0;
    opened.details.photo_hash = None;
    opened.details.read_only = false;
    opened.details.sync = ContactSync::Local;
    // Its address book may have gone with its account.
    let accounts = app.get_connected_accounts();
    let account_left = accounts
        .iter()
        .any(|account| opened.account_ids.contains(&i64::from(account.id)));
    if !account_left {
        opened.account_ids.clear();
    }
    show_destination(app, directory);
    app.set_contact_id(0);
    app.set_contact_read_only(false);
    app.set_contact_sync(crate::ContactSyncState::Local);
    app.set_contact_sync_detail("".into());
    app.set_contact_has_photo(false);
    directory.selected_id = None;
    directory.editing_new = true;
    directory.deleted_meanwhile = true;
    app.set_contact_save_status(standing_status(directory));
}

/// The list loads again under a form with unsaved changes, which stay. Only
/// where the contact stands with its address book shows anew. A suggestion has
/// no such place, and saving it makes a new contact whether it is still there
/// or not.
fn refresh_changed_form(app: &AppWindow, directory: &mut ContactDirectoryState) {
    let Some(id) = directory
        .opened
        .as_ref()
        .map(|opened| opened.id)
        .filter(|id| *id > 0 && directory.using_core)
    else {
        return;
    };
    let current = directory.reader.as_ref().map(|reader| reader(id));
    match current {
        Some(Ok(Some(contact))) => {
            app.set_contact_read_only(contact.details.read_only);
            app.set_contact_source(contact.details.source.unwrap_or_default().into());
            app.set_contact_in_shared_address_book(contact.details.shared_in);
            let (sync, detail) = contact_sync_state(&contact.details.sync);
            app.set_contact_sync(sync);
            app.set_contact_sync_detail(detail.into());
        }
        Some(Ok(None)) => keep_as_new_contact(app, directory),
        // It couldn't be read now, which says nothing about it.
        Some(Err(_)) | None => {}
    }
}

/// Show the directory, and the chosen contact in the form. A form with
/// unsaved changes keeps them.
pub(crate) fn apply_contact_directory(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let selected = {
        let mut directory = state.borrow_mut();
        let directory = &mut *directory;
        if directory.editing_new {
            // What changed may be the address book it goes to.
            show_destination(app, directory);
            None
        } else if has_unsaved_edits(app, directory) {
            refresh_changed_form(app, directory);
            None
        } else {
            let visible = visible_contact_ids(directory);
            // The open contact stays while the list loads again, and when
            // it is further down than the list goes or no longer in it.
            let mut selected = directory
                .selected_id
                .filter(|id| directory.using_core || visible.contains(id))
                .and_then(|id| directory.read(id));
            if selected.is_none() {
                selected = visible.first().and_then(|id| directory.read(*id));
            }
            directory.close_form();
            directory.selected_id = selected.as_ref().map(|contact| contact.id);
            Some(selected)
        }
    };
    apply_contact_rows(app, state);
    let Some(selected) = selected else {
        app.set_contact_has_selection(true);
        return;
    };
    let mut directory = state.borrow_mut();
    if let Some(contact) = selected.map(as_opened) {
        apply_contact_form(app, &contact);
        directory.opened = Some(form_record(app, &contact));
        let photo = contact
            .details
            .photo_hash
            .as_ref()
            .and_then(|h| directory.photos.get(h));
        app.set_contact_has_photo(app.get_show_avatars() && photo.is_some());
        app.set_contact_photo(photo.map(|p| p.1.clone()).unwrap_or_default());
    } else {
        clear_contact_form(app);
        app.set_contact_has_selection(false);
    }
}

/// Open contact `id` of the list in the form. Returns false when it no longer
/// exists, as the list shows what it had while it loads again, and opens the
/// first one then.
pub(crate) fn select_contact(
    app: &AppWindow,
    state: &Rc<RefCell<ContactDirectoryState>>,
    id: i64,
) -> bool {
    {
        let mut directory = state.borrow_mut();
        directory.close_form();
        directory.selected_id = Some(id);
    }
    app.set_contact_save_status(UiMessage::EMPTY);
    apply_contact_directory(app, state);
    state.borrow().selected_id == Some(id)
}

/// Answer the form's questions about unsaved changes.
pub(crate) fn install_editor(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let editor = app.global::<ContactEditor>();
    let weak = app.as_weak();
    let directory = Rc::clone(state);
    editor.on_unsaved(move || {
        weak.upgrade()
            .is_some_and(|app| has_unsaved_edits(&app, &directory.borrow()))
    });
    let weak = app.as_weak();
    let directory = Rc::clone(state);
    editor.on_discard(move || {
        if let Some(app) = weak.upgrade() {
            discard_changes(&app, &directory);
        }
    });
}

/// Show the contact in the form as it is saved, or what was there before a
/// new one.
fn discard_changes(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    {
        let mut directory = state.borrow_mut();
        let selected = directory.selected_id;
        directory.close_form();
        directory.selected_id = selected;
    }
    app.set_contact_save_status(UiMessage::EMPTY);
    apply_contact_directory(app, state);
}

/// The accounts, each before everyone who shares contacts with it.
fn contact_account_rows(
    app: &AppWindow,
    directory: &ContactDirectoryState,
) -> Vec<ContactAccountRow> {
    // Index local counts once, rather than scanning all contacts per account.
    let mut local_counts = HashMap::<i64, usize>::new();
    let mut managed_count = 0;
    if !directory.using_core {
        for contact in &directory.contacts {
            if contact.is_managed {
                managed_count += 1;
            } else {
                for id in contact.account_ids.iter().copied().collect::<HashSet<_>>() {
                    *local_counts.entry(id).or_default() += 1;
                }
            }
        }
    }
    let mut rows = Vec::new();
    for account in app.get_connected_accounts().iter() {
        let account_id = i64::from(account.id);
        let scope = format!("Account:{account_id}");
        let count = if directory.using_core {
            directory
                .account_counts
                .get(&account_id)
                .copied()
                .unwrap_or_default()
        } else {
            local_counts.get(&account_id).copied().unwrap_or_default() + managed_count
        };
        rows.push(ContactAccountRow {
            selected: directory.scope == scope,
            scope: scope.into(),
            name: account.name,
            email: account.email,
            initials: account.initials,
            avatar_tone: account.avatar_tone,
            avatar: account.avatar_small,
            has_avatar: account.has_avatar,
            count: count_shown(count),
        });
        let theirs = directory
            .sharers
            .iter()
            .filter(|sharer| sharer.account_id == account_id);
        rows.extend(theirs.map(|sharer| sharer_row(sharer, &directory.scope)));
    }
    rows
}

/// The number beside a section's contacts, or "" for none.
fn count_shown(count: usize) -> slint::SharedString {
    match count {
        0 => Default::default(),
        count => count.to_string().into(),
    }
}

/// Someone who shares contacts with an account, as the calendar's sidebar
/// shows whoever shares calendars. The address is left out where it's all
/// that is known as their name.
fn sharer_row(sharer: &ContactSharer, shown: &str) -> ContactAccountRow {
    let owner = &sharer.owner;
    let address = owner.address.as_deref().unwrap_or(&owner.name);
    let scope = format!("Owner:{}", sharer.id);
    ContactAccountRow {
        selected: shown == scope,
        scope: scope.into(),
        name: owner.name.as_str().into(),
        email: if address == owner.name { "" } else { address }.into(),
        initials: avatar_initials(&owner.name).into(),
        avatar_tone: avatar_tone(address),
        avatar: Default::default(),
        has_avatar: false,
        count: count_shown(sharer.count),
    }
}

pub(crate) fn refresh_contact_sidebar(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let directory = state.borrow();
    let accounts = contact_account_rows(app, &directory);
    let rows = make_contact_sidebar_rows(accounts, &directory.collapsed_sections);
    let model = Rc::clone(&directory.sidebar_rows);
    drop(directory);
    model.reconcile_by(rows, |row| row.key.clone(), same_sidebar_row);
}

fn make_contact_sidebar_rows(
    accounts: Vec<ContactAccountRow>,
    collapsed: &HashSet<String>,
) -> Vec<ContactSidebarRow> {
    use ContactSidebarRowKind as Kind;
    let row = |kind, key: &str| ContactSidebarRow {
        kind,
        key: key.into(),
        open: !collapsed.contains(key),
        ..Default::default()
    };
    // As in Mail, the unified rows sit under their group's label.
    let mut rows = vec![
        row(Kind::UnifiedHeading, "unified-heading"),
        row(Kind::All, "all"),
        row(Kind::Favorites, "favorites"),
        row(Kind::Suggestions, "suggestions"),
    ];
    if !accounts.is_empty() {
        rows.push(row(Kind::AccountsHeading, "accounts-heading"));
    }
    for account in accounts {
        let key = account.scope.to_string();
        let open = !collapsed.contains(&key);
        rows.push(ContactSidebarRow {
            account: account.clone(),
            ..row(Kind::Account, &key)
        });
        if open {
            rows.push(ContactSidebarRow {
                account,
                ..row(Kind::Contacts, &format!("contacts:{}", key))
            });
        }
    }
    rows
}

fn same_sidebar_row(a: &ContactSidebarRow, b: &ContactSidebarRow) -> bool {
    let ContactAccountRow {
        scope,
        name,
        email,
        initials,
        avatar_tone,
        avatar,
        has_avatar,
        count,
        selected,
    } = &a.account;
    let other = &b.account;
    a.key == b.key
        && a.kind == b.kind
        && a.open == b.open
        && *scope == other.scope
        && *name == other.name
        && *email == other.email
        && *initials == other.initials
        && *avatar_tone == other.avatar_tone
        && *has_avatar == other.has_avatar
        && *count == other.count
        && *selected == other.selected
        && (!has_avatar || *avatar == other.avatar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::ShareOwner;

    /// New contacts of the account's own.
    const FOR_ACCOUNT: NewContactsFor = NewContactsFor {
        account_id: 1,
        shared_by: None,
    };

    fn contact(email: &str) -> ContactRecord {
        ContactRecord {
            details: Default::default(),
            id: 1,
            name: "Example Person".to_owned(),
            email: email.to_owned(),
            phone: String::new(),
            company: String::new(),
            job_title: String::new(),
            website: String::new(),
            birthday: String::new(),
            postal_address: String::new(),
            notes: String::new(),
            tags: String::new(),
            is_favorite: false,
            interactions: 0,
            last_interacted: None,
            account_ids: Vec::new(),
            is_managed: false,
        }
    }

    fn cursor(id: i64) -> ContactRecordCursor {
        ContactRecordCursor {
            is_favorite: false,
            sort_name: format!("Person {id}"),
            email: format!("person-{id}@example.com"),
            id,
        }
    }

    fn page(start: i64, count: i64, next_cursor: Option<ContactRecordCursor>) -> ContactRecordPage {
        ContactRecordPage {
            records: (start..start + count)
                .map(|id| {
                    let mut record = contact(&format!("person-{id}@example.com"));
                    record.id = id;
                    record
                })
                .collect(),
            next_cursor,
            total_count: 61,
            favorite_count: 0,
            suggestion_count: 0,
            account_counts: vec![(1, 61)],
            sharers: Vec::new(),
        }
    }

    #[test]
    fn sidebar_expansion_uses_account_ids_and_ignores_missing_avatar_images() {
        use ContactSidebarRowKind as Kind;
        let accounts = vec![
            ContactAccountRow {
                scope: "Account:1".into(),
                name: "Same name".into(),
                ..Default::default()
            },
            ContactAccountRow {
                scope: "Account:2".into(),
                name: "Same name".into(),
                ..Default::default()
            },
        ];
        let collapsed = HashSet::from(["Account:1".to_owned()]);
        let rows = make_contact_sidebar_rows(accounts.clone(), &collapsed);
        assert!(
            rows.iter()
                .any(|row| matches!(row.kind, Kind::All | Kind::Favorites))
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.kind == Kind::Contacts && row.account.scope == "Account:1")
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == Kind::Contacts && row.account.scope == "Account:2")
        );
        let rebuilt = make_contact_sidebar_rows(accounts, &collapsed);
        assert!(
            rows.iter()
                .zip(&rebuilt)
                .all(|(a, b)| same_sidebar_row(a, b))
        );
        let mut changed = rebuilt[2].clone();
        changed.account.count = "5".into();
        assert!(!same_sidebar_row(&rows[2], &changed));
    }

    fn sharer(id: i64, name: &str, address: Option<&str>, count: usize) -> ContactSharer {
        ContactSharer {
            id,
            account_id: 1,
            owner: ShareOwner {
                name: name.into(),
                address: address.map(str::to_owned),
            },
            count,
        }
    }

    /// The account's own contacts come first, then those of each person who
    /// shares theirs with it.
    #[test]
    fn whoever_shares_contacts_has_a_section_of_their_own() {
        let (app, state, _stored, _draw) = shown_contacts();
        let team = "team@example.com";
        {
            let mut directory = state.borrow_mut();
            directory.sharers = vec![
                sharer(5, "Alice Example", Some("alice@example.com"), 2),
                sharer(6, team, Some(team), 0),
                sharer(7, "user1", None, 1),
                ContactSharer {
                    account_id: 9,
                    ..sharer(8, "Bob", None, 1)
                },
            ];
            directory.scope = "Owner:5".into();
        }
        let rows = contact_account_rows(&app, &state.borrow());
        let shown = rows
            .iter()
            .map(|row| {
                (
                    row.scope.as_str(),
                    row.name.as_str(),
                    row.email.as_str(),
                    row.count.as_str(),
                    row.selected,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                ("Account:1", "", "person@example.com", "", false),
                ("Owner:5", "Alice Example", "alice@example.com", "2", true),
                // An address known as the name isn't shown twice.
                ("Owner:6", team, "", "", false),
                ("Owner:7", "user1", "", "1", false),
            ]
        );
        assert_eq!(rows[1].initials, "AE");
        assert_eq!(rows[1].avatar_tone, avatar_tone("alice@example.com"));
        let folded = HashSet::from(["Owner:5".to_owned()]);
        let sections = make_contact_sidebar_rows(rows, &folded);
        let scopes = sections
            .iter()
            .filter(|row| row.kind == ContactSidebarRowKind::Contacts)
            .map(|row| row.account.scope.as_str())
            .collect::<Vec<_>>();
        assert_eq!(scopes, ["Account:1", "Owner:6", "Owner:7"]);
    }

    /// As the form says. Without an address book there that takes it, it is
    /// the account's own, which another list then shows.
    #[test]
    fn a_new_contact_is_for_whoevers_section_shows() {
        let (app, state, _stored, _draw) = shown_contacts();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut directory = state.borrow_mut();
        let named = Rc::clone(&asked);
        directory.destination = Some(Rc::new(move |new| {
            named.borrow_mut().push(new);
            Some("Suppliers · Alice Example".into())
        }));
        directory.sharers = vec![sharer(5, "Alice Example", None, 2)];
        let for_alice = NewContactsFor {
            shared_by: Some(5),
            ..FOR_ACCOUNT
        };
        for (scope, new) in [
            ("All contacts", None),
            ("Favorites", None),
            ("Account:1", Some(FOR_ACCOUNT)),
            ("Owner:5", Some(for_alice)),
            // Gone since.
            ("Owner:6", None),
        ] {
            directory.scope = scope.into();
            assert_eq!(directory.section(), new, "{scope}");
        }
        directory.scope = "Owner:5".into();
        let new = directory.section();
        open_new_contact(&app, &mut directory, new);
        show_destination(&app, &directory);
        assert_eq!(*asked.borrow(), [for_alice]);
        assert_eq!(app.get_contact_source(), "Suppliers · Alice Example");
        let made = form_record(&app, directory.opened.as_ref().unwrap());
        assert_eq!((made.id, made.account_ids.as_slice()), (0, &[1][..]));
        assert_eq!(made.details.shared_by, Some(5));
        assert!(directory.lists(&made));
        assert!(!directory.lists(&contact("own@example.com")));
        directory.scope = "Account:1".into();
        assert!(directory.lists(&contact("own@example.com")));
    }

    /// The address book may go, or stop taking contacts, while the form is
    /// open, whether something is typed there already or not.
    #[test]
    fn a_new_contact_names_the_address_book_it_goes_to_now() {
        let (app, state, stored, _draw) = shown_contacts();
        let taken_by = Rc::new(RefCell::new("Suppliers · Alice Example"));
        let now = Rc::clone(&taken_by);
        state.borrow_mut().destination = Some(Rc::new(move |_| Some((*now.borrow()).to_owned())));
        open_new_contact(&app, &mut state.borrow_mut(), Some(FOR_ACCOUNT));
        show_destination(&app, &state.borrow());
        assert_eq!(app.get_contact_source(), "Suppliers · Alice Example");
        for (typed, now) in [("", "Personal"), ("Bob", "Suppliers · Alice Example")] {
            app.set_contact_name(typed.into());
            *taken_by.borrow_mut() = now;
            load(&app, &state, &stored);
            assert_eq!(app.get_contact_source(), now);
            assert_eq!(
                (app.get_contact_id(), app.get_contact_name()),
                (0, typed.into())
            );
        }
    }

    /// The question before one is deleted says that it goes for everyone.
    #[test]
    fn a_contact_in_a_shared_address_book_is_told_apart() {
        let (app, state, stored, _draw) = shown_contacts();
        let told = |shared_in: bool| {
            stored.borrow_mut()[0].details.shared_in = shared_in;
            load(&app, &state, &stored);
            app.get_contact_in_shared_address_book()
        };
        assert!(!told(false));
        assert!(told(true));
        // Also once it changes while the form has changes.
        app.set_contact_notes("Met in Turin".into());
        assert!(!told(false));
        assert!(told(true));
        open_new_contact(&app, &mut state.borrow_mut(), Some(FOR_ACCOUNT));
        assert!(!app.get_contact_in_shared_address_book());
    }

    #[test]
    fn everyones_contacts_show_once_someone_shares_none_any_more() {
        let mut directory = ContactDirectoryState::new(Vec::new(), true);
        let shared = ContactRecordPage {
            sharers: vec![sharer(5, "Alice Example", None, 2)],
            ..page(1, 0, None)
        };
        let alone = page(1, 0, None);
        for (scope, page, after) in [
            ("Owner:5", &shared, "Owner:5"),
            ("Owner:5", &alone, "All contacts"),
            ("Account:1", &alone, "Account:1"),
            ("Favorites", &alone, "Favorites"),
        ] {
            directory.scope = scope.into();
            directory.contacts = vec![contact("person@example.com")];
            let leaves = scope != after;
            assert_eq!(directory.leaves_section(page), leaves);
            assert_eq!(directory.scope, after);
            // Another list doesn't begin with the contacts of this one.
            assert_eq!(directory.contacts.is_empty(), leaves);
        }
    }

    /// A sync deleted it, and the list has yet to load again.
    #[test]
    fn a_contact_in_the_list_may_be_gone() {
        let (app, state, stored, _draw) = shown_contacts();
        assert!(select_contact(&app, &state, 2));
        assert_eq!(app.get_contact_name(), "Bob");
        assert!(select_contact(&app, &state, 1));
        stored.borrow_mut().retain(|contact| contact.id == 1);
        state.borrow_mut().begin_core_reload();
        assert!(!select_contact(&app, &state, 2));
        assert_eq!(app.get_contact_name(), "Ann");
    }

    #[test]
    fn a_list_that_loads_again_shows_what_it_has_until_then() {
        let mut directory = ContactDirectoryState::new(Vec::new(), true);
        directory.begin_core_query();
        assert!(directory.apply_core_page(None, page(1, 25, Some(cursor(25)))));
        directory.begin_core_reload();
        assert_eq!(directory.contacts.len(), 25);
        // The next page was of the list as it was.
        assert!(!directory.apply_core_page(Some(&cursor(25)), page(26, 25, None)));
        assert!(directory.apply_core_page(None, page(1, 10, None)));
        assert_eq!(directory.contacts.len(), 10);
        // What shows before the store opened isn't in it.
        let mut directory = ContactDirectoryState::new(vec![contact("person@example.com")], false);
        directory.begin_core_reload();
        assert!(directory.contacts.is_empty() && directory.using_core);
    }

    #[test]
    fn avatar_tone_is_stable_for_normalized_email() {
        let lower = contact("person@example.com");
        let mixed = contact("  Person@Example.COM  ");
        assert_eq!(contact_avatar_tone(&lower), contact_avatar_tone(&mixed));
        assert!((0..6).contains(&contact_avatar_tone(&lower)));
    }

    #[test]
    fn core_pages_append_only_at_the_expected_cursor() {
        let mut directory = ContactDirectoryState::new(Vec::new(), true);
        directory.begin_core_query();
        assert!(directory.apply_core_page(None, page(1, 25, Some(cursor(25)))));
        let first_cursor = directory.next_cursor.clone().unwrap();
        assert!(directory.apply_core_page(Some(&first_cursor), page(26, 25, Some(cursor(50)))));
        assert_eq!(directory.contacts.len(), 50);
        assert_eq!(directory.next_cursor, Some(cursor(50)));
        assert!(!directory.apply_core_page(Some(&first_cursor), page(26, 25, Some(cursor(50)))));
        assert_eq!(directory.contacts.len(), 50);
    }

    struct Headless(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    type Stored = Rc<RefCell<Vec<ContactRecord>>>;

    /// The contacts on screen without a display, with Ann's open, and the
    /// contacts as the core has them.
    fn shown_contacts() -> (
        AppWindow,
        Rc<RefCell<ContactDirectoryState>>,
        Stored,
        impl Fn(),
    ) {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.global::<crate::MotionSettings>().set_enabled(false);
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(slint::ModelRc::new(VecModel::from(vec![
            crate::AccountRow {
                id: 1,
                email: "person@example.com".into(),
                ..Default::default()
            },
        ])));
        let stored: Stored = Rc::new(RefCell::new(
            [(1, "Ann"), (2, "Bob")]
                .map(|(id, name)| ContactRecord {
                    id,
                    name: name.into(),
                    is_managed: true,
                    account_ids: vec![1],
                    ..contact(&format!("{name}@example.com").to_lowercase())
                })
                .into(),
        ));
        let state = Rc::new(RefCell::new(ContactDirectoryState::new(Vec::new(), true)));
        let read = Rc::clone(&stored);
        state.borrow_mut().reader = Some(Rc::new(move |id| {
            Ok(read
                .borrow()
                .iter()
                .find(|contact| contact.id == id)
                .cloned())
        }));
        app.set_contacts(Rc::clone(&state.borrow().rows).into());
        install_name_form(&app, &state);
        install_editor(&app, &state);
        crate::window_controller::follow_answers(
            &app.global::<crate::UnsavedChanges>(),
            app.as_weak(),
        );
        let (weak, directory) = (app.as_weak(), Rc::clone(&state));
        app.on_select_contact(move |id| {
            select_contact(&weak.unwrap(), &directory, i64::from(id));
        });
        app.set_active_view("contacts".into());
        load(&app, &state, &stored);
        app.show().unwrap();
        window.set_size(slint::PhysicalSize::new(1280, 900));
        let draw = move || {
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|renderer| {
                    let mut pixels = vec![slint::Rgb8Pixel::default(); 1280 * 900];
                    renderer.render(&mut pixels, 1280);
                });
            }
        };
        draw();
        assert_eq!(app.get_contact_name(), "Ann");
        (app, state, stored, draw)
    }

    /// The list loads again, as it does once a sync changed something.
    fn load(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>, stored: &Stored) {
        state.borrow_mut().begin_core_reload();
        apply_contact_directory(app, state);
        let records = stored.borrow().clone();
        state.borrow_mut().apply_core_page(
            None,
            ContactRecordPage {
                total_count: records.len(),
                records,
                next_cursor: None,
                favorite_count: 0,
                suggestion_count: 0,
                account_counts: Vec::new(),
                sharers: Vec::new(),
            },
        );
        apply_contact_directory(app, state);
    }

    fn shown(app: &AppWindow, label: &str) -> Option<i_slint_core::item_tree::ItemRc> {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        ItemRc::new_root(WindowInner::from_pub(app.window()).component()).visit_descendants(
            |item| {
                let text = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.is_visible() && text.as_deref() == Some(label) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
    }

    fn click(app: &AppWindow, label: &str) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let item = shown(app, label).unwrap_or_else(|| panic!("nothing says {label}"));
        let rect = item.geometry();
        let origin = item.map_to_native_window(rect.origin);
        let position = slint::LogicalPosition::new(
            origin.x + rect.size.width / 2.0,
            origin.y + rect.size.height / 2.0,
        );
        let button = PointerEventButton::Left;
        app.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    #[test]
    fn a_form_with_changes_outlasts_the_list_and_the_contact() {
        let (app, state, stored, _draw) = shown_contacts();
        // Without changes it shows the contact as it is now.
        stored.borrow_mut()[0].company = "Old".into();
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_company(), "Old");
        assert!(!has_unsaved_edits(&app, &state.borrow()));

        app.set_contact_notes("Met in Turin".into());
        stored.borrow_mut()[0].company = "New".into();
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_id(), 1);
        assert_eq!(app.get_contact_notes(), "Met in Turin");

        // One that can't be read isn't gone.
        let reader = state
            .borrow_mut()
            .reader
            .replace(Rc::new(|_| Err("busy".into())));
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_id(), 1);
        state.borrow_mut().reader = reader;

        // It names the place that saving puts it in now.
        app.set_contact_source("Team".into());
        state.borrow_mut().destination = Some(Rc::new(|new| {
            (new == FOR_ACCOUNT).then(|| "Personal".into())
        }));
        stored.borrow_mut().remove(0);
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_source(), "Personal");
        assert_eq!(app.get_contact_id(), 0);
        assert_eq!(app.get_contact_notes(), "Met in Turin");
        assert!(state.borrow().deleted_meanwhile);
        let opened = state.borrow().opened.clone().unwrap();
        assert_eq!((opened.id, opened.account_ids), (0, vec![1]));

        discard_changes(&app, &state);
        assert_eq!(app.get_contact_name(), "Bob");
        assert!(!has_unsaved_edits(&app, &state.borrow()));
    }

    #[test]
    fn another_contact_opens_once_changes_may_go() {
        let (app, state, _stored, draw) = shown_contacts();
        app.set_contact_notes("Met in Turin".into());
        click(&app, "Open Ann");
        draw();
        assert!(shown(&app, "Keep editing").is_none(), "it is open already");
        click(&app, "Open Bob");
        draw();
        click(&app, "Keep editing");
        draw();
        assert_eq!(app.get_contact_notes(), "Met in Turin");
        click(&app, "Open Bob");
        draw();
        click(&app, "Discard changes");
        draw();
        assert_eq!(
            (app.get_contact_id(), app.get_contact_notes()),
            (2, "".into())
        );
        assert!(!has_unsaved_edits(&app, &state.borrow()));
        click(&app, "Open Ann");
        draw();
        assert_eq!(app.get_contact_id(), 1);
    }

    #[test]
    fn a_new_contact_and_another_list_open_once_changes_may_go() {
        let (app, state, _stored, draw) = shown_contacts();
        app.set_contact_sidebar_rows(Rc::clone(&state.borrow().sidebar_rows).into());
        let (weak, directory) = (app.as_weak(), Rc::clone(&state));
        app.on_new_contact(move || {
            let app = weak.unwrap();
            open_new_contact(&app, &mut directory.borrow_mut(), Some(FOR_ACCOUNT));
            apply_contact_directory(&app, &directory);
        });
        let scopes = Rc::new(RefCell::new(Vec::new()));
        let chosen = Rc::clone(&scopes);
        app.on_select_contact_scope(move |scope| chosen.borrow_mut().push(scope.to_string()));
        draw();

        for answer in ["Keep editing", "Discard changes"] {
            app.set_contact_notes("Met in Turin".into());
            click(&app, "Favorites");
            draw();
            assert!(scopes.borrow().is_empty(), "it asks first");
            click(&app, answer);
            draw();
        }
        assert_eq!(*scopes.borrow(), ["Favorites"]);
        assert_eq!(app.get_contact_notes(), "");

        for answer in ["Keep editing", "Discard changes"] {
            app.set_contact_notes("Met in Turin".into());
            click(&app, "New contact");
            draw();
            assert_eq!(app.get_contact_id(), 1, "it asks first");
            click(&app, answer);
            draw();
        }
        assert_eq!(app.get_contact_id(), 0);
        assert_eq!(app.get_contact_name(), "");
        assert_eq!(app.get_contact_notes(), "");
        assert!(!has_unsaved_edits(&app, &state.borrow()));
    }

    /// As a message's menus ask for it, from the mail screen. The contact
    /// needn't be in the list.
    #[test]
    fn a_contact_from_a_message_opens_once_changes_may_go() {
        let (app, state, stored, draw) = shown_contacts();
        stored.borrow_mut().push(ContactRecord {
            id: 9,
            name: "Zoe".into(),
            is_managed: true,
            account_ids: vec![1],
            ..contact("zoe@example.com")
        });
        for (answer, open, notes) in [
            ("Keep editing", "Ann", "Met in Turin"),
            ("Discard changes", "Zoe", ""),
        ] {
            app.set_contact_notes("Met in Turin".into());
            app.set_active_view("mail".into());
            draw();
            app.set_active_view("contacts".into());
            app.invoke_ask_to_leave_contact(9);
            draw();
            assert_eq!(app.get_contact_name(), "Ann", "it asks first");
            click(&app, answer);
            draw();
            assert_eq!(app.get_contact_name(), open);
            assert_eq!(app.get_contact_notes(), notes);
        }
        assert!(!has_unsaved_edits(&app, &state.borrow()));
    }

    #[test]
    fn back_leaves_the_form_once_changes_may_go() {
        let (app, state, _stored, draw) = shown_contacts();
        app.window().set_size(slint::PhysicalSize::new(390, 800));
        draw();
        click(&app, "Open Ann");
        draw();
        assert!(shown(&app, "FIRST NAME").is_some());
        for answer in ["Keep editing", "Discard changes"] {
            app.set_contact_notes("Met in Turin".into());
            assert!(app.invoke_system_back_requested());
            draw();
            assert!(shown(&app, "FIRST NAME").is_some(), "it asks first");
            click(&app, answer);
            draw();
        }
        assert!(shown(&app, "FIRST NAME").is_none());
        assert!(shown(&app, "Open Ann").is_some(), "the list is back");
        assert_eq!(app.get_contact_notes(), "");
        assert!(!has_unsaved_edits(&app, &state.borrow()));
    }

    /// Someone who isn't saved yet gets the parts their name suggests, which
    /// is no change of the user's. A saved contact gets none.
    #[test]
    fn a_name_suggests_its_parts_only_until_it_is_saved() {
        let (app, state, stored, _draw) = shown_contacts();
        let form = app.global::<ContactNameForm>();
        let parts = || (form.get_given().to_string(), form.get_surname().to_string());
        for (name, is_managed, expected) in [
            ("Ann Lee", false, ("Ann", "Lee")),
            ("Ann Lee", true, ("", "")),
            ("Lee, Ann", false, ("", "")),
            ("Ann Marie Lee", false, ("", "")),
        ] {
            stored.borrow_mut()[0].name = name.into();
            stored.borrow_mut()[0].is_managed = is_managed;
            load(&app, &state, &stored);
            let expected = (expected.0.to_owned(), expected.1.to_owned());
            assert_eq!(parts(), expected, "{name}, saved {is_managed}");
            assert_eq!(app.get_contact_name(), name);
            assert!(!has_unsaved_edits(&app, &state.borrow()));
        }

        // From elsewhere: its own parts, or else the suggested ones, and the
        // full name follows them.
        let given = ContactName {
            given: "Ada".into(),
            surname: "King".into(),
            ..Default::default()
        };
        for (name, known, expected, followed) in [
            (
                "King, Ada (Turin)",
                given,
                ("Ada", "King"),
                "Byron, Ada (Turin)",
            ),
            (
                "Ada King",
                ContactName::default(),
                ("Ada", "King"),
                "Ada Byron",
            ),
            (
                "Front Desk 2",
                ContactName::default(),
                ("", ""),
                "Front Desk 2",
            ),
        ] {
            open_new_contact(&app, &mut state.borrow_mut(), Some(FOR_ACCOUNT));
            fill_in_name(&app, &state, name, known);
            assert_eq!(parts(), (expected.0.to_owned(), expected.1.to_owned()));
            assert_eq!(app.get_contact_name(), name);
            assert!(has_unsaved_edits(&app, &state.borrow()));
            form.set_surname("Byron".into());
            form.invoke_part_edited();
            assert_eq!(app.get_contact_name(), followed);
        }
    }

    /// The full name follows an edited part until it is typed itself.
    #[test]
    fn the_full_name_follows_its_parts_until_it_is_typed() {
        let (app, state, stored, _draw) = shown_contacts();
        stored.borrow_mut()[0].name = "Dr. Ann Lee".into();
        stored.borrow_mut()[0].details.name_parts = Some(ContactName {
            given: "Ann".into(),
            surname: "Lee".into(),
            ..Default::default()
        });
        load(&app, &state, &stored);
        let form = app.global::<ContactNameForm>();
        assert!(form.get_has_full(), "it says more than its parts");
        form.set_surname("King".into());
        form.invoke_part_edited();
        assert_eq!(app.get_contact_name(), "Dr. Ann King");
        app.set_contact_name("Annie".into());
        form.invoke_full_edited();
        form.set_surname("Lee".into());
        form.invoke_part_edited();
        assert_eq!(app.get_contact_name(), "Annie");
        let record = form_record(&app, state.borrow().opened.as_ref().unwrap());
        assert_eq!(record.name, "Annie");
        assert_eq!(record.details.name_parts.unwrap().surname, "Lee");
    }

    /// With another id, saving would upload it to a shared mailbox's address
    /// book.
    #[test]
    fn a_suggestion_with_changes_stays_one_when_it_is_gone() {
        let (app, state, stored, _draw) = shown_contacts();
        stored.borrow_mut()[0] = ContactRecord {
            id: -7,
            account_ids: vec![1],
            ..contact("ann@example.com")
        };
        app.invoke_select_contact(-7);
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_id(), -7);
        app.set_contact_notes("Met in Turin".into());

        stored.borrow_mut().remove(0);
        load(&app, &state, &stored);
        assert_eq!(app.get_contact_id(), -7);
        assert_eq!(app.get_contact_notes(), "Met in Turin");
        assert!(!state.borrow().deleted_meanwhile);
        let opened = state.borrow().opened.clone().unwrap();
        assert_eq!((opened.id, opened.account_ids), (-7, vec![1]));
    }

    #[test]
    fn the_app_asks_about_each_form_before_it_ends() {
        use crate::{ProfileEditor, window_controller::ask_to_quit};
        let (app, _state, _stored, draw) = shown_contacts();
        app.set_contact_notes("Met in Turin".into());
        let profile = app.global::<ProfileEditor>();
        profile.invoke_start(
            "".into(),
            "".into(),
            slint::Color::from_rgb_u8(1, 2, 3),
            false,
        );
        assert!(!profile.invoke_unsaved());
        profile.set_name("Work".into());

        ask_to_quit(&app);
        draw();
        click(&app, "Discard changes");
        draw();
        assert!(app.window().is_visible());
        assert_eq!(app.get_active_view(), "settings");
        click(&app, "Keep editing");
        draw();
        assert!(app.window().is_visible() && profile.get_open());

        // Its own question ends nothing.
        profile.invoke_leave();
        draw();
        click(&app, "Discard changes");
        draw();
        assert!(app.window().is_visible() && !profile.get_open());

        profile.invoke_start(
            "".into(),
            "".into(),
            slint::Color::from_rgb_u8(1, 2, 3),
            false,
        );
        profile.set_name("Work".into());
        ask_to_quit(&app);
        draw();
        click(&app, "Discard changes");
        draw();
        assert!(!app.window().is_visible());
    }
}
