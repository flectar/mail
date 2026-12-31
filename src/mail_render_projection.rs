//! Slint projection for mailbox fixtures and rendered message frames.

use super::*;
use crate::email_document::{ScannedHtml, pictures::PictureFile};
use flectar_mail_core::tasks::SpawnTask as _;

/// Account headings and standard mailboxes for fixture rows. Fixtures carry
/// folder names rather than folder ids, so custom folders are not projected.
#[cfg(test)]
pub(super) fn fixture_mailboxes(messages: &[MailMessage]) -> Vec<MailboxEntry> {
    let mut accounts: Vec<(i64, &str)> = Vec::new();
    for message in messages {
        if !accounts.iter().any(|(id, _)| *id == message.account_id) {
            accounts.push((message.account_id, &message.account));
        }
    }

    let mut entries = Vec::new();
    for (account_id, account) in accounts {
        let account_messages = || {
            messages
                .iter()
                .filter(move |message| message.account_id == account_id)
        };
        entries.push(MailboxEntry {
            account_id,
            folder_id: -1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: false,
            can_create_children: true,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            mail_rights: Default::default(),
            label: account.to_owned(),
            scope: None,
            context: account.to_owned(),
            detail: "Account folders".to_owned(),
            avatar: avatar_initials(account),
            is_account: true,
            spam_trash_overlap: 0,
            // A collapsed account adds up its folders' badges.
            count: 0,
        });

        for mailbox in StandardMailbox::ALL {
            let scope = Scope::Account {
                account_id,
                mailbox,
            };
            entries.push(MailboxEntry {
                account_id,
                folder_id: -1,
                parent_folder_id: -1,
                depth: 0,
                has_children: false,
                is_standard: true,
                is_selectable: true,
                can_create_children: false,
                can_rename: false,
                can_delete: false,
                can_hide: false,
                mail_rights: Default::default(),
                label: mailbox.label().to_owned(),
                scope: Some(scope),
                context: account.to_owned(),
                detail: String::new(),
                avatar: String::new(),
                is_account: false,
                spam_trash_overlap: 0,
                count: u32::try_from(
                    account_messages()
                        .filter(|message| scope_matches(message, scope))
                        .count(),
                )
                .unwrap_or(u32::MAX),
            });
        }
    }
    entries
}

pub(super) fn avatar_initials(label: &str) -> String {
    let mut words = label
        .split_whitespace()
        .filter_map(|word| word.chars().next());
    let Some(first) = words.next() else {
        return "?".to_owned();
    };
    let second = words.next();
    second.map_or_else(
        || first.to_uppercase().collect(),
        |second| format!("{}{}", first.to_uppercase(), second.to_uppercase()),
    )
}

pub(super) fn update_email_selection(
    host: &ReaderRef,
    email_renderer: &Rc<RefCell<GpuEmailRenderer>>,
) {
    let ui = host.ui();
    let renderer = email_renderer.borrow();
    let selected_text = renderer.selected_text().unwrap_or_default();
    if ui.get_selected_text().as_str() != selected_text {
        crate::reader_clipboard::set_primary(&selected_text);
    }
    ui.set_selected_text(selected_text.into());
    ui.set_has_selection(renderer.has_selection());
}

pub(super) fn email_viewport_size(host: &ReaderRef) -> (f32, f32) {
    let ui = host.ui();
    let width = ui.get_email_viewport_width();
    let height = ui.get_email_viewport_height();
    // Before Slint's first layout pass these output properties can still be
    // zero. Use the fallback canvas only for that initial frame.
    if width <= 1.0 || height <= 1.0 {
        (520.0, 900.0)
    } else {
        (width, height)
    }
}

/// The text `html` would show in this reader, while that shows something else.
/// Laid out by a renderer of its own, so what is shown stays as it is and
/// nothing is loaded.
pub(super) fn text_shown(host: &ReaderRef, html: &str) -> Option<String> {
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_appearance(crate::message_appearance::EmailAppearance::of(
        &host.colors(),
    ));
    let (width, height) = email_viewport_size(host);
    renderer.prepare_for(width, height, host.window().scale_factor());
    renderer
        .prepare_email_html(html, false)
        .inspect_err(|error| tracing::warn!(%error, "a message's own text could not be read"))
        .ok()
        .map(|email| email.plain_text())
}

/// Remove every actionable part of the previous body on empty/error transitions.
/// Source and fallback text are owned by the caller and remain readable.
pub(super) fn clear_reader_projection(host: &ReaderRef) {
    let ui = host.ui();
    let send_later = host.send_later();
    send_later.set_open_send_time(Default::default());
    send_later.set_open_send_error(Default::default());
    send_later.set_open_send_uncertain(false);
    send_later.set_open_send_waiting(false);
    let reminder = host.reminder();
    reminder.set_open_remind_time(Default::default());
    reminder.set_open_due(false);
    reminder.set_can_remind(false);
    host.colors().set_original(false);
    host.preferences().invoke_close_reader();
    host.unsubscribe().set_available(false);
    host.email().set_reply_list(Default::default());
    let block = host.block_sender();
    block.set_available(false);
    block.set_blocked(false);
    crate::sender_contact::clear(host);
    crate::invitation::clear(host);
    crate::read_receipts::clear(host);
    crate::refused_recipients::clear(host);
    let reader = host.email();
    reader.set_available(false);
    reader.set_body_pending(false);
    reader.set_body_failure("".into());
    reader.set_reader_mode(false);
    reader.set_find_open(false);
    reader.set_find_status("".into());
    reader.set_destination("".into());
    reader.set_context_link("".into());
    reader.set_width_ratio(1.0);
    reader.set_failed_images(0);
    reader.set_quote(ReaderQuote::default());
    reader.set_limited_images(0);
    reader.set_items(ModelRc::default());
    reader.set_images(ModelRc::default());
    hide_selection(&reader);
    ui.set_email_tiles(ModelRc::default());
    ui.set_email_links(ModelRc::default());
    ui.set_selected_text("".into());
    ui.set_has_selection(false);
    ui.set_remote_images_shown(false);
    ui.set_large_pictures(false);
}

/// Ask again for a body that couldn't be downloaded. The reader shows it
/// loading until the core's update loads the message again (#1116).
pub(super) fn retry_body(
    host: &ReaderRef,
    core: Option<CoreMailSource>,
    runtime: &tokio::runtime::Handle,
    message_id: i32,
) {
    let Some(core) = core else {
        return;
    };
    host.email().set_body_failure("".into());
    runtime.spawn_task(async move { core.retry_body(i64::from(message_id)).await });
}

/// `address` shortened for a menu (flectar_mail_core::link_safety).
pub(super) fn email_within(address: &str, room: i32) -> String {
    let room = usize::try_from(room).unwrap_or_default();
    flectar_mail_core::link_safety::shown_email_within(address, room)
}

/// A name and address as one mailbox for the clipboard, as a header writes it
/// (RFC 5322 section 3.4): a name that isn't plain words is quoted, so it
/// pastes back as one recipient. Non-ASCII names stay as they are (RFC 6532).
pub(super) fn mailbox_text(name: &str, address: &str) -> String {
    let address = address.trim();
    let name = name.chars().filter(|c| !c.is_control()).collect::<String>();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.eq_ignore_ascii_case(address) {
        return address.to_owned();
    }
    // `atext` from RFC 5322 section 3.2.3, plus RFC 6532's UTF-8.
    let plain_word =
        |c: char| c.is_ascii_alphanumeric() || !c.is_ascii() || "!#$%&'*+-/=?^_`{|}~".contains(c);
    if name.chars().all(|c| c == ' ' || plain_word(c)) {
        format!("{name} <{address}>")
    } else {
        let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{quoted}\" <{address}>")
    }
}

/// When the open draft goes out, or why it hasn't.
pub(super) fn project_send_later(host: &ReaderRef, email: &MailMessage) {
    let send_later = host.send_later();
    send_later.set_open_send_time(
        email
            .send_at
            .map(|at| mail_view_model::upcoming_time(at, &Local::now()))
            .unwrap_or_default()
            .into(),
    );
    send_later.set_open_send_error(email.send_error.clone().unwrap_or_default().into());
    send_later.set_open_send_uncertain(email.send_uncertain);
    send_later.set_open_send_waiting(email.send_waiting);
}

/// Who a message is from and to, each with their address, and when it was
/// sent, as the reader's details list them. Each person says whether they
/// can be saved as a contact, which no one can be when it is `withheld`,
/// nor the user's `own` addresses or the sender of mail the user sent
/// (`sender_contact::offered`).
pub(super) fn message_details(
    email: &MailMessage,
    withheld: bool,
    own: &[String],
) -> MessageDetails {
    let shown_email = flectar_mail_core::link_safety::shown_email;
    let person = |name: Option<&str>, address: &str, offered: bool| {
        let shown = shown_email(address);
        let name = name
            .map(str::trim)
            .filter(|name| {
                !name.is_empty()
                    && !name.eq_ignore_ascii_case(address)
                    && !name.eq_ignore_ascii_case(&shown)
            })
            .unwrap_or_default();
        MessagePerson {
            text: if name.is_empty() {
                shown.into()
            } else {
                format!("{name} <{shown}>").into()
            },
            name: name.into(),
            address: address.into(),
            offered,
            saved: false,
        }
    };
    let people = |people: &[flectar_mail_core::models::Address]| {
        ModelRc::new(VecModel::from(
            people
                .iter()
                .map(|someone| {
                    let offered = crate::sender_contact::offered(&someone.email, withheld, own);
                    person(someone.name.as_deref(), someone.email.trim(), offered)
                })
                .collect::<Vec<_>>(),
        ))
    };
    let date = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(email.date_ms)
        .filter(|_| email.date_ms > 0)
        .map(|date| {
            date_format::current().date_time(
                date_format::DateStyle::WeekdayMedium,
                date.with_timezone(&Local).naive_local(),
            )
        })
        .unwrap_or_default();
    let reply_to = email.reply_to_line.as_ref();
    MessageDetails {
        from: person(
            Some(&email.sender),
            &email.address,
            crate::sender_contact::sender_offered(email, withheld, own),
        ),
        to: people(&email.to_people),
        cc: people(&email.cc_people),
        date: date.into(),
        reply_to: ModelRc::new(VecModel::from(
            email
                .reply_to_people
                .iter()
                .map(|a| person(a.name.as_deref(), a.email.trim(), false).text)
                .collect::<Vec<_>>(),
        )),
        reply_to_addresses: reply_to
            .map(|reply_to| {
                reply_to
                    .addresses
                    .iter()
                    .map(|address| shown_email(&address.email))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
            .into(),
        reply_to_warning: reply_to.is_some_and(|reply_to| reply_to.warning),
    }
}

/// A sender name shown in the reader header: when it looks like an email
/// address, apply the same lookalike domain ASCII check as the address line.
pub(super) fn shown_sender(sender: &str) -> String {
    if sender.contains('@') {
        flectar_mail_core::link_safety::shown_email(sender)
    } else {
        sender.to_owned()
    }
}

/// The HTML of a message: its own, a page of its text, or one of its preview
/// while its body isn't here.
pub(super) fn html_source(email: &MailMessage) -> MessagePage {
    let text = || email.text.as_deref().filter(|text| !text.trim().is_empty());
    email
        .html
        .clone()
        .or_else(|| text().map(|text| mail::text_page(text).into()))
        .unwrap_or_else(|| preview_document(&email.preview).into())
}

/// `page` read to be laid out, with where its pictures are.
pub(super) fn scanned(page: &MessagePage) -> ScannedHtml {
    let file = |file: &flectar_mail_core::message_page::PictureFile| PictureFile {
        path: file.path.clone(),
        len: file.len,
        address_len: file.whole_len(),
        coming: file.coming.clone().map(crate::remote::once_here),
    };
    let files = page.files().iter();
    let files = files.map(|(address, picture)| (address.clone(), file(picture)));
    ScannedHtml::with_files(
        Arc::clone(page.short()),
        page.whole_len(),
        Arc::new(files.collect()),
    )
}

/// Whatever holds the text of the message shown asks for it again.
fn text_changed(ui: &ReaderUi) {
    ui.set_plain_text_version(ui.get_plain_text_version().wrapping_add(1));
}

pub(super) fn apply_email(
    host: &ReaderRef,
    email: MailMessage,
    email_renderer: &Rc<RefCell<GpuEmailRenderer>>,
    use_wgpu: bool,
    allow_remote_images: bool,
) -> Result<(), String> {
    let ui = host.ui();
    let address = flectar_mail_core::link_safety::shown_email(&email.address);
    ui.set_selected_sender(shown_sender(&email.sender).into());
    ui.set_selected_address(address.into());
    ui.set_selected_subject(email.subject.clone().into());
    ui.set_selected_time(message_time(email.date_ms, &Local::now()).into());
    ui.set_selected_to(email.to.clone().into());
    let own = crate::sender_contact::own_addresses();
    // No one is offered from a draft, nor from the list's row that stands in
    // for the message while its conversation loads.
    let withheld = email.is_unsent() || !crate::sender_contact::loaded(host, &email);
    ui.set_selected_details(message_details(&email, withheld, &own));
    ui.set_selected_label(email.label.clone().into());
    ui.set_selected_is_draft(email.opens_as_draft());
    ui.set_selected_draft_moves(email.is_draft_elsewhere());
    project_send_later(host, &email);
    ui.set_selected_initials(email.initials.clone().into());
    ui.set_selected_avatar_tone(crate::avatar_tone::avatar_tone(&email.address));
    ui.set_selected_starred(email.starred);
    ui.set_selected_unread(email.unread);
    ui.set_selected_sender_verification(email.sender_verification.clone().into());
    host.unsubscribe().set_available(email.can_unsubscribe);
    host.email()
        .set_reply_list(email.reply_list.clone().unwrap_or_default().into());
    let block = host.block_sender();
    block.set_available(email.can_block);
    block.set_offered(email.sender_blocked || !email.in_shared_mailbox);
    block.set_blocked(email.sender_blocked);
    crate::sender_contact::project(host, &email, withheld, &own);
    crate::text_encoding::project(host, &email);
    crate::invitation::project(host, &email);
    crate::read_receipts::project(host, &email);
    crate::refused_recipients::project(host, &email);
    crate::quick_reply::project(host, &email);
    crate::translation::project(host, &email);
    crate::ai_features::project(host, &email);
    let reader = host.email();
    reader.set_body_pending(email.body_pending);
    reader.set_body_failure(email.body_failure.as_str().into());
    let same_message = reader.get_message_id() == email.id;
    crate::remote_images::project(host, &email, same_message && !allow_remote_images);
    let mut scroll = if same_message {
        ui.get_email_scroll_y()
    } else {
        0.0
    };
    if !same_message {
        host.colors().set_original(false);
        host.preferences().invoke_close_reader();
        reader.set_auto_fit(true);
        email_renderer.borrow_mut().set_auto_fit(true);
        reader.set_message_id(email.id);
        reader.set_default_view_applied(false);
        reader.set_query("".into());
        reader.set_find_status("".into());
        reader.set_notice("".into());
        reader.set_destination("".into());
        reader.set_unshown(false);
    }
    crate::attachment_controller::project(host, &email, same_message);
    ui.set_email_scroll_y(scroll);

    // A message the user translated shows its translation (#240), and plain
    // text shows laid out for reading (#544).
    let translation = crate::translation::shown_html(i64::from(email.id)).map(MessagePage::from);
    email_renderer
        .borrow_mut()
        .set_appearance(crate::message_appearance::EmailAppearance::of(
            &host.colors(),
        ));
    // An earlier message can arrive while this one is read. What shows by then
    // stays where it is.
    let repeated_end = email_renderer
        .borrow()
        .repeated_end
        .clone()
        .filter(|_| same_message);
    let look = email_renderer.borrow().appearance();
    let left_end = email_renderer
        .borrow()
        .left_end
        .clone()
        .filter(|(id, _)| *id == email.id)
        .map(|(_, end)| end)
        .filter(|end| {
            let compared = end.messages.is_empty() || end.look == look.number();
            if !compared {
                // Other colors open what is folded, as in a message that shows.
                renderer::set_quote_opened(email.id, true);
            }
            compared
        });
    let repeated_end = left_end
        .or(repeated_end)
        .unwrap_or_else(|| email.repeated_end.clone());
    let plain = translation
        .is_none()
        .then(|| crate::plain_text_view::shown_html(&email, repeated_end.text.as_deref()))
        .flatten()
        .map(MessagePage::from);
    reader.set_plain_text(translation.is_none() && crate::plain_text_view::shows_plain(&email));
    reader.set_html_part(email.html_part);
    reader.set_opens_in_reader_mode(crate::plain_text_view::opens_in_reader_mode(&email));
    // Once its body is in, the message opens the way messages show.
    if email.has_body() && !email.body_pending && !reader.get_default_view_applied() {
        reader.set_default_view_applied(true);
        reader.set_reader_mode(reader.get_opens_in_reader_mode());
    }
    let page = translation.or(plain).unwrap_or_else(|| html_source(&email));
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    page.short().hash(&mut hash);
    let key = (hash.finish(), allow_remote_images);
    if same_message && email_renderer.borrow().loaded_key == Some(key) {
        // Reader mode came on just now if the body reads as its preview did.
        if reader.get_reader_mode() && reader.get_items().row_count() == 0 {
            publish_reader_items(host, &email_renderer.borrow());
        }
        return Ok(());
    }
    let scanned = scanned(&page);
    let blocked =
        cfg!(feature = "remote-content") && !allow_remote_images && scanned.has_remote_images();
    if same_message && scroll < 0.0 && ui.get_remote_images_blocked() != blocked {
        // The pane measures the banner even while it's hidden, so this is
        // the room it takes or gives back above the text being read. At the
        // top the sender stays in view, and the text makes the room.
        let banner = ui.get_email_banner_height();
        scroll = (scroll + if blocked { -banner } else { banner }).min(0.0);
    }
    // The source is the message's own, translated or not.
    if ui.get_source_mode() {
        let page = html_source(&email);
        if page.files().is_empty() {
            ui.set_selected_source(page.short().as_ref().into());
        } else {
            // Its pictures are read once the reader's state has the message.
            let reader = host.host();
            let _ = slint::spawn_local(async move {
                if let Some(reader) = reader.upgrade() {
                    reader.ui().invoke_html_source();
                }
            });
        }
    }
    ui.set_remote_images_blocked(blocked);
    ui.set_remote_images_shown(allow_remote_images && scanned.has_remote_images());
    // Those of the message before. Its own are counted once they are in.
    ui.set_large_pictures(false);
    ui.set_email_scroll_y(scroll);
    let (viewport_width, viewport_height) = email_viewport_size(host);
    let scale = host.window().scale_factor();
    email_renderer
        .borrow_mut()
        .prepare_for(viewport_width, viewport_height, scale);
    let loaded = email.has_body() && !email.body_pending;
    let repeated = renderer::Repeated {
        end: kept_messages::shown_end(&email, &repeated_end, look),
        open: renderer::quote_is_opened(email.id),
    };
    {
        let mut renderer = email_renderer.borrow_mut();
        renderer.repeated_end = loaded.then_some(repeated_end);
        if loaded {
            renderer.left_end = None;
        }
    }
    let bookmark = if same_message {
        email_renderer.borrow().selection_bookmark()
    } else {
        None
    };
    // What to paint first. A message loaded again stays where it shows, and
    // more of it does once a banner above it goes. Another one, or one that
    // comes back after another screen, shows from the scroll position on. The
    // pane tells when that isn't so.
    let (top, height) = if same_message && email_renderer.borrow().has_document() {
        let (top, height) = email_renderer.borrow().visible_region();
        (top, height + ui.get_email_banner_height())
    } else {
        (-scroll, ui.get_email_viewport_height())
    };
    // Drop the old DOM, decoded images and tiles before allocating the
    // replacement. The selection above can be restored.
    email_renderer.borrow_mut().clear();
    release_email_tiles(host);
    ui.set_email_links(ModelRc::default());
    reader.set_items(ModelRc::default());
    reader.set_images(ModelRc::default());
    reader.set_quote(ReaderQuote::default());
    hide_selection(&reader);
    let prepare_result =
        email_renderer
            .borrow()
            .prepare_scanned_html(&scanned, allow_remote_images, &repeated);
    let prepared = match prepare_result {
        Ok(prepared) => prepared,
        Err(error) => {
            email_renderer.borrow_mut().clear();
            clear_reader_projection(host);
            ui.set_has_plain_text(!scanned.text().is_empty());
            text_changed(&ui);
            show_as_text(host, email_renderer, error);
            return Ok(());
        }
    };
    reader.set_available(true);
    if reader.get_unshown() {
        reader.set_unshown(false);
        reader.set_notice("".into());
        ui.set_text_mode(false);
    }
    ui.set_has_plain_text(prepared.has_text());
    text_changed(&ui);

    if !use_wgpu {
        let mut renderer = email_renderer.borrow_mut();
        renderer.set_email(prepared);
        renderer.restore_selection(bookmark);
        renderer.loaded_key = Some(key);
        renderer.set_visible_region(top, height);
        let layouts = renderer.layout_count;
        let (width, height) = email_viewport_size(host);
        let rendered =
            match renderer.render_cpu(width, height, scale, renderer::PaintExtent::InView) {
                Ok(Some(frame)) => frame,
                // Nothing is painted while the window is hidden. What is
                // selected is still that of this message.
                Ok(None) => {
                    publish_selection(&reader, &renderer);
                    drop(renderer);
                    update_email_selection(host, email_renderer);
                    return Ok(());
                }
                Err(error) => {
                    drop(renderer);
                    clear_reader_projection(host);
                    show_as_text(host, email_renderer, error);
                    return Ok(());
                }
            };
        reader.set_zoom(renderer.zoom);
        reader.set_width_ratio((renderer.layout_width / width).max(1.0));
        // Fitting it to the reader can bring in the sender's styles for
        // another width, which may hide or show text.
        if renderer.layout_count != layouts {
            text_changed(&ui);
        }
        publish_reader_items(host, &renderer);
        publish_quote(host, &renderer);
        publish_selection(&reader, &renderer);
        reader.set_images(ModelRc::new(VecModel::from(renderer.image_placeholders())));
        let missing_images = renderer.missing_image_counts();
        reader.set_failed_images(missing_images.failed);
        reader.set_limited_images(missing_images.limited);
        ui.set_large_pictures(renderer.has_large_pictures());
        reader.set_notice(renderer.notice.clone().unwrap_or_default().into());
        reader.set_revision(renderer.metadata_revision as i32);
        drop(renderer);
        update_email_selection(host, email_renderer);
        apply_cpu_frame(host, rendered);
        paint_margin_later(host, email_renderer);
        return Ok(());
    }

    let links = prepared.links.clone();
    email_renderer.borrow_mut().set_email(prepared);
    email_renderer.borrow_mut().restore_selection(bookmark);
    email_renderer.borrow_mut().loaded_key = Some(key);
    email_renderer.borrow_mut().set_visible_region(top, height);
    ui.set_email_links(ModelRc::new(VecModel::from(
        links.into_iter().map(slint_email_link).collect::<Vec<_>>(),
    )));
    update_email_selection(host, email_renderer);
    host.app()
        .set_render_status(UiMessage::plain("Message ready."));
    Ok(())
}

pub(super) fn slint_email_link(link: renderer::EmailLink) -> EmailLink {
    EmailLink {
        x: link.x,
        y: link.y,
        width: link.width,
        height: link.height,
        url: crate::link_cleaning::shown(&link.url).as_ref().into(),
        name: link.name.into(),
        text: link.text.into(),
    }
}

pub(super) fn slint_email_tile(tile: renderer::RenderedEmailTile) -> EmailTile {
    EmailTile {
        image: tile.image,
        y: tile.y,
        height: tile.height,
    }
}

#[cfg(feature = "gpu-renderer")]
pub(super) fn apply_gpu_frame(host: &ReaderRef, rendered: RenderedEmail) {
    apply_cpu_frame(host, rendered);
}

pub(super) fn apply_cpu_frame(host: &ReaderRef, rendered: RenderedEmail) {
    let ui = host.ui();
    let start = renderer::render_timings_enabled().then(std::time::Instant::now);
    ui.set_email_content_aspect(rendered.height as f32 / rendered.width.max(1) as f32);
    show_email_tiles(host, rendered.tiles);
    let links = rendered
        .links
        .into_iter()
        .map(slint_email_link)
        .collect::<Vec<_>>();
    if ui.get_email_links().iter().collect::<Vec<_>>() != links {
        ui.set_email_links(ModelRc::new(VecModel::from(links)));
    }
    host.app()
        .set_render_status(UiMessage::plain("Message ready."));
    if let Some(start) = start {
        eprintln!(
            "email Slint model update: {:.2}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// Show the tiles the renderer holds, and no others.
pub(super) fn show_email_tiles(host: &ReaderRef, tiles: Vec<renderer::RenderedEmailTile>) {
    let ui = host.ui();
    let tiles: Vec<_> = tiles.into_iter().map(slint_email_tile).collect();
    if let Some(rows) = ui
        .get_email_tiles()
        .as_any()
        .downcast_ref::<VecModel<EmailTile>>()
    {
        crate::tile_rows::show_tiles(rows, tiles, |tile| (tile.y, tile.height));
    } else {
        ui.set_email_tiles(ModelRc::new(VecModel::from(tiles)));
    }
}

/// Give back the tiles a reader shows, with their rows, as an empty row can
/// hold on to its last pixels in the renderer that drew them. The model is
/// emptied in place: a hidden or minimized window lays nothing out, and until
/// its next layout Slint keeps the rows of a model that was only replaced.
/// Their images would hold on to the pixels, and in GPU mode to the graphics
/// device they were painted with.
pub(super) fn release_email_tiles(host: &ReaderRef) {
    if let Some(rows) = host
        .ui()
        .get_email_tiles()
        .as_any()
        .downcast_ref::<VecModel<EmailTile>>()
    {
        rows.clear();
    }
}

pub(super) fn open_email_link(opener: &ExternalUrlOpener, url: &str) -> Result<(), String> {
    if !url.contains(':') {
        return Err("only absolute links can be opened".into());
    }
    let url = external_link(url).ok_or("unsupported link type")?;
    opener.open_external(url)?;
    Ok(())
}

/// `url` without the blanks around it, if it is a kind of link the app has
/// the system open: a web page, an address to write to or a number to call.
/// Not a web address that hides its site (see [`renderer::hides_its_site`]),
/// or one that can't be read to tell.
pub(crate) fn external_link(url: &str) -> Option<&str> {
    let url = url.trim();
    let (scheme, _) = url.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => url::Url::parse(url)
            .is_ok_and(|parsed| !renderer::hides_its_site(&parsed))
            .then_some(url),
        "mailto" | "tel" => Some(url),
        _ => None,
    }
}

/// Hand Reader mode the message as it lists it. Only that mode shows the list,
/// which holds the message's text over again, so it's made while the mode is on.
pub(super) fn publish_reader_items(host: &ReaderRef, renderer: &GpuEmailRenderer) {
    let reader = host.email();
    reader.set_items(if reader.get_reader_mode() {
        ModelRc::new(VecModel::from(renderer.reader_items()))
    } else {
        ModelRc::default()
    });
}

/// Show the button of what the message repeats where the body draws it, and
/// remember whether it is open, however that came: by the button, by find in
/// page or by a link within the message.
fn publish_quote(host: &ReaderRef, renderer: &GpuEmailRenderer) {
    let reader = host.email();
    let quote = renderer.quote_button();
    if let Some(quote) = &quote {
        renderer::set_quote_opened(reader.get_message_id(), quote.open);
    }
    reader.set_quote(quote.unwrap_or_default());
}

/// Show the selection, also that of a found word, where the text is now.
fn publish_selection(reader: &EmailReader, renderer: &GpuEmailRenderer) {
    let (start, end) = renderer.selection_carets();
    reader.set_selection_start(start);
    reader.set_selection_end(end);
    if renderer.overlay_selection() {
        reader.set_selection_rects(ModelRc::new(VecModel::from(renderer.selection_rects())));
    } else {
        reader.set_selection_rects(ModelRc::default());
    }
}

/// The text the selection was drawn over is gone.
fn hide_selection(reader: &EmailReader) {
    reader.set_selection_start(Default::default());
    reader.set_selection_end(Default::default());
    reader.set_selection_rects(ModelRc::default());
}

/// Show a message that couldn't be laid out or painted as text. With nothing
/// left of it to show, its text stays until it can be shown again.
pub(super) fn show_as_text(
    host: &ReaderRef,
    renderer: &Rc<RefCell<GpuEmailRenderer>>,
    error: String,
) {
    let reader = host.email();
    let unshown = !renderer.borrow().has_document();
    reader.set_notice(error.into());
    reader.set_reader_mode(false);
    reader.set_unshown(unshown);
    if unshown {
        // It then opens the way messages show.
        reader.set_default_view_applied(false);
    }
    host.ui().set_text_mode(true);
}

pub(super) fn sync_reader_metadata(host: &ReaderRef, renderer: &Rc<RefCell<GpuEmailRenderer>>) {
    let ui = host.ui();
    let renderer = renderer.borrow();
    let moved = renderer.view_moved.take();
    if moved != 0.0 {
        ui.set_email_scroll_carried(ui.get_email_scroll_carried() - moved);
        ui.set_email_scroll_y(ui.get_email_scroll_y() - moved);
    }
    let reader = host.email();
    reader.set_zoom(renderer.zoom);
    reader.set_auto_fit(renderer.auto_fit);
    reader.set_sections_changed(renderer.sections_changed());
    reader.set_available(renderer.has_document());
    if !renderer.has_document() {
        clear_reader_projection(host);
        if let Some(notice) = &renderer.notice {
            reader.set_notice(notice.clone().into());
            reader.set_unshown(true);
            ui.set_text_mode(true);
        }
        return;
    }
    // Against the width the tiles were painted for, as `apply_email` does: a
    // viewport the window hasn't reported yet would scale them up by
    // hundreds, showing only their first pixel.
    let (width, _) = email_viewport_size(host);
    reader.set_width_ratio((renderer.layout_width / width).max(1.0));
    publish_selection(&reader, &renderer);
    if reader.get_revision() == renderer.metadata_revision as i32 {
        return;
    }
    reader.set_revision(renderer.metadata_revision as i32);
    let missing_images = renderer.missing_image_counts();
    reader.set_failed_images(missing_images.failed);
    reader.set_limited_images(missing_images.limited);
    ui.set_large_pictures(renderer.has_large_pictures());
    publish_reader_items(host, &renderer);
    publish_quote(host, &renderer);
    reader.set_images(ModelRc::new(VecModel::from(renderer.image_placeholders())));
    if let Some(notice) = &renderer.notice {
        reader.set_notice(notice.clone().into());
    }
    text_changed(&ui);
}

#[cfg(test)]
mod tests {
    use super::{
        GpuEmailRenderer, MailContent, MailMessage, apply_email, mailbox_text, release_email_tiles,
        sync_reader_metadata,
    };
    use crate::{AppWindow, EmailTile, ReaderRef, ReaderUi};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::{ComponentHandle, Model, ModelRc, VecModel};
    use std::{cell::RefCell, rc::Rc};

    struct Headless(Rc<MinimalSoftwareWindow>);
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_reader_out_of_sight_gives_its_tiles_back_at_once() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let tile = EmailTile {
            image: slint::Image::from_rgba8(slint::SharedPixelBuffer::new(1, 1)),
            y: 0.0,
            height: 1.0,
        };
        let ui = app.global::<ReaderUi>();
        ui.set_email_tiles(ModelRc::new(VecModel::from(vec![tile])));
        // What the reader's rows hold until the window is laid out again.
        let shown = ui.get_email_tiles();

        release_email_tiles(&ReaderRef::main(&app));

        assert_eq!(shown.row_count(), 0);
        assert_eq!(ui.get_email_tiles().row_count(), 0);
    }

    #[test]
    fn a_body_that_arrives_leaves_the_sender_in_view() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let ui = app.global::<ReaderUi>();
        ui.set_email_banner_height(64.0);
        let renderer = Rc::new(RefCell::new(GpuEmailRenderer::default()));
        let show = |email: &MailMessage, images: bool| {
            apply_email(
                &ReaderRef::main(&app),
                email.clone(),
                &renderer,
                false,
                images,
            )
            .unwrap();
            (ui.get_remote_images_blocked(), ui.get_email_scroll_y())
        };
        let mut email = MailMessage::from(MailContent {
            id: 1,
            preview: "Hello".into(),
            body_pending: true,
            ..Default::default()
        });
        assert_eq!(show(&email, false), (false, 0.0));
        email.body_pending = false;
        email.html = Some("<p>Hello</p><img src='https://images.invalid/a.png'>".into());
        assert_eq!(show(&email, false), (true, 0.0));
        // Further down, the text being read keeps its place.
        ui.set_email_scroll_y(-200.0);
        assert_eq!(show(&email, true), (false, -136.0));
        assert_eq!(show(&email, false), (true, -200.0));
    }

    /// While the window is closed nothing is painted, and the next message can
    /// take the place of one with a photo.
    #[test]
    fn a_message_without_pictures_has_no_large_ones_while_nothing_is_painted() {
        use base64::Engine;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let host = ReaderRef::main(&app);
        let ui = app.global::<ReaderUi>();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut renderer = GpuEmailRenderer::default();
        renderer
            .configure_resources(runtime.handle().clone(), false)
            .unwrap();
        let renderer = Rc::new(RefCell::new(renderer));
        let show = |id: i32, html: String| {
            let email = MailMessage::from(MailContent {
                id,
                html: Some(html.into()),
                ..Default::default()
            });
            apply_email(&host, email, &renderer, false, false).unwrap();
        };
        let mut photo = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(1000, 800, image::Rgb([200, 30, 30]))
            .write_to(&mut photo, image::ImageFormat::Png)
            .unwrap();
        let photo = base64::engine::general_purpose::STANDARD.encode(photo.into_inner());
        show(1, format!("<img src='data:image/png;base64,{photo}'>"));
        for _ in 0..1000 {
            if ui.get_large_pictures() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            {
                let mut renderer = renderer.borrow_mut();
                renderer.poll_resources();
                renderer.render_cpu_if_needed(700, 700, 1.0).unwrap();
            }
            sync_reader_metadata(&host, &renderer);
        }
        assert!(ui.get_large_pictures(), "the photo should load");

        renderer.borrow_mut().set_suspended(true);
        show(2, "<p>Hello</p>".into());
        assert!(!ui.get_large_pictures());
    }

    #[test]
    fn copied_mailboxes_quote_names_that_are_not_plain_words() {
        assert_eq!(
            mailbox_text("Ada Lovelace", "ada@example.com"),
            "Ada Lovelace <ada@example.com>"
        );
        assert_eq!(
            mailbox_text("Doe, Jane", "jane@example.com"),
            "\"Doe, Jane\" <jane@example.com>"
        );
        assert_eq!(
            mailbox_text("J. Doe", "j@example.com"),
            "\"J. Doe\" <j@example.com>"
        );
        assert_eq!(
            mailbox_text("Say \"hi\" \\o/", "x@example.com"),
            "\"Say \\\"hi\\\" \\\\o/\" <x@example.com>"
        );
        assert_eq!(
            mailbox_text("José Müller", "jose@example.com"),
            "José Müller <jose@example.com>"
        );
        assert_eq!(
            mailbox_text("O'Brien", "ob@example.com"),
            "O'Brien <ob@example.com>"
        );
    }

    #[test]
    fn copied_mailboxes_without_a_name_are_the_address() {
        assert_eq!(mailbox_text("", "ada@example.com"), "ada@example.com");
        assert_eq!(mailbox_text("  ", "ada@example.com"), "ada@example.com");
        assert_eq!(
            mailbox_text("ADA@example.com", "ada@example.com"),
            "ada@example.com"
        );
        assert_eq!(
            mailbox_text("Ada\r\n Lovelace", "ada@example.com"),
            "Ada Lovelace <ada@example.com>"
        );
    }
}
