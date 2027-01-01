//! How the account switcher keeps to the sidebar's rows in the Mac's own look, whose sidebar
//! reaches the window's top and has the window's buttons in it.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/apple"]
    import { WindowTopBar } from "../ui/components/workspace-navigation.slint";
    export { SidebarMaterial } from "../ui/looks/apple/tokens.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";

    export component Page inherits Window {
        // The profile that is chosen, or nothing for "All accounts".
        in property <string> profile;
        width: 1000px;
        height: 400px;

        WindowTopBar {
            y: 0px;
            width: parent.width;
            height: 52px;
            active-profile: { id: root.profile, name: root.profile };
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Where the switcher starts and ends.
fn switcher(page: &Page, profile: &str) -> (f32, f32) {
    page.set_profile(profile.into());
    slint::platform::update_timers_and_animations();
    let inner = WindowInner::from_pub(page.window());
    let found = ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.is_some_and(|label| label == "Profile") {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    });
    let item = found.expect("the bar has the switcher");
    let geometry = item.geometry();
    let start = item.map_to_window(geometry.origin).x;
    (start, start + geometry.width())
}

/// The switcher's glass, as its rounded start is drawn, with what is around that.
fn glass(page: &Page, window: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let start = switcher(page, "").0 as usize;
    let mut pixels = vec![Rgb8Pixel::default(); 1000 * 400];
    page.window().request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, 1000);
    });
    let rows = pixels.chunks(1000).take(52);
    rows.flat_map(|row| &row[start - 4..start + 12])
        .copied()
        .collect()
}

#[test]
fn the_account_switcher_keeps_to_the_sidebars_rows() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let page = Page::new().unwrap();
    page.show().unwrap();
    page.window().set_size(PhysicalSize::new(1000, 400));
    let (sidebar, chrome) = (
        page.global::<SidebarMaterial>(),
        page.global::<WindowChrome>(),
    );
    chrome.set_platform("macos".into());
    chrome.set_integrated(true);
    // macOS 26 has a panel that stands 8 px inside the window, and other versions have none.
    for (margin, full_screen) in [(8., true), (0., true), (8., false), (0., false)] {
        let case = format!("a margin of {margin}, full screen {full_screen}");
        sidebar.set_margin(margin);
        chrome.set_full_screen(full_screen);
        sidebar.set_full_width(240.);
        sidebar.set_pane_width(240.);
        // The rows start and end 10 px inside the sidebar, and the window's buttons before 98 px.
        let start = if full_screen { margin + 10. } else { 98. };
        let (left, right) = switcher(&page, "");
        assert_eq!(left, start, "{case}");
        assert!(right <= 240. - margin - 4., "{case}: it ends at {right}");
        let (left, right) = switcher(&page, "A profile with quite a long name of its own");
        assert_eq!(left, start, "{case}, with a profile");
        assert!(
            right <= 240. - margin - 10.,
            "{case}: a name ends at {right}"
        );

        // "All accounts" is too long for these rows, as it is for the usual ones in French.
        sidebar.set_full_width(120.);
        sidebar.set_pane_width(120.);
        assert_eq!(switcher(&page, "").0, 128., "{case}, beside the sidebar");
        assert_eq!(
            switcher(&page, "Home").0,
            128.,
            "{case}, and it stays there"
        );

        // It comes along as the sidebar folds away, and has the same glass there as beside it.
        let beside = glass(&page, &window);
        sidebar.set_pane_width(100.);
        assert_eq!(switcher(&page, "").0, 108., "{case}, half folded");
        sidebar.set_pane_width(0.);
        sidebar.set_start(52.);
        let folded = if full_screen { 10. } else { 98. };
        assert_eq!(switcher(&page, "").0, folded, "{case}, folded away");
        assert!(glass(&page, &window) == beside, "{case}, folded away");

        // On the sidebar it has the sidebar's.
        sidebar.set_start(0.);
        sidebar.set_full_width(240.);
        sidebar.set_pane_width(240.);
        assert!(glass(&page, &window) != beside, "{case}, on the sidebar");
    }
}
