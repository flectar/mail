//! A name that is too wide for its room gets smaller and then shows whole, also where its
//! letters don't move closer together by as much (ui/components/fitting-size.slint).

use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { FittingSize } from "../ui/components/fitting-size.slint";

    export component Name inherits Window {
        in property <string> name;
        in property <length> room;
        in property <length> spacing;
        in property <float> least;
        in property <bool> wraps;
        out property <length> fitted: size.fitted;
        out property <bool> fits: size.fits;
        // What a name of that size takes.
        out property <length> taken: name.min-width;

        size := FittingSize {
            text: root.name;
            size: 12px;
            weight: 500;
            letter-spacing: root.spacing;
            room: root.room;
            least: root.least;
            wraps: root.wraps;
        }
        name := Text {
            x: 0px;
            y: 0px;
            text: root.name;
            font-size: size.fitted;
            font-weight: 500;
            letter-spacing: root.spacing;
            wrap: root.wraps ? word-wrap : no-wrap;
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn a_name_that_gets_smaller_shows_whole() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Name::new().unwrap();
    ui.set_name("Carnet d’adresses".into());
    for (wraps, spacing) in [(false, 0.), (false, 0.5), (false, 2.), (true, 0.5)] {
        ui.set_wraps(wraps);
        ui.set_spacing(spacing);
        ui.set_least(0.);
        ui.set_room(1000.);
        assert_eq!(ui.get_fitted(), 12., "there is room for it");
        // As wide as the name, or its longest word, is at its full size.
        let whole = ui.get_taken();
        ui.set_room(whole);
        assert_eq!(ui.get_fitted(), 12.);
        for part in (50..100).step_by(3) {
            let room = whole * part as f32 / 100.;
            ui.set_room(room);
            let (fitted, taken) = (ui.get_fitted(), ui.get_taken());
            let what = format!("wraps {wraps}, spacing {spacing}: {taken} of {room} at {fitted}");
            assert!(fitted < 12. && ui.get_fits(), "{what}");
            // The width of a text is rounded up.
            assert!(taken <= room.ceil(), "{what}");
            assert!(taken >= room * 0.95 - 1., "{what}");
        }
        // It doesn't get smaller than it may, and says so where that is too large.
        ui.set_least(0.75);
        ui.set_room(whole * 0.9);
        assert!(ui.get_fits());
        ui.set_room(whole / 2.);
        assert_eq!(ui.get_fitted(), 9.);
        assert!(!ui.get_fits());
        // A size of nothing would mean the default one.
        ui.set_least(0.);
        ui.set_room(0.);
        assert_eq!(ui.get_fitted(), 1.);
    }
}
