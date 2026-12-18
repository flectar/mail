//! One document input route for links, selection and reader controls.
use super::*;
use crate::renderer::InputModifiers;
/// The room the banner for blocked remote images takes over the body, which
/// the pane measures since its text wraps with the width.
fn banner_height(host: &ReaderRef) -> f32 {
    if host.ui().get_remote_images_blocked()
        && !host.ui().get_text_mode()
        && !host.ui().get_source_mode()
        && !host.email().get_reader_mode()
    {
        host.ui().get_email_banner_height()
    } else {
        0.0
    }
}

fn repaint_reader(host: &ReaderRef, renderer: &Rc<RefCell<GpuEmailRenderer>>, gpu: bool) {
    repaint_reader_inner(host, renderer, gpu, false);
}

fn repaint_reader_inner(
    host: &ReaderRef,
    renderer: &Rc<RefCell<GpuEmailRenderer>>,
    gpu: bool,
    incremental: bool,
) {
    if !gpu {
        let (width, height) = email_viewport_size(host);
        let result = if incremental {
            renderer.borrow_mut().render_cpu_scroll_step(
                width,
                height,
                host.window().scale_factor(),
            )
        } else {
            renderer
                .borrow_mut()
                .render_cpu_if_needed(width, height, host.window().scale_factor())
        };
        match result {
            Ok(Some(frame)) => apply_cpu_frame(host, frame),
            Ok(None) => {}
            Err(error) => {
                host.email().set_notice(error.into());
                host.email().set_reader_mode(false);
                host.ui().set_text_mode(true);
            }
        }
    }
    sync_reader_metadata(host, renderer);
    if !renderer.borrow().selection_active() {
        update_email_selection(host, renderer);
    }
    host.window().request_redraw();
}

fn schedule_scroll_frame(
    host: &ReaderRef,
    renderer: &Rc<RefCell<GpuEmailRenderer>>,
    gpu: bool,
    pending: &Rc<Cell<bool>>,
) {
    if pending.replace(true) {
        return;
    }
    let reader = host.host();
    let renderer = Rc::downgrade(renderer);
    let pending = pending.clone();
    Timer::single_shot(Duration::from_millis(16), move || {
        pending.set(false);
        if let (Some(host), Some(renderer)) = (reader.upgrade(), renderer.upgrade()) {
            repaint_reader_inner(&host, &renderer, gpu, true);
            if !gpu && renderer.borrow().needs_repaint() {
                schedule_scroll_frame(&host, &renderer, gpu, &pending);
            }
        }
    });
}

pub(super) fn register_renderer_input_callbacks(
    host: &ReaderRef,
    renderer: &Rc<RefCell<GpuEmailRenderer>>,
    gpu: bool,
    opener: ExternalUrlOpener,
) {
    renderer.borrow_mut().set_overlay_selection(!gpu);
    let reader = host.host();
    let appearance_renderer = renderer.clone();
    let appearance_pending = Rc::new(Cell::new(false));
    host.colors().on_refresh(move || {
        if appearance_pending.replace(true) {
            return;
        }
        let reader = reader.clone();
        let renderer = Rc::downgrade(&appearance_renderer);
        let pending = appearance_pending.clone();
        Timer::single_shot(Duration::ZERO, move || {
            pending.set(false);
            let (Some(host), Some(renderer)) = (reader.upgrade(), renderer.upgrade()) else {
                return;
            };
            let colors = crate::message_appearance::EmailAppearance::of(&host.colors());
            if renderer.borrow_mut().set_appearance(colors) {
                repaint_reader(&host, &renderer, gpu);
            }
            // Quotes in composers follow the main window's colors.
            if host.key() == ReaderKey::Main {
                crate::composer::message_colors_changed(host.app());
            }
        });
    });
    let open_web = move |host: &ReaderRef, url: &str| {
        if let Err(error) = open_email_link(&opener, url) {
            host.app()
                .set_render_status(UiMessage::detail("Could not open link: {}", error));
        }
    };
    let question = crate::link_warning::LinkQuestion::new(host, open_web.clone());
    // A link of the message, `text` being what it shows: a fragment scrolls
    // to its place, a mailto: link starts a message, and a web link opens,
    // after a question when it may not lead where it seems to (#257).
    let r = renderer.clone();
    let open_message_link = Rc::new(move |host: &ReaderRef, url: &str, text: &str| {
        if url.starts_with('#') {
            // The scroll below asks the renderer again, so let it go first.
            let target = r.borrow_mut().fragment_y(url);
            if let Some(y) = target {
                let y = y + banner_height(host);
                host.ui().set_email_scroll_y(-y);
                host.ui()
                    .invoke_email_scroll(y, host.ui().get_email_viewport_height());
            }
            return;
        }
        let url = crate::link_cleaning::shown(url);
        if flectar_mail_core::mailto::is_mailto(&url) {
            match host.key() {
                ReaderKey::Main => crate::mailto_links::open(host.app(), "message", [url.as_ref()]),
                #[cfg(desktop)]
                ReaderKey::Window(_) => crate::mailto_links::open_from_window(host.app(), &url),
            }
            return;
        }
        match flectar_mail_core::link_safety::warning(&url, text) {
            Some(warning) => question.ask(host, warning, url.into_owned()),
            None => open_web(host, &url),
        }
    });
    // Links from outside the body, such as an invitation's, show no text.
    let reader = host.host();
    let open = open_message_link.clone();
    host.on_open_link(move |url| {
        if let Some(host) = reader.upgrade() {
            open(&host, &url, "");
        }
    });
    let reader = host.host();
    host.email().on_open_link(move |url, text| {
        if let Some(host) = reader.upgrade() {
            open_message_link(&host, &url, &text);
        }
    });
    host.email()
        .on_shown_address(|url| flectar_mail_core::link_safety::shown_address(&url).into());
    let r = renderer.clone();
    host.email()
        .on_link_text_at(move |x, y| r.borrow().link_text_at(x, y).into());
    let r = renderer.clone();
    host.email()
        .on_text_at(move |x, y| r.borrow().text_at(x, y));
    let r = renderer.clone();
    host.email().on_link_at(move |x, y| {
        r.borrow()
            .link_at(x, y)
            .map(|url| crate::link_cleaning::shown(&url).into_owned())
            .unwrap_or_default()
            .into()
    });
    let r = renderer.clone();
    host.email().on_image_at(move |x, y| {
        r.borrow()
            .image_at(x, y)
            .map(|id| id.to_string())
            .unwrap_or_default()
            .into()
    });
    let reader = host.host();
    host.email().on_show_magnifier(move |x, y| {
        if let Some(host) = reader.upgrade() {
            let scale = host.window().scale_factor();
            crate::platform::show_magnifier(x * scale, y * scale);
        }
    });
    host.email().on_dismiss_magnifier(|| {
        crate::platform::dismiss_magnifier();
    });

    let reader = host.host();
    let r = renderer.clone();
    let pending = Rc::new(Cell::new(false));
    host.ui()
        .on_email_pointer_event(move |x, y, kind, control, shift, alt, meta| {
            let changed = r.borrow_mut().handle_pointer_event(
                x,
                y,
                &kind,
                InputModifiers::new(control, shift, alt, meta),
            );
            let activation = r.borrow_mut().take_activation();
            let Some(host) = reader.upgrade() else {
                return;
            };
            if let Some(url) = activation {
                let text = r.borrow().link_text_at(x, y);
                host.email().invoke_open_link(url.into(), text.into());
            }
            if kind == "up" || kind == "cancel" {
                update_email_selection(&host, &r);
            }
            if changed {
                let (start, end) = r.borrow().selection_carets();
                let reader_ui = host.email();
                reader_ui.set_selection_start(start);
                reader_ui.set_selection_end(end);
                if !gpu {
                    let rects = r.borrow().selection_rects();
                    reader_ui.set_selection_rects(ModelRc::new(VecModel::from(rects)));
                    host.ui().set_has_selection(r.borrow().has_selection());
                    if !r.borrow().needs_repaint() {
                        return;
                    }
                }
                if !pending.replace(true) {
                    let reader = host.host();
                    let r = Rc::downgrade(&r);
                    let pending = pending.clone();
                    Timer::single_shot(Duration::from_millis(16), move || {
                        pending.set(false);
                        if let (Some(host), Some(r)) = (reader.upgrade(), r.upgrade()) {
                            repaint_reader(&host, &r, gpu);
                        }
                    });
                }
            }
        });
    let reader = host.host();
    let r = renderer.clone();
    let scroll_pending = Rc::new(Cell::new(false));
    host.ui().on_email_scroll(move |y, height| {
        let Some(host) = reader.upgrade() else {
            return;
        };
        let dirty = r
            .borrow_mut()
            .set_visible_region((y - banner_height(&host)).max(0.0), height);
        if !gpu && r.borrow().has_selection() {
            let rects = r.borrow().selection_rects();
            host.email()
                .set_selection_rects(ModelRc::new(VecModel::from(rects)));
        }
        if dirty {
            schedule_scroll_frame(&host, &r, gpu, &scroll_pending);
        }
    });
    let reader = host.host();
    let r = renderer.clone();
    host.ui()
        .on_email_key_event(move |text, pressed, repeat, control, shift, alt, meta| {
            let copied = r.borrow_mut().handle_key_event(
                &text,
                pressed,
                repeat,
                InputModifiers::new(control, shift, alt, meta),
            );
            if let Some(host) = reader.upgrade() {
                if let Some(text) = copied {
                    copy_text(&host, text);
                }
                if r.borrow().needs_repaint() {
                    let caret = r.borrow().focus_caret();
                    if caret.valid {
                        let top = (-host.ui().get_email_scroll_y() - banner_height(&host)).max(0.0);
                        let height = host.ui().get_email_viewport_height();
                        let y = if caret.y < top {
                            caret.y
                        } else if caret.y + caret.height > top + height {
                            caret.y + caret.height - height
                        } else {
                            top
                        };
                        host.ui().set_email_scroll_y(-y - banner_height(&host));
                        r.borrow_mut().set_visible_region(y, height);
                    }
                    repaint_reader(&host, &r, gpu);
                }
            }
        });
    let reader = host.host();
    let r = renderer.clone();
    host.ui().on_select_email_text(move || {
        r.borrow_mut().select_all();
        if let Some(host) = reader.upgrade() {
            repaint_reader(&host, &r, gpu);
        }
    });
    let reader = host.host();
    host.ui().on_copy_email_status(move |status| {
        if let Some(host) = reader.upgrade() {
            match status.as_str() {
                "Copied HTML source" => host
                    .app()
                    .set_render_status(UiMessage::plain("Copied HTML source")),
                "Copied selected text" => host
                    .app()
                    .set_render_status(UiMessage::plain("Copied selected text")),
                "Copied email text" => host
                    .app()
                    .set_render_status(UiMessage::plain("Copied email text")),
                "Copied link" => host
                    .app()
                    .set_render_status(UiMessage::plain("Copied link")),
                "Copied the message source" => host
                    .app()
                    .set_render_status(UiMessage::plain("Copied the message source")),
                _ => {}
            }
        }
    });
    let reader = host.host();
    let r = renderer.clone();
    host.email().on_find(move |query, direction| {
        let (index, count, y) = r.borrow_mut().find(&query, direction);
        if let Some(host) = reader.upgrade() {
            host.email()
                .set_find_status(format!("{index} / {count}").into());
            if let Some(y) = y {
                host.ui().set_email_scroll_y(-y - banner_height(&host));
                r.borrow_mut()
                    .set_visible_region(y, host.ui().get_email_viewport_height());
            }
            repaint_reader(&host, &r, gpu);
        }
    });
    let reader = host.host();
    let r = renderer.clone();
    host.email().on_find_closed(move || {
        r.borrow_mut().end_find();
        if let Some(host) = reader.upgrade() {
            repaint_reader(&host, &r, gpu);
        }
    });
    let reader = host.host();
    let r = renderer.clone();
    host.email().on_toggle_section(move |section| {
        let (Some(host), Ok(section)) = (reader.upgrade(), usize::try_from(section)) else {
            return;
        };
        let toggled = r.borrow_mut().toggle_section(section);
        if toggled {
            repaint_reader(&host, &r, gpu);
        }
    });
    let reader = host.host();
    let r = renderer.clone();
    host.email().on_command(move |command| {
        let Some(host) = reader.upgrade() else {
            return;
        };
        let reader = host.email();
        let requested_zoom =
            crate::preview_controls::resolve_zoom(&command, r.borrow().zoom, 0.5, 3.0);
        let command = if command.starts_with("zoom-set:") {
            "zoom-set"
        } else {
            command.as_str()
        };
        match command {
            "viewport" => repaint_reader(&host, &r, gpu),
            "plain-text" => crate::plain_text_view::switch_shown(&host),
            "zoom-set" | "zoom-in" | "zoom-out" | "zoom-reset" | "fit" => {
                let old = r.borrow().zoom;
                let zoom = match command {
                    "zoom-set" => {
                        let Some(zoom) = requested_zoom else {
                            reader.set_zoom_revision(reader.get_zoom_revision().wrapping_add(1));
                            return;
                        };
                        zoom
                    }
                    "zoom-in" => old * 1.2,
                    "zoom-out" => old / 1.2,
                    "fit" => old / reader.get_width_ratio().max(1.0),
                    _ => 1.0,
                }
                .clamp(0.5, 3.0);
                r.borrow_mut().set_auto_fit(command == "fit");
                reader.set_auto_fit(command == "fit");
                r.borrow_mut().set_zoom(zoom);
                reader.set_zoom(zoom);
                reader.set_zoom_revision(reader.get_zoom_revision().wrapping_add(1));
                let banner = banner_height(&host);
                let scroll = -host.ui().get_email_scroll_y();
                let scroll = if scroll < banner {
                    scroll
                } else {
                    banner + (scroll - banner) * zoom / old
                };
                host.ui().set_email_scroll_y(-scroll);
                r.borrow_mut().set_visible_region(
                    (scroll - banner).max(0.0),
                    host.ui().get_email_viewport_height(),
                );
                repaint_reader(&host, &r, gpu);
            }
            "clear-selection" => {
                r.borrow_mut().clear_selection();
                repaint_reader(&host, &r, gpu);
            }
            "copy-rich" => {
                let renderer = r.borrow();
                let text = renderer.selected_text().unwrap_or_default();
                let html = renderer.selected_html();
                if !crate::reader_clipboard::set_html(&html, &text) {
                    copy_text(&host, text);
                }
            }
            "copy-all" => copy_text(&host, r.borrow().plain_text()),
            _ => {}
        }
    });
}
pub(super) fn copy_text(host: &ReaderRef, text: String) {
    host.ui().set_clipboard_request(text.into());
    host.ui()
        .set_clipboard_request_id(host.ui().get_clipboard_request_id().wrapping_add(1));
}
