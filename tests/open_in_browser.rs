//! A message opens in the browser from its menu and, in the wide layout,
//! from a button below it. Phones offer neither: their browsers can't read
//! the file it would open from.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MotionSettings } from "../ui/design-system.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi } from "../ui/reader-ui.slint";

    export component BrowserHarness inherits Window {
        in property <bool> supported: true;
        preferred-width: 1200px;
        preferred-height: 1000px;

        init => {
            // Plain text leaves the actions below the message in view.
            ReaderUi.text_mode = true;
            ReaderUi.selected_sender = "Sender";
            ReaderUi.selected_subject = "Subject";
        }
        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            show-avatars: false;
            has-selected: true;
            compact: root.width < 980px;
            compact-page: "message";
            browser-supported: root.supported;
        }
    }
}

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

/// The shown element whose accessible `property` is `value`, in the window
/// or in its open menu.
fn find(window: &slint::Window, property: AccessibleStringProperty, value: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    let mut roots = vec![ItemRc::new_root(inner.component())];
    roots.extend(
        inner
            .active_popups()
            .iter()
            .map(|popup| ItemRc::new_root(popup.component.clone())),
    );
    roots.into_iter().find_map(|root| {
        root.visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_string_property(property).as_deref() == Some(value)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    })
}

/// Click the middle of `item`.
fn click(window: &slint::Window, item: &ItemRc) {
    let geometry = item.geometry();
    let middle = item.map_to_window(geometry.origin) + geometry.size.to_vector() / 2.0;
    let position = slint::LogicalPosition::new(middle.x, middle.y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

#[test]
fn the_browser_is_offered_only_where_it_can_open_a_message() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();

    for (width, height) in [(1200_u32, 1000_u32), (420, 900)] {
        for supported in [true, false] {
            let ui = BrowserHarness::new().unwrap();
            ui.window()
                .set_size(slint::PhysicalSize::new(width, height));
            ui.global::<MotionSettings>().set_enabled(false);
            ui.set_supported(supported);
            ui.show().unwrap();
            let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
            let mut settle = || {
                for _ in 0..3 {
                    clock.set(clock.get() + Duration::from_secs(1));
                    slint::platform::update_timers_and_animations();
                    ui.window().request_redraw();
                    window.draw_if_needed(|renderer| {
                        renderer.render(&mut pixels, width as usize);
                    });
                }
            };
            settle();

            let wide = width >= 980;
            let button = find(
                ui.window(),
                AccessibleStringProperty::Id,
                "message-open-in-browser-button",
            );
            assert_eq!(
                button.is_some(),
                supported && wide,
                "the button below the message, {width} px wide, supported: {supported}"
            );

            let more = find(
                ui.window(),
                AccessibleStringProperty::Id,
                "message-more-actions-button",
            )
            .expect("the message has a menu");
            click(ui.window(), &more);
            settle();
            let entry = |label| find(ui.window(), AccessibleStringProperty::Label, label);
            assert!(
                entry("About email rendering").is_some(),
                "the menu is open, {width} px wide"
            );
            assert_eq!(
                WindowInner::from_pub(ui.window())
                    .active_popups()
                    .iter()
                    .any(|popup| {
                        ItemRc::new_root(popup.component.clone())
                            .visit_descendants(|item| {
                                // A hidden entry stays in the menu, without any room.
                                if item.is_visible()
                                    && item
                                        .accessible_string_property(AccessibleStringProperty::Label)
                                        .as_deref()
                                        == Some("Open in browser")
                                {
                                    ControlFlow::Break(())
                                } else {
                                    ControlFlow::Continue(())
                                }
                            })
                            .is_some()
                    }),
                supported,
                "the menu's entry, {width} px wide, supported: {supported}"
            );
            ui.hide().unwrap();
        }
    }
}
