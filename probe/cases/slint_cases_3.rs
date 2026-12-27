// Generated from Slint 1.19.1's tests/cases. A probe, not for committing.
#![allow(warnings)]
mod slint_testing {
    pub use i_slint_core::input::{BackendMouseEvent, TouchPhase};
    pub use i_slint_core::items::AutoBool;
    pub use i_slint_core::lengths::LogicalPoint;
    pub use i_slint_core::platform::InternalEvent;
    pub use i_slint_core::window::{PopupWindowLocation, WindowInner};
    pub use i_slint_core::MotionPreference;
    use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent, software_renderer::{MinimalSoftwareWindow, RepaintBufferType}};
    use slint::{ComponentHandle, LogicalPosition, SharedString};
    use std::{cell::RefCell, rc::Rc};
    thread_local! { static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = RefCell::default(); }
    struct Backend;
    impl Platform for Backend {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            window.set_size(slint::PhysicalSize::new(800, 600));
            WINDOWS.with(|w| w.borrow_mut().push(window.clone()));
            Ok(window)
        }
        fn duration_since_start(&self) -> core::time::Duration { i_slint_core::animations::current_tick().into() }
    }
    pub fn init() { slint::platform::set_platform(Box::new(Backend)).unwrap(); }
    fn settle() {
        for window in WINDOWS.with(|w| w.borrow().clone()) {
            let size = window.size();
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            window.draw_if_needed(|r| { r.render(&mut pixels, size.width as usize); });
        }
    }
    pub fn mock_elapsed_time(ms: u64) {
        let tick = i_slint_core::animations::CURRENT_ANIMATION_DRIVER.with(|driver| {
            let mut tick = driver.current_tick();
            tick += core::time::Duration::from_millis(ms);
            driver.update_animations(tick);
            tick
        });
        i_slint_core::timers::TimerList::maybe_activate_timers(tick);
        i_slint_core::properties::ChangeTracker::run_change_handlers();
        settle();
    }
    pub fn send_mouse_click<C: ComponentHandle>(c: &C, x: f32, y: f32) {
        settle();
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        c.window().dispatch_event(WindowEvent::PointerMoved { position });
        c.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        mock_elapsed_time(50);
        c.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    pub fn send_keyboard_char<C: ComponentHandle>(c: &C, ch: char, pressed: bool) {
        let text = SharedString::from(ch);
        c.window().dispatch_event(if pressed { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } });
    }
    pub fn send_keyboard_string_sequence<C: ComponentHandle>(c: &C, s: &str) {
        for ch in s.chars() { send_keyboard_char(c, ch, true); send_keyboard_char(c, ch, false); }
    }
}
// tests/cases/bindings/two_way_binding_model.slint
mod bindings_two_way_binding_model {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// C++ live preview: interpreted models don't write back
//ignore: cpp-live-preview

import { ListView } from "std-widgets.slint";
struct ModelItem {
    name: string,
    // `_` on purpose: the bindings below use both spellings to test name normalization (#15031)
    is_checked: bool,
    value: int,
}


component CheckBox {
    width: 50px;
    height: 50px;
    in-out property <bool> checked;
    callback toggled(bool);
    Rectangle {
        background: checked ? green : red;
    }

    TouchArea {
        clicked => {
            checked = !checked;
            toggled(checked);
        }
    }
}

component ItemViewer {
    in-out property <ModelItem> item;
    callback toggled <=> chk.toggled;
    height: 50px;
    HorizontalLayout {
        TextInput {
            text <=> item.name;
        }

        chk := CheckBox { checked <=> item.is-checked; }
    }

}

component ItemListView {
    callback action(string);
    in-out property <[ModelItem]> model;
    VerticalLayout {
        for itm[idx] in model : HorizontalLayout {
            // Inferred-type two-way binding to a model field. Exercises the
            // type-inference path (no `<string>` annotation) and is read
            // through the binding on each click, so a row refresh done from
            // native code via `set_row_data` must be observable here.
            property row_name <=> itm.name;
            CheckBox {
                checked <=> itm.is_checked;
                toggled(checked) => {
                    action("ChkA:" + idx + ":" + (checked ? "on" : "off") + ":" + row_name);
                }
            }
            iv := ItemViewer {
                item <=> itm;
                toggled(checked) => {
                    action("ChkB:" + idx + ":" + (checked ? "on" : "off") + ":" + itm.name);
                }
            }
        }

    }
}

export component TestCase inherits Window {
    width: 500px;
    height: 500px;

    in-out property <[ModelItem]> model: [
        { name: "Olivier", is_checked: true, value: 1 },
        { name: "Simon", is_checked: true, value: 2 },
        { name: "Auri", is_checked: false, value: 3 },
    ];
    in-out property <string> result;

    ItemListView {
        width: 100%;
        height: 100%;
        model <=> model;
        action(s) => {
            debug(s);
            result += s + "\n";
        }
    }

    Text {
        text: result;
        x: 0px;
        y: 0px;
    }

    out property <bool> test: true;
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{Model, VecModel};
use std::rc::Rc;

let instance = TestCase::new().unwrap();
// Provide the model from Rust so `set_row_data` is callable on it below.
let m = Rc::new(VecModel::from(vec![
    ModelItem { name: "Olivier".into(), is_checked: true, value: 1 },
    ModelItem { name: "Simon".into(), is_checked: true, value: 2 },
    ModelItem { name: "Auri".into(), is_checked: false, value: 3 },
]));
instance.set_model(m.clone().into());

slint_testing::send_mouse_click(&instance, 490., 10.);
assert_eq!(instance.get_result(), "ChkB:0:off:Olivier\n");
assert_eq!(m.row_data(0).unwrap(), ModelItem { name: "Olivier".into(), is_checked: false, value: 1 });
instance.set_result("".into());
slint_testing::send_mouse_click(&instance, 10., 60.);
assert_eq!(instance.get_result(), "ChkA:1:off:Simon\n");
assert_eq!(m.row_data(1).unwrap(), ModelItem { name: "Simon".into(), is_checked: false, value: 2 });

instance.set_result("".into());
slint_testing::send_mouse_click(&instance, 10., 10.);
assert_eq!(instance.get_result(), "ChkA:0:on:Olivier\n");
assert_eq!(m.row_data(0).unwrap(), ModelItem { name: "Olivier".into(), is_checked: true, value: 1 });

instance.set_result("".into());
slint_testing::send_mouse_click(&instance, 490., 60.);
assert_eq!(instance.get_result(), "ChkB:1:on:Simon\n");
assert_eq!(m.row_data(1).unwrap(), ModelItem { name: "Simon".into(), is_checked: true, value: 2 });

assert_eq!(m.row_data(0).unwrap(), ModelItem { name: "Olivier".into(), is_checked: true, value: 1 });
assert_eq!(m.row_data(2).unwrap(), ModelItem { name: "Auri".into(), is_checked: false, value: 3 });

// Model -> UI: set row 0 from native code. The click handler reads `row_name`
// which is two-way bound to `itm.name`, so it must see the new value.
m.set_row_data(0, ModelItem { name: "Renamed".into(), is_checked: true, value: 7 });
instance.set_result("".into());
slint_testing::send_mouse_click(&instance, 10., 10.);
assert_eq!(instance.get_result(), "ChkA:0:off:Renamed\n");
assert_eq!(m.row_data(0).unwrap(), ModelItem { name: "Renamed".into(), is_checked: false, value: 7 });


Ok(())
}
}
// tests/cases/callbacks/callback_name_conflicts.slint
mod callbacks_callback_name_conflicts {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Rectangle {
    width: 100phx;
    height: 100phx;
    in-out property <int> value;
    callback clicked; // this callback shouldn't conflict with the other callback

    TouchArea {
        clicked => { value += 1; }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_value(), 1);


Ok(())
}
}
// tests/cases/crashes/flickable_kinetic_scroll_layout_recursion.slint
mod crashes_flickable_kinetic_scroll_layout_recursion {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © Klarälvdalens Datakonsult AB, a KDAB Group company , info@kdab.com, author Robin Cramer <robin.cramer@kdab.com>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A sibling reading `content-y` from within the same layout as the Flickable used to panic
// with "Recursion detected" while a kinetic-scroll animation was running: solving the
// layout needed the Text's natural size, which read `content-y`, which stepped the
// animation, which re-derived the Flickable's own geometry from the very layout cache
// still being solved.

export component TestCase inherits Window {
    width: 300px;
    height: 400px;

    VerticalLayout {
        flick := Flickable {
            content-width: 300px;
            content-height: 2000px;
            vertical-stretch: 1;

            Rectangle {
                width: 300px;
                height: 2000px;
            }
        }

        status := Text {
            text: "content-y: " + round(flick.content-y / 1px);
        }
    }

    out property <length> status-height: status.height;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(150.0, 200.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 150.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 50.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(150.0, 50.0), button: PointerEventButton::Left });

// Advance the kinetic-scroll animation, then force the layout to solve while it's
// still running by reading a property computed from it.
slint_testing::mock_elapsed_time(16);
assert!(instance.get_status_height() > 0.);

Ok(())
}
}
// tests/cases/crashes/issue_4522_scrollview_scroll_in_init.slint
mod crashes_issue_4522_scrollview_scroll_in_init {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Regression test for #4522: setting `content-y` from a Repeater item's
// init used to panic with "Recursion detected".

import { ScrollView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 200px;
    height: 200px;
    in-out property <int> init-count: 0;
    out property <bool> test: init-count == 4;
    Rectangle {
        scroll-view := ScrollView {
            protected function to-bottom() {
                self.content-y = self.visible-height - self.content-height;
            }
            VerticalLayout {
                alignment: start;
                padding: 8px;
                for i in 4: Text {
                    text: i;
                    wrap: word-wrap;
                    init => {
                        scroll-view.to-bottom();
                        init-count += 1;
                    }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_init_count(), 4);
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/elements/flickable2.slint
mod elements_flickable2 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component InheritFlickable inherits Flickable {}

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    Flickable {
        r1 := Rectangle {
            property<bool> ok: self.height == root.height && self.width == root.width;
        }
    }

    InheritFlickable {
        x:0;
        width: 123phx;
        content_height: 456phx;
        r2 := Rectangle {
            property<bool> ok: self.height == 456phx && self.width == 123phx;
        }
    }

    f3 := InheritFlickable {
        VerticalLayout {
            spacing: 0phx;
            padding: 0phx;
            r3 := Rectangle {
                property<bool> ok: self.height == root.height/2 && self.width == 888phx && f3.content_width == 888phx && f3.min-width == 0phx;
            }
            Rectangle {
                min-width: 888phx;
            }
        }
    }

    f4 := Flickable {
         HorizontalLayout {
            spacing: 0phx;
            padding: 0phx;
            r4 := Rectangle {
                property<bool> ok: f4.max-height == 6000phx && r4.height == root.height;
            }
            Rectangle {
                max-height: 6000phx;
            }
        }
    }

    Flickable { for i in 5: Rectangle {} }

    in-out property<bool> all_ok: r1.ok && r2.ok && r3.ok && r4.ok;
    in-out property<bool> test: all_ok;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_all_ok());

Ok(())
}
}
// tests/cases/elements/flickable_click_passthrough_context.slint
mod elements_flickable_click_passthrough_context {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// #13118
export component TestCaseRepeated inherits Window {
    width: 100px;
    height: 300px;

    TouchArea {
        clicked => { root.counter += 1; }

        VerticalLayout {
            for i in root.rows: Flickable {
                height: 100px;
                content-width: self.width;
                content-height: 150px;

                Rectangle {
                    background: gray;
                }
            }
        }
    }

    in property <[int]> rows: [0, 1, 2];
    out property <int> counter: 0;
}

export component TestCasePopup inherits Window {
    width: 300px;
    height: 300px;

    popup := PopupWindow {
        close-policy: no-auto-close;
        x: 10px;
        y: 10px;
        width: 100px;
        height: 100px;

        TouchArea {
            clicked => { root.counter += 1; }

            Flickable {
                width: 100px;
                height: 100px;
                content-width: 100px;
                content-height: 200px;

                Rectangle {
                    width: 100px;
                    height: 200px;
                    background: gray;
                }
            }
        }
    }

    TouchArea {
        clicked => { popup.show(); }
    }

    out property <int> counter: 0;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseRepeated::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 150.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 150.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

// The Flickable that delayed the press is gone by the release: the click still reaches the parent.
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 150.0), button: PointerEventButton::Left });
instance.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![0, 1, 2])));
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 150.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 2);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCasePopup::new().unwrap();

slint_testing::send_mouse_click(&instance, 250., 250.);
assert_eq!(instance.get_counter(), 0);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

Ok(())
}
}
// tests/cases/elements/flickable_delayed_exit_abandoned.slint
mod elements_flickable_delayed_exit_abandoned {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 300px;
    height: 200px;
    in-out property <bool> show-flickable: true;
    out property <bool> sibling-hover <=> sibling.has-hover;
    callback open-popup();
    open-popup => { popup.show(); }

    if root.show-flickable: Flickable {
        x: 0px;
        y: 0px;
        width: 100px;
        height: 100px;
        content-width: 200px;
        content-height: 200px;
        Rectangle { width: 200px; height: 200px; background: blue; }
    }
    sibling := TouchArea {
        y: 0px;
        x: 101px;
        width: 3px;
        height: 100px;
    }
    popup := PopupWindow {
        x: 200px;
        y: 100px;
        width: 50px;
        height: 50px;
        close-policy: no-auto-close;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Moving off the sibling while a popup outside the pointer is open still clears its hover.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
slint_testing::mock_elapsed_time(0);
instance.window().set_size(slint::LogicalSize::new(300.0, 200.0));
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(99.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(102.0, 50.0) });
assert!(instance.get_sibling_hover());
instance.invoke_open_popup();
assert_eq!(slint_testing::WindowInner::from_pub(instance.window()).active_popups().len(), 1);
assert!(instance.get_sibling_hover(), "opening the popup does not clear the hover");
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(106.0, 50.0) });
assert!(!instance.get_sibling_hover());

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// The sibling accepts the move, which ends the delay (#13120),
// so removing the Flickable leaves the sibling hovered: the pointer is still on it.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
slint_testing::mock_elapsed_time(0);
instance.window().set_size(slint::LogicalSize::new(300.0, 200.0));
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(99.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(102.0, 50.0) });
assert!(instance.get_sibling_hover());
instance.set_show_flickable(false);
// Materialize the conditional removal without dispatching another pointer event.
i_slint_core::window::WindowInner::from_pub(instance.window()).ensure_tree_instantiated();
slint_testing::mock_elapsed_time(150);
assert!(instance.get_sibling_hover());

Ok(())
}
}
// tests/cases/elements/flickable_in_flickable.slint
mod elements_flickable_in_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// We have two flickables in each other. The inner can only be flicked horizontally,
// the outer only vertically. If we get a vertical scroll event and the inner cannot scroll
// vertically, we ignore the event and the outer (parent) can handle it

export component TestCase inherits Window {
    width: 500px;
    height: 500px;
    no-frame: false;

    // Scrolling only vertical
    outer := Flickable {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        content-width: self.width;
        content-height: 980px;

        // Scrolling only horizontal
        inner := Flickable {
            content-width: 1500px;
            content-height: parent.height;
            Rectangle {
                background: @radial-gradient(circle, yellow, blue, red, green);
            }
        }

        // Scrolling vertical like the outer, at the bottom right
        nested := Flickable {
            x: 400px;
            y: 900px;
            width: 70px;
            height: 70px;
            content-height: 5000px;
        }
    }

    out property<length> outer_y: - outer.content-y;
    out property<length> inner_x: - inner.content-x;
    out property<length> nested_y: - nested.content-y;

    out property <bool> test: outer.content-x == 0 && inner.content-y == 0;

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

// First, try to scroll up
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 200.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(150.0, 200.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 205.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 290.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 300.0) });
// shouldn't move because we are already up
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 0.);

// now, scroll down
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 270.0) });
// should move the outer one now, it has passed the threshold when moving up already
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 30.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 250.0) });
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 50.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 250.0) });
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 50.);
slint_testing::mock_elapsed_time(100);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, -2000.0) });
assert_eq!(instance.get_inner_x(), 0.);
// all the way down
assert_eq!(instance.get_outer_y(), 500.);
slint_testing::mock_elapsed_time(100);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(250.0, -2000.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 500.);

// Now, try to go to the right
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(16);
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 500.);
// TODO: A small movement will currently break this the delayed pressed event, as the outer flickable
// is then accepting the event, which cancels the delayed pressed event!
// instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(95.0, 100.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(90.0, 100.0) });
slint_testing::mock_elapsed_time(120); // we need to wait enough because of the delay in the outer one
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(90.0, 100.0) });
assert_eq!(instance.get_inner_x(), 10.);
assert_eq!(instance.get_outer_y(), 500.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(20.0, 100.0) });
slint_testing::mock_elapsed_time(16);
assert_eq!(instance.get_inner_x(), 80.);
assert_eq!(instance.get_outer_y(), 500.);

// Scrolling up still work as the outer flickable now intercepts it, and then the inner one lost
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(10.0, 190.0) });
slint_testing::mock_elapsed_time(16);
assert_eq!(instance.get_inner_x(), 80.);
assert_eq!(instance.get_outer_y(), 410.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(150.0, 200.0) });
slint_testing::mock_elapsed_time(16);
assert_eq!(instance.get_inner_x(), 80.);
assert_eq!(instance.get_outer_y(), 400.);
slint_testing::mock_elapsed_time(1600);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(150.0, 200.0), button: PointerEventButton::Left  });
slint_testing::mock_elapsed_time(16000); // finish the animation


// scroll to the left
let old_outer_y = instance.get_outer_y();
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(160);
assert_eq!(instance.get_inner_x(), 80.);
assert_eq!(instance.get_outer_y(), old_outer_y);
// 103 is  below the threshold, 120 is not
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(120.0, 103.0) });
slint_testing::mock_elapsed_time(16);
assert_eq!(instance.get_inner_x(), 60.);
assert_eq!(instance.get_outer_y(), old_outer_y);


Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Wheel events
use slint::{LogicalPosition, platform::WindowEvent };
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(175.0, 175.0), delta_x: 0.0, delta_y: -50.0 });
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 50., "Scrolling the outer because the inner cannot scroll vertically");

println!("Scroll horizontal");
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(175.0, 175.0), delta_x: -30.0, delta_y: 0.0 });
assert_eq!(instance.get_inner_x(), 30., "Scrolling the inner horizontal because the outer cannot scroll horizontally");
assert_eq!(instance.get_outer_y(), 50.);

instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(175.0, 175.0), delta_x: 0.0, delta_y: 10.0 });
assert_eq!(instance.get_inner_x(), 30.);
assert_eq!(instance.get_outer_y(), 40., "Scrolling vertical on the outer was not done. Because the inner is only horizontal");

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Touch pad gestures (#13421)
use slint::platform::WindowEvent;
use slint_testing::{BackendMouseEvent, LogicalPoint, TouchPhase};
const DISTANCE_THRESHOLD: f32 = 8.;
let instance = TestCase::new().unwrap();
let wheel = |pos: LogicalPoint, delta_y: f32, phase| {
    instance.window().dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pos, delta_x: 0., delta_y, phase }));
    slint_testing::mock_elapsed_time(16);
};
let gesture = |pos: LogicalPoint, delta_y: f32| {
    wheel(pos, 0., TouchPhase::Started);
    wheel(pos, delta_y, TouchPhase::Moved);
    wheel(pos, delta_y, TouchPhase::Moved);
    wheel(pos, 0., TouchPhase::Ended);
    slint_testing::mock_elapsed_time(3000);
};

// Overlapping location of the Outer and inner Flickable
const LOCATION_OUTER_INNER: LogicalPoint = LogicalPoint::new(175., 175.);
// Overlapping location of the Outer and the nested Flickable
const LOCATION_OUTER_NESTED: LogicalPoint = LogicalPoint::new(445., 445.);

// Scrolling the outer, because the inner cannot scroll vertically
wheel(LOCATION_OUTER_INNER, 0., TouchPhase::Started);
wheel(LOCATION_OUTER_INNER, -20., TouchPhase::Moved);
wheel(LOCATION_OUTER_INNER, -20., TouchPhase::Moved);
assert_eq!(instance.get_inner_x(), 0.);
assert_eq!(instance.get_outer_y(), 40. - DISTANCE_THRESHOLD, "The outer follows the gesture because the inner cannot scroll vertically");
wheel(LOCATION_OUTER_INNER, 0., TouchPhase::Ended);
slint_testing::mock_elapsed_time(3000);

// The inner Flickable hasn't seen this gesture, so the event is a wheel notch, animated over `WHEEL_SCROLL_DURATION`
instance.window().dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: LOCATION_OUTER_INNER, delta_x: -30., delta_y: 0., phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(16);
assert!(instance.get_inner_x() > 0. && instance.get_inner_x() < 30., "Mouse wheel is animated: {}", instance.get_inner_x());
slint_testing::mock_elapsed_time(30000);
assert!((instance.get_inner_x()-  30.).abs() < 1e-3, "Animation is finished: {}", instance.get_inner_x());
let inner_x = instance.get_inner_x();

// Scrolling again the outer because the inner cannot scroll vertically
gesture(LOCATION_OUTER_INNER, -300.);
assert_eq!(instance.get_inner_x(), inner_x);
assert_eq!(instance.get_outer_y(), 500.);

gesture(LOCATION_OUTER_NESTED, -20.);
assert_eq!(instance.get_outer_y(), 500.);
assert!(instance.get_nested_y() > 0., "Scrolling the nested one that can scroll vertically: {}", instance.get_nested_y());
let nested_y = instance.get_nested_y();

wheel(LOCATION_OUTER_NESTED, -20., TouchPhase::Moved);
slint_testing::mock_elapsed_time(3000);
assert_eq!(instance.get_outer_y(), 500.);
assert!(instance.get_nested_y() > nested_y, "Mouse wheel scrolls the nested one: {} > {}", instance.get_nested_y(), nested_y);
let nested_y = instance.get_nested_y();

gesture(LOCATION_OUTER_INNER, 20.);
assert!(instance.get_outer_y() < 500., "Scrolling the outer again: {}", instance.get_outer_y());
assert_eq!(instance.get_nested_y(), nested_y);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Touch pad gestures scroll the inner horizontally (The animation of the inner shall also be executed)
use slint::platform::WindowEvent;
use slint_testing::{BackendMouseEvent, LogicalPoint, TouchPhase};
const DISTANCE_THRESHOLD: f32 = 8.;
const NUMBER_MOVES: usize = 10;
let instance = TestCase::new().unwrap();
let wheel = |pos: LogicalPoint, delta_x: f32, phase| {
    instance.window().dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pos, delta_x, delta_y: 0., phase }));
};
let gesture = |pos: LogicalPoint, delta_x: f32| {
    wheel(pos, 0., TouchPhase::Started);
    slint_testing::mock_elapsed_time(10);
    for _ in 0..NUMBER_MOVES {
        wheel(pos, delta_x / NUMBER_MOVES as f32, TouchPhase::Moved);
        slint_testing::mock_elapsed_time(10);
    }
    wheel(pos, 0., TouchPhase::Ended);
};

// Overlapping location of the Outer and inner Flickable
const LOCATION_OUTER_INNER: LogicalPoint = LogicalPoint::new(175., 175.);

gesture(LOCATION_OUTER_INNER, -100.);
assert_eq!(instance.get_inner_x(), 100. - DISTANCE_THRESHOLD);
slint_testing::mock_elapsed_time(16);
assert!(instance.get_inner_x() > 100. - DISTANCE_THRESHOLD, "The simulation must be ongoing: {:?}", instance.get_inner_x());

Ok(())
}
}
// tests/cases/elements/flickable_scroll_to.slint
mod elements_flickable_scroll_to {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;
    no-frame: false;

    callback flickable-scroll-to(length, length, ScrollBehavior);
    flickable-scroll-to(x, y, scroll_behavior) => {
        f.scroll-to({ x: x, y: y }, scroll_behavior);
    }

    f := Flickable {
        width: parent.width;
        height: parent.height;
        content_width: 1000phx;
        content_height: 1000phx;

        Rectangle {
            background: @radial-gradient(circle, yellow, blue, red, green);
        }
    }

    in-out property <length> offset_x: -f.content_x;
    in-out property <length> offset_y: -f.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::LogicalPosition;
use slint::language::ScrollBehavior;

let instance = TestCase::new().unwrap();

const ORIGIN: LogicalPosition = LogicalPosition::new(0., 0.);
const SCROLL_TO_POS: LogicalPosition = LogicalPosition::new(35., 45.);
const SCROLL_TO_SMOOTH_POS: LogicalPosition = LogicalPosition::new(105., 135.);

assert_eq!(instance.get_offset_x(), ORIGIN.x);
assert_eq!(instance.get_offset_y(), ORIGIN.y);

instance.invoke_flickable_scroll_to(SCROLL_TO_POS.x, SCROLL_TO_POS.y, ScrollBehavior::Instant);
assert_eq!(instance.get_offset_x(), SCROLL_TO_POS.x);
assert_eq!(instance.get_offset_y(),SCROLL_TO_POS.y);
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), SCROLL_TO_POS.x);
assert_eq!(instance.get_offset_y(), SCROLL_TO_POS.y);

// Scroll back as well
instance.invoke_flickable_scroll_to(ORIGIN.x, ORIGIN.y, ScrollBehavior::Instant);
assert_eq!(instance.get_offset_x(), ORIGIN.x);
assert_eq!(instance.get_offset_y(), ORIGIN.y);


instance.invoke_flickable_scroll_to(SCROLL_TO_SMOOTH_POS.x, SCROLL_TO_SMOOTH_POS.y, ScrollBehavior::Smooth);
assert_eq!(instance.get_offset_x(), ORIGIN.x, "Did not change yet because we just started the animation");
assert_eq!(instance.get_offset_y(),ORIGIN.y, "Did not change yet because we just started the animation");

slint_testing::mock_elapsed_time(10);
assert!(instance.get_offset_x() > ORIGIN.x, "Animation has started but not finished: {:?}", instance.get_offset_x());
assert!(instance.get_offset_y() > ORIGIN.y, "Animation has started but not finished: {:?}", instance.get_offset_y());
assert!(instance.get_offset_x() < SCROLL_TO_SMOOTH_POS.x, "Animation has started but not finished: {:?}", instance.get_offset_x());
assert!(instance.get_offset_y() < SCROLL_TO_SMOOTH_POS.y, "Animation has started but not finished: {:?}", instance.get_offset_y());

slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), SCROLL_TO_SMOOTH_POS.x, "Animation finished: {:?}", instance.get_offset_x());
assert_eq!(instance.get_offset_y(), SCROLL_TO_SMOOTH_POS.y, "Animation finished: {:?}", instance.get_offset_y());

// Scroll back as well
instance.invoke_flickable_scroll_to(ORIGIN.x, ORIGIN.y, ScrollBehavior::Smooth);
assert!(instance.get_offset_x() > ORIGIN.x, "Animation has started but not finished: {:?}", instance.get_offset_x());
assert!(instance.get_offset_y() > ORIGIN.y, "Animation has started but not finished: {:?}", instance.get_offset_y());

slint_testing::mock_elapsed_time(1000000);

assert_eq!(instance.get_offset_x(), ORIGIN.x);
assert_eq!(instance.get_offset_y(), ORIGIN.y);

// Targets past the scroll limits are clamped to them.
instance.invoke_flickable_scroll_to(5000., -300., ScrollBehavior::Instant);
assert_eq!(instance.get_offset_x(), 500.);
assert_eq!(instance.get_offset_y(), 0.);

instance.invoke_flickable_scroll_to(-300., 5000., ScrollBehavior::Smooth);
slint_testing::mock_elapsed_time(10);
assert!(instance.get_offset_y() < 100., "Animates towards the clamped target: {:?}", instance.get_offset_y());
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 500.);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// A mouse wheel stops the animation and replaces by it's own. The remaining distance is not added because
// we wanna interrupt
use slint::platform::WindowEvent;
use slint::language::ScrollBehavior;
use slint_testing::{LogicalPoint, BackendMouseEvent, TouchPhase};

let instance = TestCase::new().unwrap();
instance.invoke_flickable_scroll_to(0., 300., ScrollBehavior::Smooth);
slint_testing::mock_elapsed_time(20);
let offset_y = instance.get_offset_y();
assert!(offset_y > 0. && offset_y < 300., "{offset_y}");

instance.window().dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
    position: LogicalPoint::new(250., 250.),
    delta_x: 0.,
    delta_y: -50.,
    phase: TouchPhase::Moved,
}));
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), 0.);
assert!((instance.get_offset_y() - (offset_y + 50.)).abs() < 0.01, "{}", instance.get_offset_y());

Ok(())
}
}
// tests/cases/elements/flickable_touch_dead_zone.slint
mod elements_flickable_touch_dead_zone {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// When a drag starts on an element inside the Flickable, the Flickable only
// takes over once the pointer has left a small dead zone. With a finger, the
// dead zone is taken off the movement that starts the drag, so that the
// content starts moving smoothly instead of jumping to catch up: it trails the
// finger by the size of the dead zone. With a mouse, the content stays anchored
// under the cursor.

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    f := Flickable {
        content-width: 2100phx;
        content-height: 2100phx;

        // Covers the content, so that every press lands on a child first and
        // the Flickable has to intercept the drag.
        TouchArea {
            clicked => {
                root.clicked-count += 1;
            }
        }
    }

    in-out property <length> content-x <=> f.content-x;
    in-out property <length> content-y <=> f.content-y;
    in-out property <int> clicked-count;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};
let instance = TestCase::new().unwrap();

let touch = |y: f32, phase: TouchPhase| {
    instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 3, position: LogicalPoint::new(300.0, y), phase, event_time: None, history: Default::default() }));
};

const DISTANCE_THRESHOLD: f32 = 8.;

// With a finger
touch(300.0, TouchPhase::Started);
// Inside the dead zone nothing moves
touch(296.0, TouchPhase::Moved);
assert_eq!(instance.get_content_y(), 0.);
// Leaving the dead zone starts the drag. Of the 20px covered so far, the
// 8px of the dead zone are not applied: the content doesn't jump
touch(280.0, TouchPhase::Moved);
assert_eq!(instance.get_content_y(), -20. + DISTANCE_THRESHOLD);
// From here on the content follows the finger, trailing it by the dead zone
touch(250.0, TouchPhase::Moved);
assert_eq!(instance.get_content_y(), -50. + DISTANCE_THRESHOLD);
touch(240.0, TouchPhase::Moved);
assert_eq!(instance.get_content_y(), -60. + DISTANCE_THRESHOLD);
assert_eq!(instance.get_content_x(), 0.);
// Release long after the last move so no fling animation starts
slint_testing::mock_elapsed_time(1000);
touch(240.0, TouchPhase::Ended);
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_y(), -60. + DISTANCE_THRESHOLD);
// The drag was not a click on the element underneath
assert_eq!(instance.get_clicked_count(), 0);

instance.set_content_y(0.);

// With the mouse, the same movement keeps the content anchored under the
// cursor: the dead zone is applied once the drag starts
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(300.0, 300.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 296.0) });
assert_eq!(instance.get_content_y(), 0.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 280.0) });
assert_eq!(instance.get_content_y(), -20.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 250.0) });
assert_eq!(instance.get_content_y(), -50.);
slint_testing::mock_elapsed_time(1000);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(300.0, 250.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_y(), -50.);
assert_eq!(instance.get_clicked_count(), 0);

Ok(())
}
}
// tests/cases/elements/listview-in-vertical-layout.slint
mod elements_listview_in_vertical_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView, Button  } from "std-widgets.slint";

// It should compile just fine

export component TestCase inherits Window {
    width: 400px;
    height: 540px;

    in-out property <length> content-y <=> listview.content-y;
    out property listview-content-height <=> listview.content-height;
    out property listview-content-width <=> listview.content-width;
    out property listview-preferred-height <=> listview.preferred-height;

    out property <bool> test: true;

    callback ensure_visible_row(int, ScrollBehavior);
    ensure_visible_row(row, behavior) => {
        listview.ensure_row_visible(row, behavior)
    }

    VerticalLayout {
        Button {
            clicked => {
                root.ensure_visible_row(5, ScrollBehavior.instant);
            }
        }

        listview := ListView {
            width: parent.width;
            height: parent.height;

            for data in [
                { text: "Blue", color: #0000ff, bg: #eeeeee},
                { text: "Red", color: #ff0000, bg: #eeeeee},
                { text: "Green", color: #00ff00, bg: #eeeeee},
                { text: "Yellow", color: #ffff00, bg: #222222 },
                { text: "Black", color: #000000, bg: #eeeeee },
                { text: "White", color: #ffffff, bg: #222222 },
                { text: "Magenta", color: #ff00ff, bg: #eeeeee },
                { text: "Cyan", color: #00ffff, bg: #222222 },
            ] : delegate := Rectangle {
                height: 200px;
                background: data.color; //@linear-gradient(90deg, data.bg,data.bg.brighter(0.5));
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
TestCase::new().unwrap();

Ok(())
}
}
// tests/cases/elements/listview_differing_heights.slint
mod elements_listview_differing_heights {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Tests that ListView can handle items with different heights using all three scrolling methods:
// 1. mouse/touch dragging
// 2. scroll wheel
// 3. touchpad two-finger scrolling (scroll wheel with a touch phase)

import { ListView, ScrollView } from "std-widgets.slint";
export component Test inherits Window {
    width: 600px;
    height: 600px;

    listview := ListView {
        mouse-drag-pan-enabled: true;

        for i in 100: Rectangle {
            height: (i.mod(10) * 50 + 10) * 1px;
            background: i.mod(2) == 0 ? @linear-gradient(0deg, blue, darkblue) : @linear-gradient(0deg, red, darkred);
            Text {
                text: i;
                font-size: 24px;
            }
            TouchArea {
                // used to detect which element is currently in the middle of the viewport
                clicked => {
                    root.clicked-index = i;
                }
            }
        }
    }

    out property <length> height_ <=> self.height;
    out property <length> content-y <=> listview.content-y;
    out property <length> content-height <=> listview.content-height;

    out property <int> clicked-index: 0;
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::PointerEventButton, platform::WindowEvent, LogicalPosition};
use slint_testing::{LogicalPoint, BackendMouseEvent, TouchPhase};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollDirection {
    Down,
    Up,
}

impl ScrollDirection {
    fn name(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Up => "up",
        }
    }

    fn delta_y(self, delta: f32) -> f32 {
        match self {
            Self::Down => -delta,
            Self::Up => delta,
        }
    }
}

let instance = Test::new().unwrap();
let window = instance.window();
let scroll_position = LogicalPoint::new(300.0, 300.0);

let send_event = |event| {
    window.dispatch_event(event);
};

let send_pressed_event = |x, y| {
    send_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(x, y),
        button: PointerEventButton::Left,
    });
};

let send_released_event = |x, y| {
    send_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(x, y),
        button: PointerEventButton::Left,
    });
};

let send_moved_event = |x, y| {
    send_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
};

let send_wheel_event = |delta_y, phase| {
    send_event(WindowEvent::internal(BackendMouseEvent::Wheel {
        position: scroll_position,
        delta_x: 0.0,
        delta_y,
        phase,
    }));
};

let probe_index = |direction| {
    let probe_y = match direction {
        ScrollDirection::Down => instance.get_height_() - 1.0,
        ScrollDirection::Up => 1.0,
    };
    send_pressed_event(300.0, probe_y);
    send_released_event(300.0, probe_y);
    instance.get_clicked_index()
};

let wait_for_scroll_animation = || {
    let mut current_content_y = instance.get_content_y();
    loop {
        slint_testing::mock_elapsed_time(16);
        let new_content_y = instance.get_content_y();
        if current_content_y == new_content_y {
            break;
        }
        current_content_y = new_content_y;
    }
};

let assert_scroll_progress = |current_index: &mut i32, direction: ScrollDirection, method_name: &str| {
    let new_index = probe_index(direction);
    let progressed = match direction {
        ScrollDirection::Down => new_index >= *current_index,
        ScrollDirection::Up => new_index <= *current_index,
    };
    assert!(
        progressed,
        "Expected to scroll {} with {}, but the index went from {} to {}",
        direction.name(),
        method_name,
        *current_index,
        new_index
    );
    *current_index = new_index;
};

let run_bidirectional_scroll_test = |method_name: &str, scroll_step: &mut dyn FnMut(ScrollDirection)| {
    let target_content_y = |direction| match direction {
        ScrollDirection::Down => -instance.get_content_height() + instance.get_height_(),
        ScrollDirection::Up => 0.0,
    };

    for direction in [ScrollDirection::Down, ScrollDirection::Up] {
        let mut current_index = probe_index(direction);
        let target_index = match direction {
            ScrollDirection::Down => 99,
            ScrollDirection::Up => 0,
        };

        while match direction {
            ScrollDirection::Down => instance.get_content_y() > target_content_y(direction),
            ScrollDirection::Up => instance.get_content_y() < target_content_y(direction),
        } {
            // Note: probing the index sends click events, which would disturb the
            // active scroll gesture or its velocity calculation. Only probe before
            // the gesture starts and after the animation settled.
            scroll_step(direction);
            wait_for_scroll_animation();

            assert_scroll_progress(&mut current_index, direction, method_name);
        }

        let content_y = instance.get_content_y();
        let expected_content_y = target_content_y(direction);
        assert_eq!(
            content_y,
            expected_content_y,
            "Expected {} scrolling with {} to reach {}, but got {}",
            direction.name(),
            method_name,
            expected_content_y,
            content_y
        );
        assert_eq!(
            instance.get_clicked_index(),
            target_index,
            "Expected {} scrolling with {} to reach element {}, but got {}",
            direction.name(),
            method_name,
            target_index,
            instance.get_clicked_index()
        );
    }
};

// Test scrolling with mouse dragging.
let mut mouse_drag_step = |direction| {
    match direction {
        ScrollDirection::Down => {
            send_pressed_event(300.0, 300.0);
            slint_testing::mock_elapsed_time(16);

            send_moved_event(300.0, 200.0);
            slint_testing::mock_elapsed_time(16);

            send_moved_event(300.0, 150.0);
            slint_testing::mock_elapsed_time(16);

            send_released_event(300.0, 100.0);
            slint_testing::mock_elapsed_time(16);
        }
        ScrollDirection::Up => {
            send_pressed_event(300.0, 50.0);
            slint_testing::mock_elapsed_time(16);

            send_moved_event(300.0, 100.0);
            slint_testing::mock_elapsed_time(16);

            send_moved_event(300.0, 150.0);
            slint_testing::mock_elapsed_time(16);

            send_released_event(300.0, 200.0);
            slint_testing::mock_elapsed_time(16);
        }
    }
};
run_bidirectional_scroll_test("mouse dragging", &mut mouse_drag_step);

// Test scrolling with mouse wheel events. Regular wheel events only use TouchPhase::Moved.
let mut mouse_wheel_step = |direction: ScrollDirection| {
    send_wheel_event(direction.delta_y(400.0), TouchPhase::Moved);
};
run_bidirectional_scroll_test("mouse wheel", &mut mouse_wheel_step);

// Test scrolling with touchpad events. Touchpad scrolling uses Started/Moved/Ended.
let mut touchpad_step = |direction: ScrollDirection| {
    send_wheel_event(0.0, TouchPhase::Started);
    slint_testing::mock_elapsed_time(16);

    send_wheel_event(direction.delta_y(250.0), TouchPhase::Moved);
    slint_testing::mock_elapsed_time(16);

    send_wheel_event(direction.delta_y(150.0), TouchPhase::Moved);
    slint_testing::mock_elapsed_time(16);

    send_wheel_event(0.0, TouchPhase::Ended);
    slint_testing::mock_elapsed_time(16);
};
run_bidirectional_scroll_test("touchpad scrolling", &mut touchpad_step);

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_from_row_init.slint
mod elements_listview_ensure_row_visible_from_row_init {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Row 0's init runs during the ListView's layout pass and requests a scroll.
// The C++ repeater used to drop that request when the layout pass ended.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    out property <length> content-y <=> listview.content-y;
    out property <length> visible-height <=> listview.visible-height;
    out property <bool> requested;

    listview := ListView {
        width: 300px;
        height: 300px;
        for i in 20: Rectangle {
            height: 100px;
            init => {
                if i == 0 && !root.requested {
                    root.requested = true;
                    listview.ensure-row-visible(10, ScrollBehavior.instant);
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_requested());
assert_eq!(instance.get_content_y(), -(11. * 100. - instance.get_visible_height()));

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_smooth_differing_heights.slint
mod elements_listview_ensure_row_visible_smooth_differing_heights {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 600px;
    height: 640px;

    callback ensure-row-visible(int, ScrollBehavior);
    ensure-row-visible(row, behavior) => {
        listview.ensure-row-visible(row, behavior);
    }

    out property <length> content-y <=> listview.content-y;
    out property <length> visible-height <=> listview.visible-height;
    in-out property <int> clicked-index: -1;

    listview := ListView {
        x: 0;
        y: 0;
        width: 600px;
        height: 600px;

        for i in 1000: Rectangle {
            height: (i.mod(10) * 50 + 10) * 1px;
            background: i.mod(2) == 0 ? blue : red;

            TouchArea {
                clicked => {
                    root.clicked-index = i;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::{platform::PointerEventButton, platform::WindowEvent, LogicalPosition};

const FRAME_MS: u64 = 16;
const MAX_SCROLL_DURATION_MS: u64 = 3000;
const PROBE_INSET: f32 = 2.;
const OUTSIDE_LISTVIEW: LogicalPosition = LogicalPosition::new(300., 620.);

let instance = TestCase::new().unwrap();
let window = instance.window();
let viewport = instance.get_visible_height();
let row_height = |row: i32| ((row % 10) * 50 + 10) as f32;

let advance_frame_and_layout = || {
    slint_testing::mock_elapsed_time(FRAME_MS);
    window.dispatch_event(WindowEvent::PointerMoved { position: OUTSIDE_LISTVIEW });
    instance.get_content_y()
};

let run_until_settled = || {
    let mut previous = instance.get_content_y();
    let mut unchanged_frames = 0;
    let mut elapsed = 0;
    while unchanged_frames < 3 {
        assert!(elapsed <= MAX_SCROLL_DURATION_MS, "scrolling didn't settle within {MAX_SCROLL_DURATION_MS} ms");
        let y = advance_frame_and_layout();
        unchanged_frames = if y == previous { unchanged_frames + 1 } else { 0 };
        previous = y;
        elapsed += FRAME_MS;
    }
};

let row_at = |y: f32| {
    instance.set_clicked_index(-1);
    let position = LogicalPosition::new(300., y);
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    instance.get_clicked_index()
};

let assert_top_aligned = |row: i32| {
    assert_eq!(row_at(PROBE_INSET), row, "row {row} must start at the viewport's top edge");
    assert_eq!(row_at(row_height(row) - PROBE_INSET), row, "row {row} must start at the viewport's top edge");
};

let assert_bottom_aligned = |row: i32| {
    assert_eq!(row_at(viewport - PROBE_INSET), row, "row {row} must end at the viewport's bottom edge");
    assert_eq!(
        row_at(viewport - row_height(row) + PROBE_INSET),
        row,
        "row {row} must end at the viewport's bottom edge"
    );
};

let scroll_to = |row: i32| {
    instance.invoke_ensure_row_visible(row, ScrollBehavior::Smooth);
    run_until_settled();
};

assert_top_aligned(0);

// Close below the viewport.
scroll_to(5);
assert_bottom_aligned(5);

// Far below the viewport.
scroll_to(905);
assert_bottom_aligned(905);

// The last row.
scroll_to(999);
assert_bottom_aligned(999);

// Far above the viewport.
scroll_to(13);
assert_top_aligned(13);

// Close above the viewport.
scroll_to(11);
assert_top_aligned(11);

// Far below again, from a position reached by scrolling up.
scroll_to(507);
assert_bottom_aligned(507);

Ok(())
}
}
// tests/cases/elements/listview_interactive_animation.slint
mod elements_listview_interactive_animation {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Testing if the animation is applied to the flickable after mouse release. In this scenario only the y animation is triggered
// Because we move with the mouse only straight up

import { ListView } from "std-widgets.slint";
export component TestCase inherits Window {
    preferred-width: 300px;
    preferred-height: 300px;

    in-out property <string> result;
    in-out property <length> content-y <=> lv.content-y;

    lv := ListView {
        mouse-drag-pan-enabled: true;
        for _[num] in 2130000000: Rectangle {
            height: 20px;
            border-width: 1px;
            border-color: red;
            Text { text: num; }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
/// Simulate a mouse press at `(pressed_x, pressed_y)` and release at `(released_x, released_y)`
pub fn send_mouse_press_and_release<Component: slint::ComponentHandle>(
    component: &Component,
    pressed_x: f32,
    pressed_y: f32,
    released_x: f32,
    released_y: f32,
) {
    use slint::*;

    let window = component.window();
    let pressed_position = LogicalPosition::new(pressed_x, pressed_y);
    let released_position = LogicalPosition::new(released_x, released_y);
    let button = platform::PointerEventButton::Left;

    const NUM_MOVEMENTS: u64 = 10;
    const DURATION_MS: u64 = 50;
    const TIME_TO_RELEASE_MS: u64 = 2; // Below threshold
    let diff_x = (released_position.x - pressed_position.x) / NUM_MOVEMENTS as f32;
    let diff_y = (released_position.y - pressed_position.y) / NUM_MOVEMENTS as f32;

    window.dispatch_event(platform::WindowEvent::PointerMoved { position: pressed_position });
    window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button });
    for i in 0..NUM_MOVEMENTS {
        slint_testing::mock_elapsed_time(DURATION_MS / NUM_MOVEMENTS);
        window.dispatch_event(platform::WindowEvent::PointerMoved { position: LogicalPosition::new(pressed_position.x + i as f32 * diff_x, pressed_position.y + i as f32 * diff_y) });
    }
        slint_testing::mock_elapsed_time(TIME_TO_RELEASE_MS);
    window.dispatch_event(platform::WindowEvent::PointerReleased { position: released_position, button });
}

let instance = TestCase::new().unwrap();

// Scroll down
send_mouse_press_and_release(&instance, 5., 130., 5., 5.); // Scrolling up. Larger y is display bottom (Diff: 130 - 5 = 125)
// let the animation run for a bit
slint_testing::mock_elapsed_time(100);
// Due to the animation the value must be more than the diff of scrolling
assert!(instance.get_content_y() < -125., "Received: {}, Desired: smaller than {}", instance.get_content_y(), -125);

// Now scrolling up again
let old_content_y = instance.get_content_y();
println!("Old content y: {:?}", old_content_y);
send_mouse_press_and_release(&instance, 5., 0., 5., 75.); // Larger y is display bottom (Diff: 75 - 0)
// let the animation run for a bit
slint_testing::mock_elapsed_time(100);
assert!((instance.get_content_y() - old_content_y) > 75., "Received: {}, Desired: larger than {}", instance.get_content_y() - old_content_y, 75);

// Now scrolling up again but we hit the content limit
let old_content_y = instance.get_content_y();
println!("Old content y: {:?}", old_content_y);
send_mouse_press_and_release(&instance, 5., 0., 5., 75.);
// let the animation run for a bit
slint_testing::mock_elapsed_time(10000000); // Let the animation finish
assert_eq!(instance.get_content_y(), 0.);

Ok(())
}
}
// tests/cases/elements/listview_scroll_touch_pad.slint
mod elements_listview_scroll_touch_pad {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    in-out property <string> result;
    in-out property <length> content-y <=> lv.content-y;
    in-out property <length> content-width <=> lv.content-width;
    in-out property <length> content-height <=> lv.content-height;
    in-out property <length> height_ <=> self.height;

    lv := ListView {
        width: parent.width;
        height: parent.height;
        content-height: 10000px;
        content-width: 300px;
        mouse-drag-pan-enabled: true;
        for _[num] in 2130000000: Rectangle {
            height: 20px;
            border-width: 1px;
            border-color: red;
            Text { text: num; }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Testing if the animation is applied to the flickable after mouse release. In this scenario only the y animation is triggered
// Because we move with the mouse only straight up
use slint::*;
use slint::platform::WindowEvent;
use slint_testing::{BackendMouseEvent, TouchPhase, LogicalPoint};

const DISTANCE_THRESHOLD: f32 = 8.;
let instance = TestCase::new().unwrap();
let window = instance.window();

assert!(instance.get_content_height() > instance.get_height_(), "{} > {} not fulfilled", instance.get_content_height(), instance.get_height_());

// // Scroll down
let pressed_position = LogicalPoint::new(0., 0.);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Started }));
slint_testing::mock_elapsed_time(1);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -10., phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(10000); // No animation shall be triggered
assert_eq!(instance.get_content_y(), -10. + DISTANCE_THRESHOLD);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Moved })); // To reduce the delta t
slint_testing::mock_elapsed_time(5);
assert_eq!(instance.get_content_y(), -10. + DISTANCE_THRESHOLD);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -10., phase: TouchPhase::Moved }));
assert_eq!(instance.get_content_y(), -20. + DISTANCE_THRESHOLD);
slint_testing::mock_elapsed_time(5);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Ended }));
slint_testing::mock_elapsed_time(10000000); // Let the animation finish
assert!(instance.get_content_y() < -20. + DISTANCE_THRESHOLD, "Received: {}, Desired: smaller than {}", instance.get_content_y(), -20. + DISTANCE_THRESHOLD);

instance.set_content_y(-200.);
let content_y = instance.get_content_y();
println!("Viewport y: {}", content_y);

// // Scroll up again until the limit
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Started }));
slint_testing::mock_elapsed_time(1);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 10., phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(10000); // No animation shall be triggered
assert!(instance.get_content_y() == content_y + 10. - DISTANCE_THRESHOLD, "Received: {}, Desired: {}", instance.get_content_y(), content_y + 10. - DISTANCE_THRESHOLD);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 50., phase: TouchPhase::Moved })); // To reduce the delta t
slint_testing::mock_elapsed_time(1);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 50., phase: TouchPhase::Moved })); // To reduce the delta t
slint_testing::mock_elapsed_time(1);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 50., phase: TouchPhase::Moved })); // To reduce the delta t
slint_testing::mock_elapsed_time(1);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Ended }));
assert!(instance.get_content_y() < 0., "The animation shall not be finished yet: {:?}", instance.get_content_y());
slint_testing::mock_elapsed_time(10000); // Let the animation finish
assert!(instance.get_content_y() == 0., "Received: {}, Desired: {}", instance.get_content_y(), 0.);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Testing that the application does not crash when flicking with the mouse wheel and an animation is applied
use slint::*;
use slint_testing::{BackendMouseEvent, TouchPhase, LogicalPoint};
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
let window = instance.window();

assert!(instance.get_content_height() > instance.get_height_(), "{} > {} not fulfilled", instance.get_content_height(), instance.get_height_());

// Scroll down
let pressed_position = LogicalPoint::new(0., 0.);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Started }));
slint_testing::mock_elapsed_time(12);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -47.164063, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(14);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -43.35547, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(8);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -44.625, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(21);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -37.003906, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(0);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -44.441406, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(4);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -38.45703, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(34);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: -19.953125, phase: TouchPhase::Moved }));
slint_testing::mock_elapsed_time(0);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Ended }));

slint_testing::mock_elapsed_time(362);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 100.0) }); // This move is required to trigger a ensure_updated_listview()
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Started }));
slint_testing::mock_elapsed_time(12);
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 42.085938, phase: TouchPhase::Moved })); // Going up again
slint_testing::mock_elapsed_time(10000); // No animation shall be triggered
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel { position: pressed_position, delta_x: 0., delta_y: 0., phase: TouchPhase::Ended }));
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 100.0) });
// No crash

Ok(())
}
}
// tests/cases/focus/7058_scrolled_clip.slint
mod focus_7058_scrolled_clip {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


import { Button, TextEdit } from "std-widgets.slint";
export component TestCase inherits Window {
    preferred-height: 768px;
    preferred-width: 1024px;
    forward-focus: te;
    VerticalLayout {
        y: -1 * root.height;
        width: root.width;
        Rectangle {
            height: root.height;
        }
        te := TextEdit {
            height: root.height;

        }
    }
    out property <string> text <=> te.text;
    out property <bool> has-focus <=> te.has-focus;
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_has_focus(), true);
slint_testing::send_keyboard_string_sequence(&instance, "X");
slint_testing::send_keyboard_string_sequence(&instance, "Y");
slint_testing::send_keyboard_string_sequence(&instance, "Z");
assert_eq!(instance.get_text(), "XYZ");
assert_eq!(instance.get_has_focus(), true);

Ok(())
}
}
// tests/cases/focus/focus_on_removed_item.slint
mod focus_focus_on_removed_item {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Focusing an item whose repeater row was just removed must not hang while
// searching the tree for another item to focus.

export component TestCase inherits Window {
    width: 300px;
    height: 200px;
    in-out property <[int]> model: [0, 1];
    out property <bool> test: true;

    VerticalLayout {
        alignment: start;
        for x[i] in root.model: Rectangle {
            height: 40px;
            fs := FocusScope {
                enabled: false;
            }
            TouchArea {
                clicked => {
                    root.model.remove(i);
                    fs.focus();
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 150., 20.);
use slint::Model;
assert_eq!(instance.get_model().row_count(), 1);

Ok(())
}
}
// tests/cases/focus/keyboard_focus_capture.slint
mod focus_keyboard_focus_capture {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Use lowercase letters to avoid extra key events due to virtually pressing "Shift"

import { VerticalBox, ListView } from "std-widgets.slint";

export component TestCase inherits Window {
  width: 500px;
  height: 400px;

  property <[string]> features : [ "f" ];
  in-out property <string> result;

  FocusScope {
    focus-on-tab-navigation: false;
    capture-key-pressed(event) => {
      if (event.text == "x") {
        result += "Or:";
      }
      return reject;
    }

    VerticalBox {
      VerticalBox {
        if true: ListView {
          for f in features: FocusScope {
            capture-key-pressed(event) => {
              if (event.text == "x") {
                result += "I1r:";
              }
              return reject;
            }
            key-pressed(event) => {
                if (event.text == "x") {
                    result += "1:";
                    return accept;
                }
                return reject;
            }
          }
        }
        if false: Rectangle { }
      }
      FocusScope {
        capture-key-pressed(event) => {
          if (event.text == "x") {
            result += "I2a:";
            return accept;
          }
          return reject;
        }
        key-pressed(event) => {
            if (event.text == "x") {
                result += "2:";
                return accept;
            }
            return reject;
        }
      }
    }
  }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "Or:I1r:1:", "one tab");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "Or:I1r:1:Or:I2a:", "two tab");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "Or:I1r:1:Or:I2a:Or:I1r:1:", "three tab");

Ok(())
}
}
// tests/cases/focus/refused_programmatic.slint
mod focus_refused_programmatic {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// When the target of focus() refuses the focus, the focus moves on as with tabbing (issue #14893).

import { Button, LineEdit } from "std-widgets.slint";

global FocusLog {
    in-out property <bool> all-disabled;
    in-out property <string> focused;
    in-out property <FocusReason> reason;
}

component Scope inherits FocusScope {
    in property <string> name;
    enabled: !FocusLog.all-disabled;
    focus-gained(reason) => {
        FocusLog.focused = name;
        FocusLog.reason = reason;
    }
    focus-lost(reason) => {
        if (FocusLog.focused == name) {
            FocusLog.focused = "";
        }
    }
}

component Panel {
    forward-focus: refuses;
    refuses := Scope {
        name: "panel-refuses";
        enabled: false;
    }

    Rectangle {
        visible: false;
        Scope {
            name: "panel-hidden";
        }
    }
}

component Inner {
    Scope {
        name: "inner";
    }
}

component Outer {
    Rectangle {
        Inner { }
    }
}

export component TestCase inherits Window {
    width: 200px;
    height: 200px;

    in property <bool> all-disabled <=> FocusLog.all-disabled;
    out property <FocusReason> reason: FocusLog.reason;
    out property <string> focused: edit.has-focus ? "edit"
        : hidden-edit.has-focus ? "hidden-edit"
        : FocusLog.focused;

    public function focus-first() {
        first.focus();
    }
    public function focus-disabled-a() {
        disabled-a.focus();
    }
    public function focus-disabled-b() {
        disabled-b.focus();
    }
    public function focus-disabled-c() {
        disabled-c.focus();
    }
    public function focus-panel() {
        panel.focus();
    }
    public function focus-disabled-d() {
        disabled-d.focus();
    }
    public function focus-disabled-e() {
        disabled-e.focus();
    }
    public function focus-save() {
        save.focus();
    }
    public function focus-disabled-last() {
        disabled-last.focus();
    }

    first := Scope {
        name: "first";
    }

    disabled-a := Scope {
        enabled: false;
    }

    Scope {
        name: "no-tab";
        focus-on-tab-navigation: false;
    }

    Rectangle {
        visible: false;
        Rectangle {
            Scope {
                name: "hidden-deep";
            }
        }
    }

    Scope {
        name: "after-hidden";
    }

    disabled-b := Scope {
        enabled: false;
    }

    Flickable {
        y: 100px;
        height: 40px;
        viewport-height: 400px;

        Scope {
            name: "hidden-in-flick";
            height: 20px;
            visible: false;
        }

        // Scrolled out of view
        Scope {
            name: "in-flick";
            y: 300px;
            height: 20px;
        }
    }

    disabled-c := Scope {
        enabled: false;
    }

    Flickable {
        y: 150px;
        height: 40px;
        viewport-height: 400px;

        // Scrolled out of view, with the item scrolled out of its view too
        Flickable {
            y: 200px;
            height: 40px;
            viewport-height: 400px;

            Scope {
                name: "in-nested-flick";
                y: 300px;
                height: 20px;
            }
        }
    }

    panel := Panel { }

    Panel {
        visible: false;
    }

    Outer { }

    disabled-d := Scope {
        enabled: false;
    }

    if false: Scope {
        name: "if-false";
    }

    if true: Rectangle {
        visible: false;
        Scope {
            name: "hidden-in-if";
        }
    }

    if true: Scope {
        name: "in-if";
    }

    disabled-e := Scope {
        enabled: false;
    }

    for i in 4: Scope {
        name: "for-" + i;
        enabled: i != 0 && !FocusLog.all-disabled;
        visible: i != 1;
    }

    save := Button {
        enabled: false;
    }

    hidden-edit := LineEdit {
        visible: false;
        enabled: !FocusLog.all-disabled;
    }

    edit := LineEdit {
        enabled: !FocusLog.all-disabled;
    }

    disabled-last := Scope {
        enabled: false;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::private_unstable_api::re_exports::FocusReason;

let instance = TestCase::new().unwrap();

instance.invoke_focus_first();
assert_eq!(instance.get_focused(), "first");
assert_eq!(instance.get_reason(), FocusReason::Programmatic);

// Skips an item that opted out of tabbing, and one hidden two levels up
instance.invoke_focus_disabled_a();
assert_eq!(instance.get_focused(), "after-hidden");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// Skips an item hidden inside a Flickable, but not one the Flickable scrolled out of view
instance.invoke_focus_disabled_b();
assert_eq!(instance.get_focused(), "in-flick");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

instance.invoke_focus_disabled_c();
assert_eq!(instance.get_focused(), "in-nested-flick");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// Through forward-focus into a sub-component, past items hidden in it and a hidden instance of it,
// into a sub-component nested in another one
instance.invoke_focus_panel();
assert_eq!(instance.get_focused(), "inner");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// Past a false `if` and a hidden item in a true one
instance.invoke_focus_disabled_d();
assert_eq!(instance.get_focused(), "in-if");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// Past a disabled and a hidden repeated item
instance.invoke_focus_disabled_e();
assert_eq!(instance.get_focused(), "for-2");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// From a disabled Button past a hidden LineEdit
instance.invoke_focus_save();
assert_eq!(instance.get_focused(), "edit");

// Wraps around to the first item
instance.invoke_focus_disabled_last();
assert_eq!(instance.get_focused(), "first");
assert_eq!(instance.get_reason(), FocusReason::TabNavigation);

// Ends without focus when no item accepts it
instance.set_all_disabled(true);
instance.invoke_focus_disabled_a();
assert_eq!(instance.get_focused(), "");

Ok(())
}
}
// tests/cases/focus/text-input-focused-popup-close.slint
mod focus_text_input_focused_popup_close {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { LineEdit } from "std-widgets.slint";

// When the popup closes the `text-input-focused` must be false as well to close also the virtual keyboard

export component TestCase inherits Window {
    init => {
        popup.show();
    }

    callback close_popup;
    close_popup => {
        popup.close();
    }

    popup:= PopupWindow {
        Timer {
            running: true;
            interval: 200ms;
            triggered => {
                le.focus();
                self.running = false;
            }
        }

        le := LineEdit {}
    }

    out property<bool> focused: TextInputInterface.text-input-focused;

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_focused());

slint_testing::mock_elapsed_time(500);
assert!(instance.get_focused());

instance.invoke_close_popup();
assert!(!instance.get_focused());

Ok(())
}
}
// tests/cases/input/clip_mouse.slint
mod input_clip_mouse {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component Clip {
    // the presence of a Clip element should not impact the rest
}

component MaybeClip inherits Rectangle {
    width: 10phx;
    height: 10phx;
    in-out property <int> touch;
    Rectangle {
        background: red;
        x: 5phx;
        y: -10phx;
        width: 15phx;
        height: 15phx;
        TouchArea {
            clicked => { touch+=1; }
        }
    }
}

component ClipAlias {
    in property c <=> r.clip;
    r := Rectangle {
        width: 0px;
        TouchArea {
            width: root.width;
            clicked => {
                debug("Error");
            }
        }
    }
}

export component TestCase inherits Rectangle {
    height: 100phx;
    width: 100phx;
    in-out property <int> touch1 <=> el1.touch;
    in-out property <int> touch2 <=> el2.touch;
    in-out property <bool> el1clip;

    el1 := MaybeClip {
        clip <=> el1clip;
        x: 10phx;
        y: 10phx;
    }

    el2 := MaybeClip {
        clip: true;
        x: 30phx;
        y: 30phx;
    }

    // MaybeClip must be inlined when "clip" is set, but not when it isn't. Test that we can have
    // a combination of inlined and non inlined item
    MaybeClip { y:0; x: 5000px; }

    ClipAlias { c: true; width: 100%; height:100%; }

    test_rect := Rectangle { clip: true; }
    in-out property <bool> test: test_rect.clip;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_test(), true);
assert_eq!(instance.get_el1clip(), false);

// clip, outside
slint_testing::send_mouse_click(&instance, 37., 27.);
assert_eq!(instance.get_touch1(), 0, "a. touch1");
assert_eq!(instance.get_touch2(), 0, "a. touch2");

// clip, inside
slint_testing::send_mouse_click(&instance, 37., 33.);
assert_eq!(instance.get_touch1(), 0, "b. touch1");
assert_eq!(instance.get_touch2(), 1, "b. touch2");

// no-clip, outside
slint_testing::send_mouse_click(&instance, 17., 7.);
assert_eq!(instance.get_touch1(), 1, "c. touch1");
assert_eq!(instance.get_touch2(), 1, "c. touch2");

// no-clip, inside
slint_testing::send_mouse_click(&instance, 17., 13.);
assert_eq!(instance.get_touch1(), 2, "d. touch1");
assert_eq!(instance.get_touch2(), 1, "d. touch2");

// now clip also el1
instance.set_el1clip(true);
slint_testing::send_mouse_click(&instance, 17., 7.);
assert_eq!(instance.get_touch1(), 2, "e. touch1");
assert_eq!(instance.get_touch2(), 1, "e. touch2");

Ok(())
}
}
// tests/cases/input/dragarea_modifiers.slint
mod input_dragarea_modifiers {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//
// Verifies that pressing modifier keys mid-drag updates `event.proposed-action`
// and therefore the target's chosen `current-action`, even without mouse motion.

export global Api {
    pure callback make-data() -> data-transfer;
}

export component TestCase inherits Window {
    pure callback make-data <=> Api.make-data;

    width: 100px;
    height: 200px;
    out property <DragAction> current-action <=> dropper.current-action;

    VerticalLayout {
        Rectangle {
            background: red;
            DragArea {
                data: Api.make-data();
                allow-copy: true;
                allow-move: true;
                allow-link: true;
            }
        }
        Rectangle {
            background: blue;
            dropper := DropArea {
                // Echo whatever the runtime proposed from modifier state.
                can-drop(event) => event.proposed-action;
                dropped(event) => event.proposed-action;
            }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};
use slint::private_unstable_api::re_exports::{DragAction, Key};

let instance = TestCase::new().unwrap();
instance.on_make_data(|| slint::SharedString::from("payload").into());

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(20.0, 25.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(21.0, 40.0) });
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(22.0, 120.0) });
slint_testing::mock_elapsed_time(20);
// No modifiers -> first allowed action (move).
assert_eq!(instance.get_current_action(), DragAction::Move);

// Ctrl pressed without any mouse motion → proposed-action becomes copy.
instance.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
assert_eq!(instance.get_current_action(), DragAction::Copy);

// Adding Shift → Ctrl+Shift → link.
instance.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
assert_eq!(instance.get_current_action(), DragAction::Link);

// Release Ctrl → Shift alone → move.
instance.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
assert_eq!(instance.get_current_action(), DragAction::Move);

// Release Shift -> back to the no-modifier default (move).
instance.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
assert_eq!(instance.get_current_action(), DragAction::Move);

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(22.0, 120.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(20);
// Drag is over: `current-action` resets to `None` (no drag is hovering anywhere).
assert_eq!(instance.get_current_action(), DragAction::None);


Ok(())
}
}
// tests/cases/input/visible_mouse.slint
mod input_visible_mouse {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component Clip {
    // the presence of a Clip element should not impact the rest
}


component MaybeVisible inherits Rectangle {
    width: 10phx;
    height: 10phx;
    in-out property <int> touch;
    out property has-hover <=> ta.has-hover;
    Rectangle {
        background: red;
        x: 5phx;
        y: -10phx;
        width: 15phx;
        height: 15phx;
        ta := TouchArea {
            clicked => { touch+=1; }
        }
    }
}

component Invisible inherits TouchArea {
    visible: false;
}

component VisibleAlias {
    in property v <=> r.visible;
    r := Rectangle {
        TouchArea {
            clicked => {
                debug("Error");
            }
        }
    }
}

export component TestCase inherits Rectangle {
    height: 100phx;
    width: 100phx;
    in-out property <int> touch1 <=> el1.touch;
    in-out property <int> touch2 <=> el2.touch;
    in-out property <bool> el1visible : true;
    out property el1-has-hover <=> el1.has-hover;

    el1 := MaybeVisible {
        visible <=> el1visible;
        x: 10phx;
        y: 10phx;
    }

    el2 := MaybeVisible {
        visible: false;
        x: 30phx;
        y: 30phx;
    }

    Invisible {  }

    VisibleAlias { v:false; width: 100%; height: 100%; }

    test_rect := Rectangle { }
    in-out property <bool> test: test_rect.visible && !el2.visible && el1.visible;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();


assert_eq!(instance.get_test(), true);
assert_eq!(instance.get_el1visible(), true);

// el2 !visible, outside
slint_testing::send_mouse_click(&instance, 37., 27.);
assert_eq!(instance.get_touch1(), 0);
assert_eq!(instance.get_touch2(), 0);

// el2 !visible, inside
slint_testing::send_mouse_click(&instance, 37., 33.);
assert_eq!(instance.get_touch1(), 0);
assert_eq!(instance.get_touch2(), 0);
assert!(!instance.get_el1_has_hover());


// el1 visible, outside
slint_testing::send_mouse_click(&instance, 17., 7.);
assert_eq!(instance.get_touch1(), 1);
assert_eq!(instance.get_touch2(), 0);
assert!(instance.get_el1_has_hover());

// el1 visible, inside
slint_testing::send_mouse_click(&instance, 17., 13.);
assert_eq!(instance.get_touch1(), 2);
assert_eq!(instance.get_touch2(), 0);
assert!(instance.get_el1_has_hover());

// now makes el invisible
instance.set_el1visible(false);
slint_testing::send_mouse_click(&instance, 17., 7.);
assert_eq!(instance.get_touch1(), 2);
assert_eq!(instance.get_touch2(), 0);
assert!(!instance.get_el1_has_hover());

Ok(())
}
}
// tests/cases/issues/issue_10321_tab_focus_nested_flickable.slint
mod issues_issue_10321_tab_focus_nested_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore backtab

// Test tab/shift-tab with nested Flickables: the inner Flickable is
// scrolled out of the outer Flickable's viewport.

export component TestCase inherits Window {
    width: 120px;
    height: 200px;

    out property <int> focused-index: -1;

    outer := Flickable {
        width: 100%;
        height: 100%;
        content-height: 500px;

        FocusScope {
            y: 0;
            width: 100%;
            height: 60px;
            focus-gained(_) => { root.focused-index = 0; }
            Rectangle { width: 100%; height: 100%; background: red; }
        }

        inner := Flickable {
            y: 300px;
            width: 100%;
            height: 200px;
            content-height: 400px;

            VerticalLayout {
                width: parent.width;
                spacing: 10px;

                for val[_] in [1, 2, 3] : FocusScope {
                    width: 100%;
                    height: 60px;
                    focus-gained(_) => { root.focused-index = val; }
                    Rectangle {
                        width: 100%;
                        height: 100%;
                        background: val == 1 ? green : val == 2 ? blue : purple;
                    }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_focused_index(), -1);

for i in 0..=3 {
    slint_testing::send_keyboard_string_sequence(&instance, "\t");
    assert_eq!(instance.get_focused_index(), i, "tab to item {i}");
}
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert_eq!(instance.get_focused_index(), 0, "tab wraps to item 0");

for i in (0..=3).rev() {
    slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
    assert_eq!(instance.get_focused_index(), i, "backtab to item {i}");
}
slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
assert_eq!(instance.get_focused_index(), 3, "backtab wraps to item 3");

Ok(())
}
}
// tests/cases/issues/issue_11127_listview-const-height.slint
mod issues_issue_11127_listview_const_height {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component ScrollView {
    out property <length> visible_width;
    out property <length> visible_height;
    in_out property <length> content_width;
    in_out property <length> content_height;
    in_out property <length> content_x;
    in_out property <length> content_y;

    flickable := Flickable {
        @children
    }
}

component ListView inherits ScrollView { }

export component TestCase inherits Window {
    width: 164px;
    height: 164px;
    ListView {
        width: 100%; height: 100%;
        for entry in 666: VerticalLayout {
            HorizontalLayout {
                height: 40px;
                Text { text: entry; }
            }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 50., 50.);

Ok(())
}
}
// tests/cases/issues/issue_14201_listview_negative_height.slint
mod issues_issue_14201_listview_negative_height {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A ListView with a negative height, like `root.height - 50px` before the window gets its size,
// creates no row until it gets a height, instead of re-creating rows until the instantiation gives up.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 100px;
    height: 100px;

    in-out property <length> list-height: -10px;
    in-out property <int> init-count;

    ListView {
        height: root.list-height;
        for index in 3: Rectangle {
            height: 20px;
            init => {
                root.init-count += 1;
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_init_count(), 0);
instance.set_list_height(50.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_init_count(), 3);
// Without a height again, the rows go, and come back with the height.
instance.set_list_height(0.);
slint_testing::send_mouse_click(&instance, 5., 5.);
instance.set_list_height(50.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_init_count(), 6);

Ok(())
}
}
// tests/cases/issues/issue_2780_listview_crash.slint
mod issues_issue_2780_listview_crash {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// This test case verifies that the listview updates its layout / geometry when the
// entire model changes. This test works by triggering layout updates by simulating
// mouse clicks, which results in item tree traversal and ensure_updated_listview
// calls, similar to when painting. The actual model change is triggered via simulated
// mouse clicks into the touch area further down.
// Note: The C++ test uses the same test method, but due to its differing implementation
// it's not testing the same code path.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    in-out property pos <=> lv.content-y;
    out property <int> clicked-idx: -1;
    in-out property<[color]> the_model: [Colors.red, Colors.blue, Colors.yellow, Colors.pink, Colors.orange, Colors.aliceblue, Colors.limegreen];
    lv := ListView {
        for col[idx] in the_model: Rectangle {
            height: 100px;
            background: col;
            TouchArea {
                clicked => {
                    clicked-idx = idx;
                    the_model = [Colors.gray];
                }
            }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

instance.set_pos(-400.);

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_clicked_idx(), 4);

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_clicked_idx(), 0);

Ok(())
}
}
// tests/cases/issues/issue_5375_children_in_popup.slint
mod issues_issue_5375_children_in_popup {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component DialogBox {

    public function show-dialog() {
        dialog.show();
    }

    dialog := PopupWindow {
        x: 10px;
        y: 20px;
        width: 20px;
        height: 20px;
        Rectangle {
            background: yellow;
            @children
        }
    }
}

export component TestCase inherits Window {
    height: 300px;
    width: 300px;
    in-out property<int> clicked;
    dialog := DialogBox {
        x: 100px;
        y: 0px;
        r:= Rectangle {
            background: purple;
            TouchArea {
                clicked => { clicked+=1; }
            }
        }
    }
    TouchArea {
        clicked => {
            dialog.show-dialog();
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 120., 25.);
assert_eq!(instance.get_clicked(), 0);
slint_testing::send_mouse_click(&instance, 120., 25.);
assert_eq!(instance.get_clicked(), 1);
slint_testing::send_mouse_click(&instance, 120., 25.);
assert_eq!(instance.get_clicked(), 1);



Ok(())
}
}
// tests/cases/issues/issue_8144_optimized-used.slint
mod issues_issue_8144_optimized_used {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0



enum PaletteLevel { l1, l2, l3 }

component Palette {
   in property <PaletteLevel> palette-level;
   in property <PaletteLevel> palette-level2;
   out property <int> result : palette-level == PaletteLevel.l1 ? 45
                                         : palette-level == PaletteLevel.l2 ? 89
                                         :                                    32;
   out property <int> result2 : palette-level2 == PaletteLevel.l1 ? 12
                                         : palette-level2 == PaletteLevel.l2 ? 13
                                         :                                    14;
}


export component TestCase inherits Window {
    preferred-height: 300px;
    preferred-width: 300px;
    palette := Palette { palette-level: PaletteLevel.l2; palette-level2: PaletteLevel.l2; }

    t := Text {
        text: palette.result;
        font-size: palette.result2 * 1px;
    }
    TouchArea {
        clicked => {
            result = t.text;
        }
    }
    out property <string> result;
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 101., 101.);
assert_eq!(instance.get_result(), "89");

Ok(())
}
}
// tests/cases/layout/flickable_in_layout.slint
mod layout_flickable_in_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    VerticalLayout {
        padding: 7px;
        Flickable {
            v:= VerticalLayout {
                padding: 0;
                spacing: 0;
                for i in 6: Text {
                    height: 100px;
                    width: 100px;
                    text: "Test";
                }
            }
        }
    }

    out property <bool> test: root.min_width == 7px*2 && root.min_height == 7px*2 && root.preferred_width == 114px && root.preferred_height == 14px + 600px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/layout/issue_2537_visible_in_listview.slint
mod layout_issue_2537_visible_in_listview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Rows that set `visible` keep their height, like elements in a layout.
// Hidden rows don't react to clicks.

import { ListView } from "std-widgets.slint";

export struct Box {
    visible: bool,
}

export component TestCase inherits Window {
    in property<[Box]> boxes: [{visible: false}, {visible: true}, {visible: false}, { visible: true }];
    preferred-width: 150px;
    preferred-height: 150px;
    out property<int> val;
    out property<length> content-height: lv.content-height;
    lv := ListView {
        for box[i] in root.boxes: Rectangle {
                height: 25px;
                visible: box.visible;
                Text { text: i; }
                TouchArea { clicked => {val*=10;val+=i;}}
        }
    }

}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
for y in [5., 30., 55., 80.] {
    slint_testing::send_mouse_click(&instance, 5., y);
}
assert_eq!(instance.get_val(), 13);
assert_eq!(instance.get_content_height(), 100.);

Ok(())
}
}
// tests/cases/lookup/rust_names.slint
mod lookup_rust_names {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


// Just use some of the internal names used in Slint to make sure it still compiles

import { Button, ComboBox, ListView, LineEdit } from "std-widgets.slint";

export struct Some {}
export struct None { s: Some }
export struct Option { n: None }
export struct Component {o: Option }
export struct Model { c: Component }
export struct Result { m: Model }
export struct Ok { r: Result }
export struct Property { value: string }
export struct PropertyAnimation { property: Property }
export struct Callback {}
export struct Rc {}
export struct Weak {}
export enum WindowAdaptor { Window }
export struct WindowItem {}
export struct Slint { slint: string }
export struct LayoutInfo { layout: int }
export struct BoxLayoutData { layout: length }
export struct core { core: string }
export enum alloc { Err, Ok }

export enum Slice { xxx }
export enum Coord { xxx }
//export enum vtable { a, b, c }
export struct AccessibleRole { value: Coord }
export enum Default { a, b, c }


export global ComponentInstance {
    out property <Ok> ok;
}

export global GridLayoutInputData {
    callback begin;
}

export component SharedString {
    out property <Property> slint: { value: "foobar" };
    property ok <=> ComponentInstance.ok;
}

component T {
    in property <core> T;
}

export global ItemVTable {}

export component TestCase  {

    in property <Default> def: Default.b;
    out property <BoxLayoutData> blt: { layout: 45phx };

    slint := SharedString {}
    Button { text: "hello" + 42; }
    ComboBox {}
    T { T: { core: "foo" }; }

    in-out property <int> Err;
    animate Err { duration: 45s; }

    out property <bool> test: slint.slint.value == "foobar";

    Timer { interval: 45ms; }

    if true: ListView {
        for sp in 42 : LineEdit {}
    }

}

}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_test(), true);

Ok(())
}
}
// tests/cases/models/for_number_dirty.slint
mod models_for_number_dirty {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Issue #9218: `for i in count` keeps the instances of the existing rows when `count` is
// re-evaluated, whether its value changes or not.

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;

    in property <int> value: 2;
    in property <bool> toggle;
    property <int> count: toggle ? value : value;
    in-out property <string> r;

    HorizontalLayout {
        for i in count: TouchArea {
            property <int> c;
            init => {
                r += "init" + i + ".";
            }
            clicked => {
                c += 1;
                r += "click" + i + "(" + c + ").";
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 10., 50.);
assert_eq!(instance.get_r(), "init0.init1.click0(1).");
instance.set_r("".into());

// `count` is dirty but has the same value
instance.set_toggle(true);
slint_testing::send_mouse_click(&instance, 10., 50.);
assert_eq!(instance.get_r(), "click0(2).");
instance.set_r("".into());

// A row is added
instance.set_value(3);
slint_testing::send_mouse_click(&instance, 10., 50.);
assert_eq!(instance.get_r(), "init2.click0(3).");
instance.set_r("".into());

// Rows are removed
instance.set_value(1);
slint_testing::send_mouse_click(&instance, 10., 50.);
assert_eq!(instance.get_r(), "click0(4).");

Ok(())
}
}
// tests/cases/models/if_lookup.slint
mod models_if_lookup {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0



export component TestCase inherits Rectangle {
    width: 100phx;
    height: 100phx;
    background: white;
    in-out property<int> top_level: 42;

    in-out property<bool> cond1;

    Rectangle {
        property <string> blah: "ddd";
        Rectangle {
            property <bool> cc <=> cond1;
            property <bool> blah: false;
            if (self.cc || self.blah) : TouchArea {
                property <int> cc: 0;
                clicked => {
                    top_level += 50;
                }
            }
        }
    }

}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_top_level(), 42);

instance.set_cond1(true);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_top_level(), 92);

instance.set_cond1(false);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_top_level(), 92);

Ok(())
}
}
// tests/cases/models/listview_remove_above.slint
mod models_listview_remove_above {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Regression test for #11319: when a row is removed from a model above the
// visible range of a ListView (typically while scrolled to the bottom), the
// existing repeater instances must update their model row indices and data,
// otherwise they keep showing stale values.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 200px;

    in-out property <[int]> model;
    in-out property <length> content-y <=> lv.content-y;
    out property <length> content-height <=> lv.content-height;

    out property <string> clicked-values;

    public function reset-clicked-values() {
        clicked-values = "";
    }

    lv := ListView {
        for value[idx] in root.model: TouchArea {
            height: 20px;
            clicked => {
                root.clicked-values += "[" + idx + "=" + value + "]";
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{Model, VecModel, SharedString};
use std::rc::Rc;

let instance = TestCase::new().unwrap();
let model = Rc::new(VecModel::from((0..100).collect::<Vec<i32>>()));
instance.set_model(model.clone().into());

// Helper that clicks every visible row.
let click_all = |inst: &TestCase| {
    inst.invoke_reset_clicked_values();
    for row in 0..10 {
        let y = 10.0 + row as f32 * 20.0;
        slint_testing::send_mouse_click(inst, 50., y);
    }
};

// Initial layout: model is [0..100], viewport at top, items 0..9 visible.
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[0=0][1=1][2=2][3=3][4=4][5=5][6=6][7=7][8=8][9=9]")
);
assert_eq!(instance.get_content_height(), 100. * 20.);
assert_eq!(instance.get_content_y(), 0.);

// Scroll to the bottom: items 90..99 should be visible.
instance.set_content_y(-1800.);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[90=90][91=91][92=92][93=93][94=94][95=95][96=96][97=97][98=98][99=99]")
);
assert_eq!(instance.get_content_y(), -1800.);

// Remove the very first row. After the removal, indices have shifted by one:
// row 89 contains value 90, ..., row 98 contains value 99. The viewport stays
// anchored to the bottom and clamps to the new max scroll position.
model.remove(0);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[89=90][90=91][91=92][92=93][93=94][94=95][95=96][96=97][97=98][98=99]")
);
assert_eq!(instance.get_content_height(), 99. * 20.);
assert_eq!(instance.get_content_y(), -1780.);

// Removing further rows from the top should keep the visible range consistent.
model.remove(0);
model.remove(0);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[87=90][88=91][89=92][90=93][91=94][92=95][93=96][94=97][95=98][96=99]")
);
assert_eq!(instance.get_content_height(), 97. * 20.);
assert_eq!(instance.get_content_y(), -1740.);

// === Coverage for the other model mutations ===
// Reset to a fresh model and scroll to the middle so we can exercise
// row_changed / row_added / row_removed in different positions.
let model2 = Rc::new(VecModel::from((0..100).collect::<Vec<i32>>()));
instance.set_model(model2.clone().into());
instance.set_content_y(-800.);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=45][46=46][47=47][48=48][49=49]")
);
assert_eq!(instance.get_content_y(), -800.);

// row_changed on a visible row.
model2.set_row_data(45, 999);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=999][46=46][47=47][48=48][49=49]")
);

// row_changed on a row above the visible range: must not affect the display.
model2.set_row_data(10, 8888);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=999][46=46][47=47][48=48][49=49]")
);

// row_added in the middle of the visible range.
model2.insert(45, -1);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=-1][46=999][47=46][48=47][49=48]")
);

// row_removed from the middle of the visible range, undoing the insert above.
model2.remove(45);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=999][46=46][47=47][48=48][49=49]")
);

// row_removed entirely below the visible range: no visible change.
model2.remove(99);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=999][46=46][47=47][48=48][49=49]")
);
assert_eq!(instance.get_content_y(), -800.);

// row_added entirely before the visible range (mirror of #11319): existing
// instances stay anchored to the same values, but their model row index
// shifts up by one.
model2.insert(0, -10);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[41=40][42=41][43=42][44=43][45=44][46=999][47=46][48=47][49=48][50=49]")
);
assert_eq!(instance.get_content_y(), -820.);

// row_removed entirely before the visible range while mid-list: symmetric
// with the insert(0, ...) case above. Undoes that insert.
model2.remove(0);
click_all(&instance);
assert_eq!(
    instance.get_clicked_values(),
    SharedString::from("[40=40][41=41][42=42][43=43][44=44][45=999][46=46][47=47][48=48][49=49]")
);
assert_eq!(instance.get_content_y(), -800.);

Ok(())
}
}
// tests/cases/models/repeater_removed_while_handling_event.slint
mod models_repeater_removed_while_handling_event {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Removing a row destroys the repeated item tree of that row right away, while the handler that
// triggered the removal keeps running: the event dispatch holds the inner element's own item tree
// alive, but its parent chain is gone. Nothing the handler reaches for through that dead chain may
// panic. A read yields the default, a write is dropped, and a call does nothing.

struct Rec {
    len: length,
    name: string,
}

export component TestCase {
    width: 300px;
    height: 300px;

    in-out property <[int]> model;
    callback remove-row();

    out property <int> clicked;
    in-out property <int> counter;
    in-out property <MouseCursor> cursor: MouseCursor.crosshair;
    out property <bool> fs-has-focus: fs.has-focus;
    out property <bool> ta-enabled: ta.enabled;

    callback noop() -> int;
    callback noop2() -> int;
    callback rec-cb() -> Rec;
    in-out property <Rec> rec: { len: 5px, name: "n" };
    function bump() -> int { root.counter += 1; return root.counter; }

    fs := FocusScope { }
    ta := TouchArea { x: 0px; y: 0px; width: 0px; height: 0px; }
    tmr := Timer { interval: 1s; running: false; triggered => { } }

    for row in model: Rectangle {
        x: 0px;
        y: 0px;
        width: 100px;
        height: 100px;

        row-fs := FocusScope { }

        for _idx in 1: TouchArea {
            // In the inner repeater, so it outlives the removal along with the handler.
            live-rect := Rectangle { }

            clicked => {
                root.clicked += 1;
                root.remove-row();
                // This row is gone, so nothing below reaches its target anymore.
                row-fs.focus();
                fs.focus();
                row = 42;
                // Two callbacks, so one operator has a missing value on both sides.
                root.counter = root.noop() + root.noop2();
                root.counter = root.bump();
                ta.enabled = !ta.enabled;
                self.enabled = ta.enabled;
                self.mouse-cursor = root.cursor;
                live-rect.width = root.rec.len;
                live-rect.height = root.rec-cb().len;
                live-rect.background = root.rec.name == "" ? red : blue;
                tmr.restart();
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::Model;
let instance = TestCase::new().unwrap();
let model = std::rc::Rc::new(slint::VecModel::from(vec![1i32]));
instance.set_model(model.clone().into());
let m = model.clone();
instance.on_remove_row(move || { m.remove(0); });

slint_testing::send_mouse_click(&instance, 50., 50.);
assert_eq!(instance.get_clicked(), 1);
assert_eq!(instance.get_counter(), 0);
assert!(instance.get_ta_enabled());
assert_eq!(model.row_count(), 0);
assert!(!instance.get_fs_has_focus());

// the row is gone, so a second click hits nothing
slint_testing::send_mouse_click(&instance, 50., 50.);
assert_eq!(instance.get_clicked(), 1);

Ok(())
}
}
// tests/cases/models/write_to_model_sub_component.slint
mod models_write_to_model_sub_component {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


component SubComponent inherits Rectangle {
    in-out property <[int]> m;
    in-out property <[int]> inner-m: [10];
    HorizontalLayout {
        for foo in m: r := Rectangle {
            function bump() {
                foo += 8;
            }
            function bump-from-for() {
                foo += 100;
            }
            if foo < 100 : TouchArea {
                height: 50px;
                y: 0px;
                clicked => { r.bump(); }
            }
            for bar in root.inner-m: TouchArea {
                height: 50px;
                y: 50px;
                clicked => { r.bump-from-for(); }
            }
        }
    }
}

export component TestCase inherits Rectangle {
    width: 100px;
    height: 100px;
    in-out property <[int]> mod;
    in-out property <[int]> inner-mod <=> sub.inner-m;
    sub := SubComponent {
        m: mod;
    }

    property <[int]> auto-outer: [1];
    property <[int]> auto-inner: [10];
    hl := HorizontalLayout {
        for item in root.auto-outer: el := HorizontalLayout {
            function bump-if() { item += 2; }
            function bump-for() { item += 4; }
            if true: Rectangle {
                width: 10px;
                init => { el.bump-if(); }
            }
            for sub-item in root.auto-inner: Rectangle {
                width: 10px;
                init => { el.bump-for(); }
            }
        }
    }
    out property <bool> test: hl.preferred-width > 0px && root.auto-outer[0] == 7 && root.auto-inner[0] == 10;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::Model;
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

let the_model = std::rc::Rc::new(slint::VecModel::<i32>::from(vec![1, 2, 3]));
instance.set_mod(the_model.clone().into());
slint_testing::send_mouse_click(&instance, 50., 25.);
assert_eq!(the_model.row_data(1).unwrap() , 2+8);

slint_testing::send_mouse_click(&instance, 50., 75.);
assert_eq!(the_model.row_data(1).unwrap(), 2 + 8 + 100);
assert_eq!(instance.get_inner_mod().row_data(0).unwrap(), 10);

Ok(())
}
}
// tests/cases/popups/menubar_empty.slint
mod popups_menubar_empty {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]

// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { AboutSlint, Button } from "std-widgets.slint";
export component TestCase inherits Window {

    in-out property <string> app_title: "Application";

    MenuBar { }

    vl := ContextMenuArea { Menu { } }


    out property <bool> check-geometry: vl.x == 0 && vl.y == 0 && vl.width == root.width && vl.height == root.height;
    out property <bool> test: check-geometry;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/popups/popupwindow_close.slint
mod popups_popupwindow_close {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase {
    width: 300px;
    height: 300px;

    in-out property <bool> popup-created;
    in-out property <int> click-count;
    in-out property <int> popup-selector: 0;
    in-out property <int> popup-clicked;
    out property <length> last-underneath-mouse-x: ta.mouse-x;
    out property <length> last-underneath-mouse-y: ta.mouse-y;

    callback do-close;
    do-close => {
        close-from-outside.close();
    }

    default-popup := PopupWindow {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a default";
        }
        init => {
            root.popup-created = true;
        }

        TouchArea {
            width: 7px; x: 0px;
            clicked => {
                popup-clicked += 1;
            }
        }
    }

    self-closing-popup := PopupWindow {
        close-on-click: false;
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a self-closing popup";
        }
        TouchArea {
            clicked => {
                self-closing-popup.close();
            }
        }
        init => {
            root.popup-created = true;
        }
    }

    close-from-outside := PopupWindow {
        close-on-click: false;
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a popup that only close from outside";
        }
        TouchArea {
            clicked => {
                popup-clicked += 1000;
            }
        }
        init => {
            root.popup-created = true;
        }
    }

    ta := TouchArea {
        clicked => {
            root.click-count = root.click-count + 1;
            if (root.popup-selector == 0) {
                root.popup-selector = 3;
                default-popup.show();
            } else if (root.popup-selector == 1) {
                root.popup-selector = 3;
                self-closing-popup.show();
            } else if (root.popup-selector == 2) {
                root.popup-selector = 3;
                close-from-outside.show();
            }
        }
    }
}

}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();

assert_eq!(instance.get_click_count(), 0);
assert_eq!(instance.get_popup_created(), false);

// --------- Default popup
instance.set_popup_selector(0);
instance.set_popup_created(false);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 0);

// Click to close
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Default popup but verify closed on press when outside
instance.set_popup_selector(0);
instance.set_popup_created(false);
instance.set_click_count(0);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// mouse grabbed, underneath won't notice
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1.0, 1.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);

// press should close
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(1.0, 1.0), button: PointerEventButton::Left });

// if it was closed, the underneath should receive the move event
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(12.0, 12.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 12.);
assert_eq!(instance.get_last_underneath_mouse_y(), 12.);

slint_testing::mock_elapsed_time(50);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(12.0, 12.0), button: PointerEventButton::Left });

assert_eq!(instance.get_click_count(), 1);

// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Popup with close-on-click: false
instance.set_popup_selector(1);
instance.set_popup_created(false);
instance.set_click_count(0);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// Click outside, nothing happens
slint_testing::send_mouse_click(&instance, 1., 1.);
assert_eq!(instance.get_click_count(), 1);
// Click outside again, nothing happens
slint_testing::send_mouse_click(&instance, 295., 295.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1);

// Click on the popup, it's registered and the custom TouchArea calls close()
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);

// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Popup with close-on-click: false closed externally
instance.set_popup_selector(2);
instance.set_popup_created(false);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// Click outside, nothing happens
slint_testing::send_mouse_click(&instance, 1., 1.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1);

// Click on the popup, it's registered but nothing is done
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1001);
// Click again to verify that it was _not_ closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 2001);

// Close manually and verify that subsequent click is passed through
instance.invoke_do_close();
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
instance.invoke_do_close();
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 3);
assert_eq!(instance.get_popup_clicked(), 2001);



Ok(())
}
}
// tests/cases/popups/popupwindow_context.slint
mod popups_popupwindow_context {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Palette } from "std-widgets.slint";

export component TestCase {
    width: 300px;
    height: 300px;

    in-out property <bool> popup-created;
    in-out property <int> click-count;
    in-out property <int> popup-clicked;
    out property <length> last-underneath-mouse-x: ta.mouse-x;
    out property <length> last-underneath-mouse-y: ta.mouse-y;

    context-menu := PopupWindow {
        x: self.popup-center;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;

        property <length> popup-center: 10px;

        Rectangle {
            border-width: 2px;
            border-color: Palette.alternate-background;
        }

        Text {
            text: "I'm a context menu.";
        }
        init => {
            root.popup-created = true;
        }

        TouchArea {
            width: 7px; x: 0px;
            clicked => {
                root.popup-clicked += 1;
            }
        }
    }

    ta := TouchArea {
        clicked => {
            root.click-count += 1;
        }
        pointer-event(event) => {
            if (event.kind == PointerEventKind.down && event.button == PointerEventButton.right) {
                context-menu.show();
            }
        }
    }
}

}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();

assert_eq!(instance.get_click_count(), 0);
assert_eq!(instance.get_popup_created(), false);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(15.0, 15.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
assert_eq!(instance.get_popup_created(), true);

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });

// Popup is still visible, as it gets the move event instead of the underlying touch area
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(11.0, 11.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 0);
// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1);


Ok(())
}
}
// tests/cases/popups/popupwindow_inherits.slint
mod popups_popupwindow_inherits {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


component MyPopup inherits PopupWindow {
    callback clicked;
    in property <bool> do-close: false;
    width: 20px;
    height: 20px;
    TouchArea {
        clicked => {
            clicked();
            if do-close {
                root.close();
            }
        }
    }
}

component MyPopup2 inherits MyPopup {
    close-policy: no-auto-close;
}

export component TestCase {
    width: 300px;
    height: 300px;

    property<int>p1_clicked;
    property<int>p2_clicked;
    property<int>p3_clicked;

    p1 := MyPopup {
        x: 10px;
        y: 10px;
        clicked => {p1_clicked+=1;}
    }

    p2 := MyPopup2 {
        x: 30px;
        y: 10px;
        clicked => {p2_clicked+=1;}
    }

    p3 := MyPopup2 {
        x: 60px;
        y: 10px;
        do-close: true;
        clicked => {p3_clicked+=1;}
    }

    public function show_popup(p: int) {
        if p == 1 {
            p1.show();
        } else if p == 2 {
            p2.show();
        } else if p == 3 {
            p3.show();
        }
    }
    public function hide_2() {
        p2.close();
    }

    out property <string> value: @tr("p1={} p2={} p3={}", p1_clicked, p2_clicked, p3_clicked);

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 15., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 65., 15.);
assert_eq!(instance.get_value(), "p1=0 p2=0 p3=0");

instance.invoke_show_popup(1);
slint_testing::send_mouse_click(&instance, 15., 15.);

slint_testing::send_mouse_click(&instance, 15., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 65., 15.);
assert_eq!(instance.get_value(), "p1=1 p2=0 p3=0");


instance.invoke_show_popup(2);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 15., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 65., 15.);
assert_eq!(instance.get_value(), "p1=1 p2=3 p3=0");

instance.invoke_hide_2();
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
assert_eq!(instance.get_value(), "p1=1 p2=3 p3=0");

instance.invoke_show_popup(3);
slint_testing::send_mouse_click(&instance, 65., 15.);
slint_testing::send_mouse_click(&instance, 65., 15.);
slint_testing::send_mouse_click(&instance, 15., 15.);
slint_testing::send_mouse_click(&instance, 35., 15.);
slint_testing::send_mouse_click(&instance, 65., 15.);
assert_eq!(instance.get_value(), "p1=1 p2=3 p3=1");

Ok(())
}
}
// tests/cases/popups/popupwindow_nested_close-on-click.slint
mod popups_popupwindow_nested_close_on_click {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// https://github.com/slint-ui/slint/issues/7322
// A PopupWindow with the default close-on-click policy should close when clicked, even if the click open a nested popup

export component TestCase {
    width: 300px;
    height: 300px;

    in-out property <int> popup1-clicked;
    in-out property <int> popup2-clicked;
    in-out property <int> root-clicked;

    popup1 := PopupWindow {
        Rectangle {
            background: yellow;
        }

        x: 10px;
        y: 10px;
        height: 50px;
        width: 50px;

        TouchArea {
            clicked => {
                popup1-clicked += 1;
                popup2.show();
            }
        }
    }

    popup2 := PopupWindow {
        Rectangle {
            background: red;
        }

        x: 40px;
        y: 40px;
        height: 50px;
        width: 50px;

        TouchArea {
            clicked => {
                popup2-clicked += 1;
            }
        }
    }

    TouchArea {
        clicked => {
            root-clicked += 1;
            popup1.show();
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();

let instance = TestCase::new().unwrap();


slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_root_clicked(), 1);
assert_eq!(instance.get_popup1_clicked(), 0);
assert_eq!(instance.get_popup2_clicked(), 0);

// popup1 is open

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_root_clicked(), 1);
assert_eq!(instance.get_popup1_clicked(), 1);
assert_eq!(instance.get_popup2_clicked(), 0);

// popup2 is open, popup1 is closed

slint_testing::send_mouse_click(&instance, 45., 45.);
assert_eq!(instance.get_root_clicked(), 1);
assert_eq!(instance.get_popup1_clicked(), 1);
assert_eq!(instance.get_popup2_clicked(), 1);

// all popup closed

slint_testing::send_mouse_click(&instance, 45., 45.);
assert_eq!(instance.get_root_clicked(), 2);
assert_eq!(instance.get_popup1_clicked(), 1);
assert_eq!(instance.get_popup2_clicked(), 1);

// popup1 is open
// click where popup2 will be

slint_testing::send_mouse_click(&instance, 45., 45.);
assert_eq!(instance.get_root_clicked(), 2);
assert_eq!(instance.get_popup1_clicked(), 2);
assert_eq!(instance.get_popup2_clicked(), 1);

// popup2 is open, popup1 is closed

slint_testing::send_mouse_click(&instance, 45., 45.);
assert_eq!(instance.get_root_clicked(), 2);
assert_eq!(instance.get_popup1_clicked(), 2);
assert_eq!(instance.get_popup2_clicked(), 2);

// all popup closed

slint_testing::send_mouse_click(&instance, 45., 45.);
assert_eq!(instance.get_root_clicked(), 3);
assert_eq!(instance.get_popup1_clicked(), 2);
assert_eq!(instance.get_popup2_clicked(), 2);


Ok(())
}
}
// tests/cases/popups/popupwindow_size_fixed_width.slint
mod popups_popupwindow_size_fixed_width {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A popup with a fixed width but a flexible height. The fixed width must be dissociated from the
// live window geometry, like for a fixed top-level window (see layout/window_fixed.slint): reading
// the popup width returns the fixed value even after the window geometry width is changed. This
// exercises the width branch of the popup layout adjustment, which is only reached when the width
// (and not the height) is fixed.

export global Properties {
    in-out property <length> popup-width: -1px;
    in-out property <bool> do-resize: false;
}

export component TestCase {
    callback show_popup();
    show_popup => {
        popup.show();
    }

    width: 600px;
    height: 400px;

    popup := PopupWindow {
        width: 100px;
        min-height: 80px;
        close-policy: PopupClosePolicy.no-auto-close;

        changed width => {
            Properties.popup-width = self.width;
        }
        init => {
            Properties.popup-width = self.width;
        }

        // Imperatively change the window geometry width from inside the popup, mimicking a resize.
        resize_area := Rectangle {
            property <bool> trigger: Properties.do-resize;
            changed trigger => {
                if self.trigger {
                    popup.width = 200px;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;

let instance = TestCase::new().unwrap();
instance.invoke_show_popup();
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 100.);

instance.global::<Properties<'_>>().set_do_resize(true);
slint_testing::mock_elapsed_time(100);

// The fixed width is dissociated from the window geometry, so reading the width still returns 100.
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 100.);

Ok(())
}
}
// tests/cases/popups/tooltip_inside_toucharea.slint
mod popups_tooltip_inside_toucharea {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A `Tooltip` nested directly inside a `TouchArea` keeps the TouchArea receiving
// hover and shows the tooltip after the delay. The TouchArea sits at a non-zero offset under
// two containers, exercising cumulative geometry translation through the routing
// path on both enter and leave.

export component TestCase {
    width: 300px;
    height: 200px;

    in-out property <int> init-count;
    in-out property <int> move-count;
    out property <bool> touch-hover <=> ta.has-hover;

    Rectangle {
        x: 20px;
        y: 30px;
        width: 240px;
        height: 140px;

        Rectangle {
            x: 15px;
            y: 25px;
            width: 200px;
            height: 90px;

            ta := TouchArea {
                x: 10px;
                y: 5px;
                width: 150px;
                height: 60px;
                pointer-event(event) => {
                    if (event.kind == PointerEventKind.move) {
                        root.move-count += 1;
                    }
                }

                Tooltip {
                    Rectangle {
                        init => { root.init-count += 1; }
                    }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
assert!(!instance.get_touch_hover());
assert_eq!(instance.get_init_count(), 0);
assert_eq!(instance.get_move_count(), 0);

// TouchArea absolute geometry: x = 20 + 15 + 10 = 45, y = 30 + 25 + 5 = 60,
// w = 150, h = 60 — spans (45,60) to (195,120). Pointer dispatch is in window
// coords; the routing has to translate through both Rectangles before TouchArea
// hit-tests.

// Inside the TouchArea: hover flips on, pointer-event(move) fires.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(50.0, 70.0),
});
assert!(instance.get_touch_hover());
assert_eq!(instance.get_move_count(), 1);
assert_eq!(instance.get_init_count(), 0);

// After the delay, the tooltip popup is shown and init fires.
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_init_count(), 1);

// (40, 80) is inside both Rectangles but outside the TouchArea — exercises the
// cumulative-translation Exit path: the outer Rectangle still contains the pointer,
// the inner Rectangle still contains it, but the TouchArea (in inner-local coords
// (10..160, 5..65)) no longer does.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(40.0, 80.0),
});
assert!(!instance.get_touch_hover());

// Re-enter the TouchArea from inside the same parent Rectangle. The routing
// goes through the two ancestor Rectangles again before reaching the TouchArea.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(60.0, 80.0),
});
assert!(instance.get_touch_hover());
assert_eq!(instance.get_move_count(), 2);

// (250, 100) is inside the outer Rectangle but outside the inner one — the
// cumulative-translation walk drops both the inner Rectangle and the TouchArea.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(250.0, 100.0),
});
assert!(!instance.get_touch_hover());

// Fully outside the test area — clears everything.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(280.0, 190.0),
});
assert!(!instance.get_touch_hover());

Ok(())
}
}
