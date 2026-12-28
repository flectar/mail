//! In full screen no window buttons stand before the profile switcher. In the
//! Apple-style look it then starts where the destinations under it start, and
//! moves with them as the sidebar folds away and opens.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/apple"]
    import { WindowTopBar } from "../ui/components/workspace-navigation.slint";
    import { CollapsibleWorkspaceSidebar } from "../ui/components/workspace-layout.slint";
    import { SwitcherSlot } from "../ui/look-parts.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { SidebarMaterial } from "../ui/look-host.slint";

    export component FullScreen inherits Window {
        in property <bool> folded;
        // As the app says it of every view but the files.
        in property <bool> known: true;
        width: 980px;
        height: 640px;

        SwitcherSlot {
            y: 44px;
            height: parent.height - 44px;
            full-width: parent.width;
            active-view: "mail";
            sidebar-known: root.known;
            sidebar-shown: !root.folded;
            mail-name: "Mail";

            CollapsibleWorkspaceSidebar {
                x: 0px;
                height: parent.height;
                collapsed: root.folded;
            }
        }

        WindowTopBar {
            y: 0px;
            width: parent.width;
            height: 44px;
        }
    }
}

const FRAME: Duration = Duration::from_millis(16);
/// The glass around the destinations in the sidebar's head.
const RIM: f32 = 3.0;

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

struct Harness {
    ui: FullScreen,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Harness {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = FullScreen::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(980, 640));
        ui.show().unwrap();
        let harness = Self { ui, window, clock };
        harness.settle();
        harness
    }

    fn frame(&self) {
        self.clock.set(self.clock.get() + FRAME);
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let mut pixels = vec![Rgb8Pixel::default(); 980 * 640];
            renderer.render(&mut pixels, 980);
        });
    }

    fn settle(&self) {
        for _ in 0..40 {
            self.frame();
        }
    }

    fn left(&self, label: &str) -> f32 {
        let item = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component())
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if name.is_some_and(|name| name == label) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no {label}"));
        item.map_to_window(item.geometry().origin).x
    }

    /// Where the switcher is in each frame while the sidebar folds or opens.
    fn folding(&self, folded: bool) -> Vec<f32> {
        let mut places = vec![self.left("Profile")];
        self.ui.set_folded(folded);
        for _ in 0..40 {
            self.frame();
            places.push(self.left("Profile"));
        }
        places
    }
}

#[test]
fn the_switcher_starts_where_the_destinations_start() {
    let harness = Harness::new();
    // How far the system's sidebar keeps from the window's edges.
    for margin in [8.0, 0.0] {
        harness.ui.global::<SidebarMaterial>().set_margin(margin);
        harness.settle();
        assert_eq!(harness.left("Profile"), 10.0 + margin);
        assert_eq!(harness.left("Profile"), harness.left("Mail") - RIM);
        harness.ui.set_folded(true);
        harness.settle();
        assert_eq!(harness.left("Profile"), 10.0, "folded, {margin}");
        assert_eq!(harness.left("Profile"), harness.left("Mail"));
        harness.ui.set_folded(false);
    }
}

#[test]
fn the_switcher_moves_with_the_sidebar() {
    let harness = Harness::new();
    for (known, margin) in [(true, 8.0), (true, 0.0), (false, 8.0)] {
        harness.ui.set_known(known);
        harness.ui.global::<SidebarMaterial>().set_margin(margin);
        harness.settle();
        for folded in [true, false] {
            let places = harness.folding(folded);
            // It goes 8px in 220ms and is fastest at the start, with 1px in a frame.
            let largest = places
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .fold(0.0, f32::max);
            assert!(
                largest <= 1.2,
                "known {known}, margin {margin}, folded {folded}: {largest} in {places:?}"
            );
            let way = (places[40] - places[0]).abs();
            assert_eq!(way, margin, "known {known}, folded {folded}: {places:?}");
        }
    }
}

#[test]
fn the_switcher_is_there_at_once_with_reduced_motion() {
    let harness = Harness::new();
    harness
        .ui
        .global::<MotionSettings>()
        .set_preference("on".into());
    harness.ui.global::<SidebarMaterial>().set_margin(8.0);
    harness.settle();
    assert_eq!(harness.folding(true)[1], 10.0);
    assert_eq!(harness.folding(false)[1], 18.0);
}
