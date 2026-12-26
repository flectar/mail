//! Settings' Corners picks the one base every corner follows, so each step
//! (the names of `flectar_mail_core::models::Corners`) turns the whole app
//! squarer or rounder together.
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { LayoutMetrics } from "../ui/design-system.slint";
    export { LayoutMetrics }
    export component CornersHarness inherits Window {
        width: 10px;
        height: 10px;
        out property <length> base: LayoutMetrics.corner-base;
        out property <length> control: LayoutMetrics.corner-radius;
        out property <length> container: LayoutMetrics.container-radius;
        out property <length> small: LayoutMetrics.small-radius;
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn each_step_sets_the_base_every_corner_follows() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = CornersHarness::new().unwrap();
    assert_eq!(ui.get_base(), 10.0, "Default without a choice");
    for (step, base) in [
        ("square", 0.0),
        ("small", 5.0),
        ("default", 10.0),
        ("large", 15.0),
        ("larger", 20.0),
    ] {
        ui.global::<LayoutMetrics>().set_corners(step.into());
        assert_eq!(ui.get_base(), base, "{step}");
        assert_eq!(ui.get_control(), base * 0.8, "{step}");
        assert_eq!(ui.get_container(), base, "{step}");
        assert_eq!(ui.get_small(), base * 0.6, "{step}");
    }
}
