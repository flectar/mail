//! The reader's attachment section must hold every row it lists, so the last
//! attachment ends above the message actions however many there are.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AccessibleRole, ComplexText, SimpleText};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings, UiDirection } from "../ui/design-system.slint";
    export { MailAttachment, MailAttachments } from "../ui/models.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderAttachmentsHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 1000px;
        out property <string> composed;

        init => {
            // Plain text fits its body, the attachments and the actions in
            // the viewport, so the whole section is on screen.
            ReaderUi.text_mode = true;
            ReaderUi.selected_sender = "Sender";
            ReaderUi.selected_subject = "Files";
            ReaderUi.selected_plain_text = "The attached report";
        }
        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            compose_message_action(action) => { root.composed = action; }
            emails: [{ id: 1, sender: "Sender", subject: "Files", selected: true }];
            list_entries: [
                { email_index: 0, email: { id: 1, sender: "Sender", subject: "Files", selected: true } },
            ];
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            avatar-bg: AppTheme.avatar-bg;
            avatar-selected-bg: AppTheme.avatar-selected-bg;
            body-text: AppTheme.body;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            faint-text: AppTheme.faint;
            heading: AppTheme.heading;
            muted-control-bg: AppTheme.muted-control-bg;
            muted-text: AppTheme.muted;
            secondary-text: AppTheme.secondary;
            selected-row: AppTheme.selected-row;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            title-color: AppTheme.title;
        }
    }
}

const WIDTH: u32 = 1200;
const HEIGHT: u32 = 1000;

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

/// The shown element whose accessible `property` is `value`, of `role` if given.
fn find(
    window: &slint::Window,
    property: AccessibleStringProperty,
    value: &str,
    role: Option<AccessibleRole>,
) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && role.is_none_or(|role| item.accessible_role() == role)
            && item.accessible_string_property(property).as_deref() == Some(value)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Top and bottom edges in the window.
fn vertical_bounds(item: &ItemRc) -> (f32, f32) {
    let geometry = item.geometry();
    let top = item.map_to_window(geometry.origin).y;
    (top, top + geometry.height())
}

fn text_bounds(window: &slint::Window, value: &str) -> (f32, f32) {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let text = item
                .downcast::<SimpleText>()
                .map(|t| t.as_pin_ref().text())
                .or_else(|| {
                    item.downcast::<ComplexText>()
                        .map(|t| t.as_pin_ref().text())
                });
            if item.is_visible() && text.as_deref() == Some(value) {
                let area = item.geometry();
                let x = item.map_to_window(area.origin).x;
                return ControlFlow::Break((x, x + area.width()));
            }
            ControlFlow::Continue(())
        })
        .unwrap_or_else(|| panic!("missing visible label {value:?}"))
}

#[test]
fn attachments_end_above_the_message_actions() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();

    // The space between the last attachment and the reply button.
    let mut gaps = Vec::new();
    for count in [1, 6] {
        let ui = ReaderAttachmentsHarness::new().unwrap();
        ui.window()
            .set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<UiDirection>().set_rtl(count > 1);
        let mut rows: Vec<MailAttachment> = (1..=count)
            .map(|n| MailAttachment {
                id: n.to_string().into(),
                name: format!("File {n}.pdf").into(),
                stem: format!("File {n}").into(),
                extension: ".pdf".into(),
                detail: "PDF · 1 MB".into(),
                kind: "pdf".into(),
                ..Default::default()
            })
            .collect();
        let stem = if count == 1 {
            "invoice_fdp".to_owned()
        } else {
            "تقرير (Ada) ".repeat(24)
        };
        let filename = format!("{stem}.exe");
        rows[0].stem = stem.as_str().into();
        rows[0].extension = ".exe".into();
        rows[0].name = filename.as_str().into();
        rows[0].kind = "file".into();
        rows[0].detail = "application/octet-stream".into();
        ui.global::<MailAttachments>()
            .set_rows(ModelRc::new(VecModel::from(rows)));
        ui.show().unwrap();
        let mut pixels = vec![Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
        for _ in 0..3 {
            clock.set(clock.get() + Duration::from_secs(1));
            slint::platform::update_timers_and_animations();
            ui.window().request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, WIDTH as usize);
            });
        }

        let (start, end) = text_bounds(ui.window(), &stem);
        let (suffix, right) = text_bounds(ui.window(), ".exe");
        assert!(start < end && (end - suffix).abs() < 0.5);
        assert!(right > suffix && right <= WIDTH as f32);
        let last_name = if count == 1 {
            filename
        } else {
            format!("File {count}.pdf")
        };
        let last = find(
            ui.window(),
            AccessibleStringProperty::Label,
            &last_name,
            Some(AccessibleRole::Button),
        )
        .unwrap_or_else(|| panic!("{count} attachments: the last one is shown"));
        let reply = find(
            ui.window(),
            AccessibleStringProperty::Id,
            "message-reply-button",
            None,
        )
        .unwrap_or_else(|| panic!("{count} attachments: the reply button is shown"));
        let (_, last_bottom) = vertical_bounds(&last);
        let (reply_top, _) = vertical_bounds(&reply);
        gaps.push((count, reply_top - last_bottom));
        let download = find(
            ui.window(),
            AccessibleStringProperty::Label,
            "Download",
            Some(AccessibleRole::Button),
        )
        .unwrap();
        let x = |item: &ItemRc| item.map_to_window(item.geometry().origin).x;
        let rtl = ui.global::<UiDirection>().get_rtl();
        assert_eq!(x(&download) < start, rtl);
        assert_eq!(x(&reply) > x(&download), rtl);
        let downloaded = Rc::new(Cell::new(false));
        let called = downloaded.clone();
        ui.global::<MailAttachments>()
            .on_command(move |command, id| {
                assert_eq!(command, "download");
                assert_eq!(id, "1");
                called.set(true);
            });
        download.accessible_action(&AccessibilityAction::Default);
        assert!(downloaded.get());
        reply.accessible_action(&AccessibilityAction::Default);
        assert_eq!(ui.get_composed(), "reply");

        // The editor and its toolbar need room even when the attachments
        // and footer no longer fit in the viewport.
        ui.window().set_size(slint::PhysicalSize::new(WIDTH, 450));
        slint::platform::update_timers_and_animations();
        let body = find(
            ui.window(),
            AccessibleStringProperty::Value,
            "The attached report",
            None,
        )
        .expect("plain text is still visible in a short reader");
        let (top, bottom) = vertical_bounds(&body);
        assert!(top < bottom && bottom <= vertical_bounds(&download).0);
        ui.hide().unwrap();
    }

    let (_, one) = gaps[0];
    assert!(
        one > 0.0,
        "one attachment overlaps the reply button by {}px",
        -one
    );
    for &(count, gap) in &gaps[1..] {
        assert!(
            (gap - one).abs() < 0.5,
            "{count} attachments leave {gap}px above the reply button, one leaves {one}px"
        );
    }
}
