//! Exercise the real Contacts and Files panes with the same width and pointer.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty as Property};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Rgb8Pixel};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ContactsView } from "../ui/views/contacts-view.slint";
    import { FilesUi, FilesView } from "../ui/views/files-view.slint";
    export { FilesUi }
    export { MotionSettings, UiDirection } from "../ui/design-system.slint";

    export component WorkspaceHarness inherits Window {
        in property <bool> files;
        in property <bool> compact;
        in-out property <length> pane: 420px;
        in-out property <bool> detail;
        in-out property <int> contact;
        init => {
            FilesUi.rows = [{name: "تقرير.pdf", stem: "تقرير", extension: ".pdf",
                attachment: true, readable: true, detail: "Studio"}];
        }
        if !root.files : ContactsView {
            x: 0px;
            width: parent.width;
            height: parent.height;
            available-width: root.width;
            compact: root.compact;
            list-pane-width <=> root.pane;
            detail-page-visible <=> root.detail;
            contacts: [{id: 17, name: "ليلى", email: "ada@example.com"}];
            has-selected: root.contact == 17;
            selected-id: root.contact;
            select-contact(id) => { root.contact = id; }
        }
        if root.files : FilesView {
            x: 0px;
            width: parent.width;
            height: parent.height;
            available-width: root.width;
            compact: root.compact;
            list-pane-width <=> root.pane;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn control(ui: &WorkspaceHarness, property: Property, value: &str) -> ItemRc {
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_string_property(property).as_deref() == Some(value)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no visible control {value:?}"))
}

fn center(item: ItemRc) -> LogicalPosition {
    let rect = item.geometry();
    let origin = item.map_to_window(rect.origin);
    LogicalPosition::new(
        origin.x + rect.size.width / 2.,
        origin.y + rect.size.height / 2.,
    )
}

fn pointer(ui: &WorkspaceHarness, from: LogicalPosition, to: LogicalPosition) {
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: to });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button,
    });
}

#[test]
fn mirrored_lists_resize_toward_the_detail_and_keep_the_same_selection() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = WorkspaceHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let weak = ui.as_weak();
    ui.global::<FilesUi>().on_command(move |action, index, _| {
        if action == "preview" {
            assert_eq!(index, "0");
            weak.unwrap().global::<FilesUi>().set_preview_open(true);
        }
    });
    ui.show().unwrap();
    let render = || {
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            let size = window.size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
    };
    for (files, handle, row) in [
        (false, "Contact list width", "contact-row-17"),
        (true, "File list width", "file-row-0"),
    ] {
        ui.set_files(files);
        for rtl in [false, true] {
            ui.global::<UiDirection>().set_rtl(rtl);
            ui.set_compact(false);
            ui.set_pane(420.);
            ui.window().set_size(slint::PhysicalSize::new(1200, 800));
            render();
            let start = center(control(&ui, Property::Label, handle));
            assert_eq!(center(control(&ui, Property::Id, row)).x > start.x, rtl);
            let dx = if rtl { -32. } else { 32. };
            pointer(&ui, start, LogicalPosition::new(start.x + dx, start.y));
            render();
            assert_eq!(ui.get_pane(), 452.);

            ui.set_compact(true);
            let width = if files { 390 } else { 320 };
            ui.window().set_size(slint::PhysicalSize::new(width, 800));
            render();
            control(&ui, Property::Id, row).accessible_action(&AccessibilityAction::Default);
            render();
            let back = if files {
                assert_eq!(ui.global::<FilesUi>().get_selected(), 0);
                assert!(ui.global::<FilesUi>().get_preview_open());
                ui.global::<FilesUi>().set_dialog("rename".into());
                render();
                let text: slint::SharedString = slint::platform::Key::Escape.into();
                ui.window()
                    .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window()
                    .dispatch_event(WindowEvent::KeyReleased { text });
                render();
                assert!(ui.global::<FilesUi>().get_dialog().is_empty());
                assert!(ui.global::<FilesUi>().get_preview_open());
                control(&ui, Property::Label, "Back to files")
            } else {
                assert_eq!(ui.get_contact(), 17);
                assert!(ui.get_detail());
                let delete = center(control(&ui, Property::Label, "Delete contact"));
                pointer(&ui, delete, delete);
                render();
                control(&ui, Property::Label, "Delete this contact?");
                control(&ui, Property::Id, "contact-back-button")
            };
            let at = center(back);
            assert!((0.0..width as f32).contains(&at.x));
            assert_eq!(at.x > width as f32 / 2., rtl);
            pointer(&ui, at, at);
            render();
            assert!(!ui.get_detail() && !ui.global::<FilesUi>().get_preview_open());
            control(&ui, Property::Id, row);
        }
    }
    ui.hide().unwrap();
}
