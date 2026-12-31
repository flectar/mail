//! Compose view-model projection and recipient/file helpers.

use super::*;
use flectar_mail_core::sender_identities::{is_own_address, reply_sender};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ComposeIntent {
    pub mode: String,
    pub in_reply_to_message_id: Option<i64>,
    /// The Message-ID a reply answers when that message is not stored here.
    pub in_reply_to_header: Option<String>,
    pub draft_id: Option<i64>,
}

impl Default for ComposeIntent {
    fn default() -> Self {
        Self {
            mode: "new".to_owned(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            draft_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreparedMessageCompose {
    pub account_id: i64,
    pub sender_email: String,
    pub to: String,
    pub cc: String,
    /// Only those the server refused of a message come as blind copies.
    pub bcc: String,
    pub subject: String,
    /// What the editor starts with.
    pub body: String,
    /// A message edited as new keeps its formatting when this is its own.
    pub saved: Option<SavedBody>,
    /// The original a reply or forward carries below the editor.
    pub quote: Option<ComposeQuote>,
    pub intent: ComposeIntent,
    /// The original is plain text only, which a message edited as new keeps, and replies and
    /// forwards may follow.
    pub plain_original: bool,
}

/// A message as it was sent: its HTML, and the plain text that has to say
/// the same for the HTML's formatting to be kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedBody {
    pub html: String,
    pub text: String,
}

/// Prepares a reply or forward, or a message edited as new. `translate`
/// renders the quotation headers in the interface language, as mail clients
/// write them for their user.
pub(super) fn prepare_message_compose(
    source: &ComposeSource,
    action: &str,
    rendered_plain_text: &str,
    translate: impl Fn(UiMessage) -> String,
) -> Result<PreparedMessageCompose, String> {
    // Reply all, narrowed to the list.
    if action == "reply_list" {
        let list = source
            .reply_list
            .clone()
            .ok_or("the message names no list to write to")?;
        let mut reply =
            prepare_message_compose(source, "reply_all", rendered_plain_text, translate)?;
        reply.to = list;
        reply.cc.clear();
        reply.intent.mode = "reply".to_owned();
        return Ok(reply);
    }
    if !matches!(action, "reply" | "reply_all" | "forward" | "edit_as_new") {
        return Err(format!("unsupported compose action: {action}"));
    }

    let original_body = if rendered_plain_text.trim().is_empty() {
        source.text_body.as_str()
    } else {
        rendered_plain_text
    };
    let sender = format_address(&source.from);
    let sent_at = chrono::Local
        .timestamp_millis_opt(source.date)
        .single()
        .map(|date| date_format::current().date_time(DateStyle::WeekdayMedium, date.naive_local()));

    // Thunderbird's Edit As New Message: the message as it was, to send
    // again or anew, from the address that sent it when that is one's own.
    if action == "edit_as_new" {
        let sender_email = if is_own_address(&source.sender_identities, &source.from.email) {
            source.from.email.clone()
        } else {
            reply_sender(
                &source.sender_identities,
                source.to.iter().chain(source.cc.iter()),
            )
            .unwrap_or_else(|| source.default_sender_email.clone())
        };
        return Ok(PreparedMessageCompose {
            account_id: source.account_id,
            sender_email,
            to: join_addresses(&source.to),
            cc: join_addresses(&source.cc),
            bcc: String::new(),
            subject: source.subject.clone(),
            body: original_body.trim_end().to_owned(),
            saved: source.html_body.clone().map(|html| SavedBody {
                html,
                text: source.text_body.clone(),
            }),
            quote: None,
            intent: ComposeIntent::default(),
            plain_original: source.html_body.is_none(),
        });
    }

    if action == "forward" {
        let mut header = vec![format!(
            "---------- {} ----------",
            translate(UiMessage::plain("Forwarded message"))
        )];
        let lines = [
            Some(UiMessage::detail("From: {}", &sender)),
            sent_at
                .as_ref()
                .map(|sent_at| UiMessage::detail("Date: {}", sent_at)),
            Some(UiMessage::detail("Subject: {}", &source.subject)),
            Some(UiMessage::detail("To: {}", join_addresses(&source.to))),
        ];
        header.extend(lines.into_iter().flatten().map(&translate));
        let quote = ComposeQuote::forward(&header, original_body, source.html_body.as_deref());
        // Like a reply, forward from the address the message reached.
        let sender_email = reply_sender(
            &source.sender_identities,
            source.to.iter().chain(source.cc.iter()),
        )
        .unwrap_or_else(|| source.default_sender_email.clone());
        return Ok(PreparedMessageCompose {
            account_id: source.account_id,
            sender_email,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: prefixed_subject(&source.subject, "Fwd"),
            body: String::new(),
            saved: None,
            quote: Some(quote),
            intent: ComposeIntent {
                mode: "forward".to_owned(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                draft_id: None,
            },
            plain_original: source.html_body.is_none(),
        });
    }

    let ReplyAddresses {
        from: sender_email,
        to,
        cc,
    } = reply_addresses(source, action == "reply_all")?;
    let attribution = translate(match &sent_at {
        Some(sent_at) => UiMessage::arguments("On {}, {} wrote:", sent_at, &sender),
        None => UiMessage::detail("{} wrote:", &sender),
    });
    // A reply leaves the original's signature out of what it quotes (#544).
    let quote = ComposeQuote::reply(
        &attribution,
        crate::compose_quote::without_signature(original_body),
        source.html_body.as_deref(),
    );

    Ok(PreparedMessageCompose {
        account_id: source.account_id,
        sender_email,
        to: join_addresses(to),
        cc: join_addresses(cc),
        bcc: String::new(),
        subject: prefixed_subject(&source.subject, "Re"),
        body: String::new(),
        saved: None,
        quote: Some(quote),
        intent: ComposeIntent {
            mode: action.to_owned(),
            in_reply_to_message_id: Some(source.message_id),
            in_reply_to_header: None,
            draft_id: None,
        },
        plain_original: source.html_body.is_none(),
    })
}

/// Who a reply to a message goes to, and the address it's from.
pub(super) struct ReplyAddresses<'a> {
    pub from: String,
    pub to: Vec<&'a flectar_mail_core::models::Address>,
    pub cc: Vec<&'a flectar_mail_core::models::Address>,
}

pub(super) fn reply_addresses(
    source: &ComposeSource,
    all: bool,
) -> Result<ReplyAddresses<'_>, String> {
    let is_own = |email: &str| is_own_address(&source.sender_identities, email);
    let from = reply_sender(
        &source.sender_identities,
        source
            .to
            .iter()
            .chain(source.cc.iter())
            .chain(std::iter::once(&source.from)),
    )
    .unwrap_or_else(|| source.default_sender_email.clone());
    // A reply goes to the addresses the author asks replies to go to, else
    // to the author (RFC 5322 section 3.6.2), leaving out one's own. One's
    // own message is followed up with the people it went to, as Thunderbird
    // does, unless it went to none but oneself.
    let reply_to = deduplicated_addresses(&source.reply_to, is_own);
    let answered = if is_own(&source.from.email) {
        let others_written_to = source
            .to
            .iter()
            .chain(&source.cc)
            .any(|address| !address.email.trim().is_empty() && !is_own(&address.email));
        if others_written_to {
            Vec::new()
        } else {
            reply_to
        }
    } else if reply_to.is_empty() {
        deduplicated_addresses(std::iter::once(&source.from), is_own)
    } else {
        reply_to
    };
    // Those answered go in To. One's own message followed up goes to all it
    // was addressed to, as Thunderbird, Thunderbird for Android and NeoMutt
    // do. Reply All copies the rest of those the message went to.
    let in_to = if answered.is_empty() {
        deduplicated_addresses(&source.to, is_own).len().max(1)
    } else {
        answered.len()
    };
    let candidates = answered
        .into_iter()
        .chain(source.to.iter())
        .chain(source.cc.iter().filter(|_| all));
    let mut to = deduplicated_addresses(candidates, is_own);
    if to.is_empty() {
        return Err("the selected message has no reply recipient".to_owned());
    }
    let mut cc = to.split_off(in_to.min(to.len()));
    if !all {
        cc.clear();
    }
    Ok(ReplyAddresses { from, to, cc })
}

/// Whether everyone in `recipients` took part in `source`, as its author, a
/// recipient or its mailing list, or is the user. Someone else at the domain of
/// a wildcard identity isn't.
pub(super) fn all_took_part(
    source: &ComposeSource,
    recipients: &[flectar_mail_core::models::Address],
) -> bool {
    let identities = source
        .sender_identities
        .iter()
        .filter(|identity| !identity.is_wildcard())
        .cloned()
        .collect::<Vec<_>>();
    let is_own = |email: &str| is_own_address(&identities, email);
    let list = source
        .reply_list
        .iter()
        .map(|email| flectar_mail_core::models::Address {
            name: None,
            email: email.clone(),
        })
        .collect::<Vec<_>>();
    let people = || {
        std::iter::once(&source.from)
            .chain(&source.reply_to)
            .chain(&source.to)
            .chain(&source.cc)
            .chain(&list)
    };
    let with_recipients = people().chain(recipients);
    deduplicated_addresses(with_recipients, is_own).len()
        == deduplicated_addresses(people(), is_own).len()
}

pub(super) fn compose_addresses(addresses: &[flectar_mail_core::models::Address]) -> String {
    join_addresses(addresses)
}

/// A recipient field of a reopened draft: its addresses, then what was typed
/// there and is none yet.
pub(super) fn reopened_recipients(
    addresses: &[flectar_mail_core::models::Address],
    unfinished: &[String],
) -> String {
    let mut field = compose_addresses(addresses);
    for entry in unfinished {
        if !field.is_empty() {
            field.push_str(", ");
        }
        field.push_str(entry);
    }
    field
}

fn deduplicated_addresses<'a>(
    addresses: impl IntoIterator<Item = &'a flectar_mail_core::models::Address>,
    is_own: impl Fn(&str) -> bool,
) -> Vec<&'a flectar_mail_core::models::Address> {
    let mut seen = HashSet::new();
    addresses
        .into_iter()
        .filter(|address| {
            let email = address.email.trim();
            let email = if email.bytes().any(|byte| byte.is_ascii_uppercase()) {
                std::borrow::Cow::Owned(email.to_ascii_lowercase())
            } else {
                std::borrow::Cow::Borrowed(email)
            };
            !email.is_empty() && !is_own(&email) && seen.insert(email)
        })
        .collect()
}

pub(super) fn join_addresses<'a>(
    addresses: impl IntoIterator<Item = &'a flectar_mail_core::models::Address>,
) -> String {
    let mut output = String::new();
    append_addresses(&mut output, addresses);
    output
}

fn append_addresses<'a>(
    output: &mut String,
    addresses: impl IntoIterator<Item = &'a flectar_mail_core::models::Address>,
) {
    for (index, address) in addresses.into_iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        append_address(output, address);
    }
}

pub(super) fn format_address(address: &flectar_mail_core::models::Address) -> String {
    let mut output = String::new();
    append_address(&mut output, address);
    output
}

fn append_address(output: &mut String, address: &flectar_mail_core::models::Address) {
    match address
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => {
            // A name never spans lines. One with a character that would end
            // or split the entry goes in quotes, which the field reads back
            // (RFC 5322 section 3.2.4), so a name from received mail can't
            // make the field send to fewer people than it shows.
            let name: String = name
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            let name = name.trim();
            if name.contains([',', ';', '<', '>', '"', '\\']) {
                output.push('"');
                for character in name.chars() {
                    if matches!(character, '"' | '\\') {
                        output.push('\\');
                    }
                    output.push(character);
                }
                output.push('"');
            } else {
                output.push_str(name);
            }
            output.push_str(" <");
            output.push_str(&address.email);
            output.push('>');
        }
        None => output.push_str(&address.email),
    }
}

pub(super) fn prefixed_subject(subject: &str, prefix: &str) -> String {
    let subject = subject.trim();
    let already_prefixed = match prefix {
        "Re" => subject
            .get(..3)
            .is_some_and(|value| value.eq_ignore_ascii_case("re:")),
        "Fwd" => {
            subject
                .get(..4)
                .is_some_and(|value| value.eq_ignore_ascii_case("fwd:"))
                || subject
                    .get(..3)
                    .is_some_and(|value| value.eq_ignore_ascii_case("fw:"))
        }
        _ => false,
    };
    if already_prefixed {
        subject.to_owned()
    } else if subject.is_empty() {
        format!("{prefix}:")
    } else {
        format!("{prefix}: {subject}")
    }
}

pub(super) fn perform_selected_action(
    _app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    _runtime: &tokio::runtime::Handle,
    action: &str,
) -> Result<(), String> {
    let (selected_id, target, operation, core, using_core) = {
        let state = state.borrow();
        let selected = state
            .selected_id
            .and_then(|id| state.messages.iter().find(|message| message.id == id));
        if selected.is_some_and(|message| message.drafts_lack(action)) {
            return Ok(());
        }
        (
            state.selected_id,
            selected.and_then(MailTarget::of),
            selected.and_then(|row| mail_work::Operation::on_row(action, row)),
            state.core.clone(),
            state.using_core,
        )
    };
    if !using_core {
        return Err("mail account is not ready".to_owned());
    }
    let core = core.ok_or_else(|| "mail core is unavailable".to_owned())?;
    let target = target.ok_or_else(|| "no message is selected".to_owned())?;
    // Nothing here to archive: the key does nothing.
    let Some(operation) = operation else {
        return Ok(());
    };
    mail_work::enqueue(state, core, vec![(selected_id.unwrap(), target, operation)])
}

/// A file's chip: its name, its format as its extension says it, such as "PDF", and its
/// size as the UI's language writes it. The chip words a file without an extension.
fn attachment_row(file: &ComposeFile) -> ComposeAttachment {
    ComposeAttachment {
        name: file.filename.clone().into(),
        format: file
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_uppercase)
            .unwrap_or_default()
            .into(),
        size: crate::number_format::bytes(file.size).into(),
    }
}

/// Show the message's files as chips, and how many there are and their size in all beside
/// the paperclip, which the footer words.
pub(super) fn apply_compose_files(ui: &ComposerUi<'_>, files: &[ComposeFile]) {
    let rows = files.iter().map(attachment_row).collect::<Vec<_>>();
    let total = files.iter().map(|file| file.size).sum::<u64>();
    ui.set_attachments(ModelRc::new(VecModel::from(rows)));
    ui.set_attachment_count(i32::try_from(files.len()).unwrap_or(i32::MAX));
    ui.set_attachment_size(crate::number_format::bytes(total).into());
}

/// Where a composer is shown: its window's `ComposerUi`, the window itself
/// for the scale factor, and whether that window paints at all.
pub(super) struct ComposeView<'a> {
    pub(super) ui: ComposerUi<'a>,
    pub(super) window: &'a slint::Window,
    pub(super) suspended: bool,
}

pub(super) fn apply_rich_compose(
    view: &ComposeView<'_>,
    document: &RichComposeDocument,
    selection: ComposeSelection,
    editor: &mut LazyComposeEditor,
) {
    view.ui.set_body(document.text().into());
    apply_rich_compose_state(&view.ui, document, selection);
    apply_compose_editor_surface(view, document, selection, editor);
}

pub(super) fn apply_compose_editor_surface(
    view: &ComposeView<'_>,
    document: &RichComposeDocument,
    selection: ComposeSelection,
    editor: &mut LazyComposeEditor,
) {
    let ui = &view.ui;
    if view.suspended || !ui.get_open() {
        return;
    }
    let width = ui.get_editor_width().max(1.0);
    let viewport_height = ui.get_editor_viewport_height().max(1.0);
    let (width, viewport_height) = if width <= 1.0 || viewport_height <= 1.0 {
        (640.0, 360.0)
    } else {
        (width, viewport_height)
    };
    let rendered = editor.render(
        document,
        selection,
        width,
        viewport_height,
        ui.get_editor_scroll_y().max(0.0),
        view.window.scale_factor(),
        compose_editor_style(ui),
        ui.get_editor_preedit_text().as_str(),
    );
    apply_rendered_compose_editor(ui, rendered);
}

pub(super) fn apply_rendered_compose_editor(ui: &ComposerUi<'_>, rendered: RenderedComposeEditor) {
    let started = crate::renderer::render_timings_enabled().then(std::time::Instant::now);
    let tiles = rendered
        .tiles
        .into_iter()
        .map(|tile| ComposeEditorTile {
            image: tile.image,
            y: tile.y,
            height: tile.height,
        })
        .collect::<Vec<_>>();
    let tile_count = tiles.len();
    let replaced_model = show_tiles(ui.get_editor_tiles(), tiles, |model| {
        ui.set_editor_tiles(model);
    });
    ui.set_editor_content_height(rendered.content_height);
    ui.set_editor_caret_x(rendered.caret_x);
    ui.set_editor_caret_y(rendered.caret_y);
    ui.set_editor_caret_height(rendered.caret_height);
    let [x, y, width, height] = rendered.object_box.unwrap_or_default();
    ui.set_editor_object_shown(rendered.object_box.is_some());
    ui.set_editor_object_x(x);
    ui.set_editor_object_y(y);
    ui.set_editor_object_width(width);
    ui.set_editor_object_height(height);
    if let Some(started) = started {
        eprintln!(
            "compose Slint model update: {:.2}ms tiles={tile_count} replaced_model={replaced_model}",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// Shows `tiles` in the model a surface has. One without a model yet takes it from `start`.
/// Returns whether it did.
pub(super) fn show_tiles(
    shown: ModelRc<ComposeEditorTile>,
    tiles: Vec<ComposeEditorTile>,
    start: impl FnOnce(ModelRc<ComposeEditorTile>),
) -> bool {
    let Some(rows) = shown.as_any().downcast_ref::<VecModel<ComposeEditorTile>>() else {
        start(ModelRc::new(VecModel::from(tiles)));
        return true;
    };
    crate::tile_rows::show_tiles(rows, tiles, |tile| (tile.y, tile.height));
    false
}

pub(super) fn compose_editor_style(ui: &ComposerUi<'_>) -> ComposeEditorStyle {
    ComposeEditorStyle {
        text: ui.get_editor_text_color(),
        link: ui.get_editor_link_color(),
        selection: ui.get_editor_selection_color(),
        selected_text: ui.get_editor_selected_text_color(),
        misspelling: ui.get_editor_misspelling_color(),
        // Plain text is written in the font it's read in (#544).
        fixed_width: ui.get_plain_text() && crate::plain_text_view::look().fixed_width,
        layout_colors: crate::composer::message_colors(),
    }
}

pub(super) fn apply_rich_compose_state(
    ui: &ComposerUi<'_>,
    document: &RichComposeDocument,
    selection: ComposeSelection,
) {
    let active = document.active_marks();
    // Only whether it is another one counts, so a cut one does.
    ui.set_text_revision(document.revision() as i32);
    ui.set_selection_start(selection.start);
    ui.set_selection_end(selection.end);
    ui.set_bold_active(active.bold);
    ui.set_italic_active(active.italic);
    ui.set_underline_active(active.underline);
    ui.set_strike_active(active.strike);
    ui.set_code_active(active.code);
    ui.set_active_link_url(document.active_link().unwrap_or_default().into());
    ui.set_active_color(color_choice(active.color));
    ui.set_active_highlight(color_choice(active.highlight));
    ui.set_active_size(active.size.map_or("", |size| size.name()).into());
    ui.set_active_family(
        active
            .family
            .as_ref()
            .map_or("", |family| family.name())
            .into(),
    );
    ui.set_active_align(active.align.name().into());
    ui.set_active_direction(active.direction.name().into());
    ui.set_auto_align_right(active.auto_align_right);
    ui.set_active_list(active.list);
    ui.set_active_indent(i32::try_from(active.indent).unwrap_or(0));
    ui.set_active_heading(i32::from(active.heading));
    let image = document.selected_image();
    ui.set_active_image_size(
        match image {
            Some(image) => rich_compose::ImageSize::of(image).map_or("custom", |size| size.name()),
            None => "",
        }
        .into(),
    );
    ui.set_active_image_alt(image.map_or("", |image| &*image.alt).into());
    ui.set_active_image_width(image.map_or(0, |image| image.width.min(i32::MAX as u32) as i32));
    ui.set_signature_edited(document.changed_since_saved());
    ui.set_active_image_shown_width(
        image.map_or(0, |image| image.shown_size().0.min(i32::MAX as u32) as i32),
    );
    ui.set_active_layout(document.selected_layout().is_some());
}

/// A color the selection shares as the toolbar shows it: `#rrggbb`, `none` when it has none,
/// or nothing when it mixes several.
fn color_choice(color: Option<Option<rich_compose::Rgb>>) -> slint::SharedString {
    match color {
        Some(Some(color)) => rich_compose::css_rgb(color).into(),
        Some(None) => "none".into(),
        None => slint::SharedString::new(),
    }
}

/// A suggested contact's row. Its address shows as in an open message; the
/// row chosen adds `contact` itself.
pub(super) fn suggested_contact(
    contact: &flectar_mail_core::models::Address,
    directory: bool,
) -> ComposeContact {
    let name = contact.name.as_deref().unwrap_or_default();
    ComposeContact {
        directory,
        name: crate::recipient_chips::shown_label(name).into(),
        email: flectar_mail_core::link_safety::shown_email(&contact.email).into(),
        initials: contact_initials(contact).into(),
        avatar_tone: crate::avatar_tone::avatar_tone(&contact.email),
    }
}

pub(super) fn apply_compose_contacts(
    ui: &ComposerUi<'_>,
    contacts: &[flectar_mail_core::models::Address],
    local_count: usize,
) {
    let rows = contacts
        .iter()
        .enumerate()
        .map(|(index, contact)| suggested_contact(contact, index >= local_count))
        .collect::<Vec<_>>();
    ui.set_contact_suggestions(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn apply_email_templates(
    ui: &ComposerUi<'_>,
    templates: &[flectar_mail_core::models::Snippet],
) {
    let rows = templates
        .iter()
        .filter_map(|template| {
            Some(EmailTemplateRow {
                id: i32::try_from(template.id).ok()?,
                name: template.name.clone().into(),
                shortcut: template.shortcut.clone().unwrap_or_default().into(),
                subject: template.subject.clone().unwrap_or_default().into(),
                body_text: template.body_text.clone().into(),
            })
        })
        .collect::<Vec<_>>();
    ui.set_templates(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn contact_initials(contact: &flectar_mail_core::models::Address) -> String {
    let source = contact
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&contact.email);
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

pub(super) fn compose_recipient_query(recipients: &str) -> String {
    recipient_field::split_last_entry(recipients)
        .1
        .trim()
        .to_owned()
}

pub(super) fn complete_compose_recipient(
    recipients: &str,
    contact: &flectar_mail_core::models::Address,
) -> String {
    let (prefix, _) = recipient_field::split_last_entry(recipients);
    if recipient_field::recipient_entries(prefix)
        .filter_map(|s| recipient_field::parse_address(s).ok())
        .any(|a| a.email.eq_ignore_ascii_case(&contact.email))
    {
        return recipients.to_owned();
    }
    let prefix = prefix.trim_end();
    // The same quoting and control handling as replies. A name that
    // doesn't stand for the person is left out.
    let recipient = match contact.name.as_deref() {
        Some(name) if !flectar_mail_core::link_safety::names_a_person(name) => {
            contact.email.clone()
        }
        _ => format_address(contact),
    };
    if prefix.is_empty() {
        format!("{recipient}, ")
    } else if prefix.ends_with([',', ';']) {
        format!("{prefix} {recipient}, ")
    } else {
        // A newline-separated prefix normalizes to a comma separator so the
        // completed address never glues onto the previous line.
        format!("{prefix}, {recipient}, ")
    }
}

/// The original's files once fetched: each one's path, name and size, or
/// why it could not be had.
#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::{
        Address, SenderDeliveryStatus, SenderIdentity, SenderIdentitySource,
    };

    fn english(message: UiMessage) -> String {
        message.english()
    }

    fn address(name: &str, email: &str) -> Address {
        Address {
            name: (!name.is_empty()).then(|| name.to_owned()),
            email: email.to_owned(),
        }
    }

    fn identity(email: &str, primary: bool, provider_default: bool) -> SenderIdentity {
        SenderIdentity {
            account_id: 7,
            email: email.to_owned(),
            display_name: None,
            reply_to_email: None,
            is_primary: primary,
            is_provider_default: provider_default,
            verification_status: "accepted".into(),
            last_synced_at: 1,
            source: SenderIdentitySource::Provider,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc: Vec::new(),
        }
    }

    fn source() -> ComposeSource {
        ComposeSource {
            message_id: 91,
            account_id: 7,
            account_email: "alex@example.com".to_owned(),
            sender_identities: vec![
                identity("alex@example.com", true, true),
                identity("work@example.net", false, false),
            ],
            default_sender_email: "alex@example.com".to_owned(),
            from: address("Maya", "maya@example.com"),
            to: vec![
                address("Alex", "alex@example.com"),
                address("Jon", "jon@example.com"),
            ],
            cc: vec![
                address("Jon Duplicate", "JON@example.com"),
                address("Lena", "lena@example.com"),
            ],
            reply_to: Vec::new(),
            reply_list: None,
            subject: "Launch plan".to_owned(),
            date: 1_777_000_000_000,
            text_body: "First line\nSecond line".to_owned(),
            html_body: None,
            attachments: Vec::new(),
            pictures: Vec::new(),
            shows_messages: false,
        }
    }

    /// Compared as a reply to all leaves the user out, but for those a wildcard covers.
    #[test]
    fn who_took_part_in_a_message() {
        let mut source = source();
        source.reply_to = vec![address("", "office@example.com")];
        source.reply_list = Some("list@example.org".to_owned());
        source
            .sender_identities
            .push(identity("*@team.example", false, false));
        let took_part = |emails: &[&str]| {
            let recipients: Vec<_> = emails.iter().map(|email| address("", email)).collect();
            all_took_part(&source, &recipients)
        };
        assert!(took_part(&[]));
        assert!(took_part(&["MAYA@example.com", "jon@example.com"]));
        assert!(took_part(&["lena@example.com", "office@example.com"]));
        assert!(took_part(&["maya@example.com", "List@example.org"]));
        assert!(took_part(&["maya@example.com", "Work+notes@example.net"]));
        assert!(!took_part(&["maya@example.com", "eve@example.com"]));
        assert!(!took_part(&["maya+x@example.com"]));
        assert!(!took_part(&["maya@example.com", "eve@team.example"]));
    }

    #[test]
    fn reply_all_excludes_the_sender_account_and_deduplicates_recipients() {
        let prepared = prepare_message_compose(&source(), "reply_all", "", english).unwrap();

        assert_eq!(prepared.account_id, 7);
        assert_eq!(prepared.sender_email, "alex@example.com");
        assert_eq!(prepared.to, "Maya <maya@example.com>");
        assert_eq!(
            prepared.cc,
            "Jon <jon@example.com>, Lena <lena@example.com>"
        );
        assert_eq!(prepared.subject, "Re: Launch plan");
        assert!(prepared.body.is_empty(), "the reply starts empty");
        assert!(
            prepared
                .quote
                .unwrap()
                .plain
                .ends_with("wrote:\n> First line\n> Second line")
        );
        assert_eq!(prepared.intent.in_reply_to_message_id, Some(91));
    }

    #[test]
    fn reply_uses_the_alias_that_received_the_message_and_excludes_all_self_addresses() {
        let mut source = source();
        source.to = vec![
            address("Alex at work", "work@example.net"),
            address("Alex", "alex@example.com"),
            address("Jon", "jon@example.com"),
        ];
        source.cc = vec![address("Work duplicate", "WORK@example.net")];

        let prepared = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(prepared.sender_email, "work@example.net");
        assert_eq!(prepared.to, "Maya <maya@example.com>");
        assert_eq!(prepared.cc, "Jon <jon@example.com>");
    }

    #[test]
    fn replies_use_wildcard_and_subaddress_matches_and_exclude_them_from_reply_all() {
        let mut source = source();
        source
            .sender_identities
            .push(identity("*@team.example", false, false));
        source.to = vec![
            address("Support", "support@team.example"),
            address("Alex", "alex+launch@example.com"),
            address("Jon", "jon@example.com"),
        ];
        source.cc = Vec::new();

        let prepared = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(prepared.sender_email, "support@team.example");
        assert_eq!(prepared.to, "Maya <maya@example.com>");
        assert_eq!(prepared.cc, "Jon <jon@example.com>");

        source.to = vec![address("Alex", "alex+launch@example.com")];
        let prepared = prepare_message_compose(&source, "reply", "", english).unwrap();
        assert_eq!(prepared.sender_email, "alex@example.com");
    }

    #[test]
    fn reply_goes_to_every_reply_to_address_instead_of_from() {
        let mut source = source();
        source.from = address("Support Bot", "noreply@service.example");
        source.reply_to = vec![
            address("Support Team", "support@service.example"),
            address("", "tickets@service.example"),
        ];

        let prepared = prepare_message_compose(&source, "reply", "", english).unwrap();

        assert_eq!(
            prepared.to,
            "Support Team <support@service.example>, tickets@service.example"
        );
        assert!(prepared.cc.is_empty());
        // The quote still names who wrote it.
        assert!(
            prepared
                .quote
                .unwrap()
                .plain
                .contains("Support Bot <noreply@service.example> wrote:")
        );
    }

    #[test]
    fn reply_all_goes_to_reply_to_and_copies_the_others_without_from() {
        let mut source = source();
        source.from = address("Support Bot", "noreply@service.example");
        source.reply_to = vec![
            address("Support Team", "support@service.example"),
            address("Jon", "jon@example.com"),
        ];

        let prepared = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(
            prepared.to,
            "Support Team <support@service.example>, Jon <jon@example.com>"
        );
        // Without one's own address, and each address once.
        assert_eq!(prepared.cc, "Lena <lena@example.com>");
    }

    #[test]
    fn reply_to_equal_to_from_answers_the_author_once() {
        let mut source = source();
        source.reply_to = vec![address("Maya", "MAYA@example.com")];

        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        let reply_all = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(reply.to, "Maya <MAYA@example.com>");
        assert_eq!(reply_all.to, "Maya <MAYA@example.com>");
        assert_eq!(
            reply_all.cc,
            "Jon <jon@example.com>, Lena <lena@example.com>"
        );
    }

    #[test]
    fn a_list_that_sets_reply_to_to_itself_is_answered_on_the_list() {
        let mut source = source();
        source.from = address("Maya via Rust", "maya@example.com");
        source.to = vec![address("Rust users", "users@lists.example")];
        source.cc = Vec::new();
        source.reply_to = vec![address("Rust users", "users@lists.example")];

        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        let reply_all = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(reply.to, "Rust users <users@lists.example>");
        assert_eq!(reply_all.to, "Rust users <users@lists.example>");
        assert!(reply_all.cc.is_empty());
    }

    #[test]
    fn reply_to_leaves_out_ones_own_addresses_and_falls_back_to_from() {
        let mut source = source();
        source.reply_to = vec![
            address("Alex at work", "WORK@example.net"),
            address("Desk", "desk@example.com"),
        ];
        let prepared = prepare_message_compose(&source, "reply", "", english).unwrap();
        assert_eq!(prepared.to, "Desk <desk@example.com>");

        // Naming none but oneself, as if there were no Reply-To.
        source.reply_to = vec![address("Alex", "alex@example.com")];
        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        let reply_all = prepare_message_compose(&source, "reply_all", "", english).unwrap();
        assert_eq!(reply.to, "Maya <maya@example.com>");
        assert_eq!(reply_all.to, "Maya <maya@example.com>");
        assert_eq!(
            reply_all.cc,
            "Jon <jon@example.com>, Lena <lena@example.com>"
        );
    }

    #[test]
    fn a_reply_to_the_list_goes_to_the_list_alone() {
        let mut source = source();
        source.reply_to = vec![address("Maya", "maya@example.com")];
        assert!(prepare_message_compose(&source, "reply_list", "", english).is_err());

        source.reply_list = Some("users@lists.example".to_owned());
        let prepared = prepare_message_compose(&source, "reply_list", "", english).unwrap();
        assert_eq!(prepared.to, "users@lists.example");
        assert_eq!(prepared.cc, "");
        assert_eq!(prepared.intent.mode, "reply");
        assert_eq!(prepared.intent.in_reply_to_message_id, Some(91));

        // One's own message with the list in Cc, where Reply has nobody.
        source.from = source.to.remove(0);
        source.to = vec![source.from.clone()];
        let prepared = prepare_message_compose(&source, "reply_list", "", english);
        assert_eq!(prepared.unwrap().to, "users@lists.example");
    }

    #[test]
    fn a_reply_to_ones_own_message_follows_up_with_its_recipients() {
        let mut source = source();
        source.from = address("Alex", "alex@example.com");
        source.to = vec![address("Client", "client@example.org")];
        source.cc = vec![address("Lena", "lena@example.com")];
        source.reply_to = vec![address("Helpdesk", "help@example.com")];

        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        let reply_all = prepare_message_compose(&source, "reply_all", "", english).unwrap();

        assert_eq!(reply.sender_email, "alex@example.com");
        assert_eq!(reply.to, "Client <client@example.org>");
        assert_eq!(reply_all.to, "Client <client@example.org>");
        assert_eq!(reply_all.cc, "Lena <lena@example.com>");

        // Everyone it was addressed to.
        source.to.push(address("Partner", "partner@example.org"));
        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        let reply_all = prepare_message_compose(&source, "reply_all", "", english).unwrap();
        assert_eq!(
            reply.to,
            "Client <client@example.org>, Partner <partner@example.org>"
        );
        assert_eq!(reply_all.to, reply.to);
        assert_eq!(reply_all.cc, "Lena <lena@example.com>");

        // Mail one sent only to oneself, such as a form's copy, answers the
        // address it asks replies to go to.
        source.to = vec![address("Alex", "alex@example.com")];
        source.cc = Vec::new();
        let reply = prepare_message_compose(&source, "reply", "", english).unwrap();
        assert_eq!(reply.to, "Helpdesk <help@example.com>");
    }

    #[test]
    fn forward_uses_the_alias_that_received_the_message() {
        let mut source = source();
        source.to = vec![address("Alex at work", "work@example.net")];
        let prepared = prepare_message_compose(&source, "forward", "", english).unwrap();
        assert_eq!(prepared.sender_email, "work@example.net");
    }

    #[test]
    fn a_reply_quotes_the_original_without_its_signature() {
        let mut source = source();
        source.html_body = None;
        let body = "The plan is ready.\n\n-- \nMaya\nBuild team";
        let reply = prepare_message_compose(&source, "reply", body, english).unwrap();
        let quote = reply.quote.unwrap();
        assert!(
            quote.plain.ends_with("> The plan is ready."),
            "{}",
            quote.plain
        );
        assert!(!quote.plain.contains("Maya\n"), "{}", quote.plain);
        assert!(!quote.html.contains("Build team"), "{}", quote.html);
        // A forward passes the whole message on.
        let forward = prepare_message_compose(&source, "forward", body, english).unwrap();
        assert!(forward.quote.unwrap().plain.ends_with("Build team"));
    }

    #[test]
    fn forward_starts_unaddressed_and_does_not_join_the_original_thread() {
        let prepared =
            prepare_message_compose(&source(), "forward", "Rendered body", english).unwrap();

        assert!(prepared.to.is_empty());
        assert!(prepared.cc.is_empty());
        assert_eq!(prepared.subject, "Fwd: Launch plan");
        let quote = prepared.quote.unwrap();
        assert!(quote.forward);
        assert!(
            quote
                .plain
                .starts_with("---------- Forwarded message ----------")
        );
        assert!(quote.plain.ends_with("Rendered body"));
        assert_eq!(prepared.intent.mode, "forward");
        assert_eq!(prepared.intent.in_reply_to_message_id, None);
    }

    #[test]
    fn a_message_edited_as_new_is_the_message_as_it_was_and_no_reply() {
        let prepared =
            prepare_message_compose(&source(), "edit_as_new", "Rendered body\n\n", english)
                .unwrap();

        assert_eq!(prepared.account_id, 7);
        assert_eq!(
            prepared.to, "Alex <alex@example.com>, Jon <jon@example.com>",
            "the same recipients, the account's own address too"
        );
        assert_eq!(
            prepared.cc,
            "Jon Duplicate <JON@example.com>, Lena <lena@example.com>"
        );
        assert_eq!(prepared.subject, "Launch plan", "no prefix");
        assert_eq!(prepared.body, "Rendered body");
        assert_eq!(prepared.intent, ComposeIntent::default());
        // Received: sent from the address it reached.
        assert_eq!(prepared.sender_email, "alex@example.com");

        // Sent from an alias: sent from it again.
        let mut sent = source();
        sent.from = address("Alex at work", "work@example.net");
        let prepared = prepare_message_compose(&sent, "edit_as_new", "", english).unwrap();
        assert_eq!(prepared.sender_email, "work@example.net");
        assert_eq!(prepared.body, "First line\nSecond line");
        assert!(prepared.saved.is_none(), "no HTML to keep");

        // Its HTML comes with the plain text it was sent with, which the
        // HTML has to match for its formatting to be kept.
        sent.html_body = Some("<div>First line</div><div>Second line</div>".to_owned());
        let prepared =
            prepare_message_compose(&sent, "edit_as_new", "Rendered body", english).unwrap();
        let saved = prepared.saved.unwrap();
        assert_eq!(saved.html, "<div>First line</div><div>Second line</div>");
        assert_eq!(saved.text, sent.text_body);
        assert_eq!(prepared.body, "Rendered body");
    }

    #[test]
    fn quotation_headers_use_the_interface_wording_and_date_format() {
        let sent_at = date_format::current().date_time(
            DateStyle::WeekdayMedium,
            Local
                .timestamp_millis_opt(source().date)
                .unwrap()
                .naive_local(),
        );
        let reply = prepare_message_compose(&source(), "reply", "", english).unwrap();
        assert_eq!(
            reply.quote.unwrap().plain,
            format!("On {sent_at}, Maya <maya@example.com> wrote:\n> First line\n> Second line")
        );

        let forward = prepare_message_compose(&source(), "forward", "", english).unwrap();
        assert_eq!(
            forward.quote.unwrap().plain,
            format!(
                "---------- Forwarded message ----------\nFrom: Maya <maya@example.com>\n\
                 Date: {sent_at}\nSubject: Launch plan\n\
                 To: Alex <alex@example.com>, Jon <jon@example.com>\n\nFirst line\nSecond line"
            )
        );

        let shouted = |message: UiMessage| message.english().to_uppercase();
        let forward = prepare_message_compose(&source(), "forward", "", shouted).unwrap();
        assert!(forward.quote.unwrap().plain.starts_with(
            "---------- FORWARDED MESSAGE ----------\nFROM: MAYA <MAYA@EXAMPLE.COM>\nDATE: "
        ));
        let mut undated = source();
        undated.date = i64::MAX;
        let reply = prepare_message_compose(&undated, "reply", "", english).unwrap();
        assert!(
            reply
                .quote
                .unwrap()
                .plain
                .starts_with("Maya <maya@example.com> wrote:\n> First line")
        );

        // An HTML original is quoted as HTML.
        let mut html = source();
        html.html_body = Some("<body><p>First <b>line</b></p></body>".to_owned());
        let reply = prepare_message_compose(&html, "reply", "", english).unwrap();
        assert!(
            reply
                .quote
                .unwrap()
                .html
                .contains("<p>First <b>line</b></p></blockquote>")
        );
    }

    #[test]
    fn reply_subject_does_not_stack_prefixes() {
        let mut reply = source();
        reply.subject = "RE: Launch plan".to_owned();
        assert_eq!(
            prepare_message_compose(&reply, "reply", "", english)
                .unwrap()
                .subject,
            "RE: Launch plan"
        );

        reply.subject = "FW: Launch plan".to_owned();
        assert_eq!(
            prepare_message_compose(&reply, "forward", "", english)
                .unwrap()
                .subject,
            "FW: Launch plan"
        );
    }

    #[test]
    fn recipient_query_uses_text_after_last_separator_including_newlines() {
        assert_eq!(compose_recipient_query("ada@example.com, gr"), "gr");
        assert_eq!(compose_recipient_query("ada@example.com; gr"), "gr");
        assert_eq!(compose_recipient_query("ada@example.com\ngr"), "gr");
    }

    #[test]
    fn completing_a_contact_keeps_the_selected_mailbox_and_the_next_recipient() {
        for name in [
            "Doe, Jane",
            "Jane\\\" Doe",
            "Jane\r\nDoe",
            "other@sender.example",
        ] {
            let selected = address(name, "jane@sender.example");
            let completed = complete_compose_recipient("ja", &selected);
            assert!(!completed.contains(['\r', '\n']));
            assert!(!completed.contains("other@sender.example"));
            let field = format!("{completed}next@sender.example");
            let emails = crate::recipient_field::recipient_entries(&field)
                .map(|entry| crate::recipient_field::parse_address(entry).unwrap().email)
                .collect::<Vec<_>>();
            assert_eq!(emails, ["jane@sender.example", "next@sender.example"]);
        }
        for name in ["other\u{200a}@\u{200a}sender", "\u{200b}"] {
            assert_eq!(
                complete_compose_recipient("ja", &address(name, "jane@sender.example")),
                "jane@sender.example, "
            );
        }
        let jane = address("Doe, Jane @ Berlin", "jane@sender.example");
        assert_eq!(
            complete_compose_recipient("ja", &jane),
            "\"Doe, Jane @ Berlin\" <jane@sender.example>, "
        );
    }

    #[test]
    fn completing_a_quoted_directory_name_preserves_every_other_recipient() {
        let field = r#""Rex, Jamie" <jamie@example.com>, "Doe, Ja"#;
        assert_eq!(compose_recipient_query(field), r#""Doe, Ja"#);
        let jane = address(r#"Doe, Jane "JJ""#, "jane@example.com");
        let text = complete_compose_recipient(field, &jane);
        let addresses = recipient_field::recipient_entries(&text)
            .map(|entry| recipient_field::parse_address(entry).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            addresses,
            [address("Rex, Jamie", "jamie@example.com"), jane]
        );
    }

    #[test]
    fn complete_recipient_keeps_newline_separated_prefix_usable() {
        let completed = complete_compose_recipient(
            "ada@example.com\ngr",
            &address("Grace", "grace@example.com"),
        );
        assert_eq!(completed, "ada@example.com, Grace <grace@example.com>, ");
    }

    #[test]
    fn a_file_chip_gives_its_format_and_its_size_as_the_language_writes_it() {
        let file = |name: &str| ComposeFile {
            path: std::path::Path::new("/imports").join(name),
            filename: name.to_owned(),
            size: 3 * 1024 * 1024 / 2,
            _import: None,
            shrinkable: false,
            original: None,
        };
        crate::number_format::set_language("en");
        let report = attachment_row(&file("report.pdf"));
        assert_eq!(report.name, "report.pdf");
        assert_eq!(report.format, "PDF");
        assert_eq!(report.size, "1.5\u{a0}MB");
        // Without an extension there's no format to show, and the chip words the file.
        assert_eq!(attachment_row(&file("README")).format, "");
        assert_eq!(attachment_row(&file("notes.")).format, "");
        crate::number_format::set_language("fr");
        assert_eq!(attachment_row(&file("report.pdf")).size, "1,5\u{a0}Mo");
    }
}
