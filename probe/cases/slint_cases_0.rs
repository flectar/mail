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
// tests/cases/accessibility/delegate_focus_virtualized.slint
mod accessibility_delegate_focus_virtualized {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore descendents
//ignore: cpp-live-preview

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 200px;
    height: 100px;
    in-out property <int> focus-index: 52;

    ListView {
        accessible-label: "virtualized list";
        accessible-delegate-focus: root.focus-index;
        content-y: -1040px;

        for _[index] in 100: Rectangle {
            height: 20px;
            accessible-role: list-item;
            accessible-label: "item " + index;
            accessible-item-index: index;
        }
    }

    Rectangle {
        accessible-role: list;
        accessible-label: "positional list";
        accessible-delegate-focus: 1;

        Rectangle { accessible-role: list-item; }
        Rectangle { accessible-role: list-item; }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::ComponentHandle;
use i_slint_core::accessibility::{
    AccessibleStringProperty, accessible_descendents, accessible_focus_delegate_position,
};
use i_slint_core::items::ItemRc;
use i_slint_core::window::WindowInner;

let instance = TestCase::new().unwrap();
instance.show().unwrap();
slint_testing::send_mouse_click(&instance, 1., 1.);

let root = ItemRc::new_root(WindowInner::from_pub(instance.window()).component());
let list = accessible_descendents(&root)
    .find(|item| {
        item.accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| label == "virtualized list")
    })
    .expect("accessible list");
let materialized_indices = accessible_descendents(&list)
    .filter_map(|item| {
        item.accessible_string_property(AccessibleStringProperty::ItemIndex)
            .and_then(|index| index.parse::<usize>().ok())
    })
    .collect::<Vec<_>>();

assert!(materialized_indices.len() < 100);
assert!(!materialized_indices.contains(&0));
let delegate_position = accessible_focus_delegate_position(&list).expect("focus delegate");
let delegate = accessible_descendents(&list).nth(delegate_position).expect("delegate item");
assert_eq!(
    delegate.accessible_string_property(AccessibleStringProperty::ItemIndex).as_deref(),
    Some("52")
);

instance.set_focus_index(0);
// Position zero is materialized, but logical item zero is not.
assert_eq!(accessible_focus_delegate_position(&list), None);

let legacy = accessible_descendents(&root)
    .find(|item| {
        item.accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| label == "positional list")
    })
    .expect("positional list");
assert_eq!(accessible_focus_delegate_position(&legacy), Some(1));

Ok(())
}
}
// tests/cases/callbacks/callback_alias.slint
mod callbacks_callback_alias {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component Foo inherits Rectangle {
    pure callback hallo_alias <=> xxx.hallo;
    callback clicked <=> are.clicked;
    xxx := Rectangle {
        pure callback hallo(int) -> int;
        hallo(a) => { return a + 88; }
    }

    are := TouchArea { }
}

export component TestCase inherits Rectangle {

    pure callback foo1_alias <=> foo1.hallo_alias;
    pure callback foo2_alias <=> foo2.hallo_alias;

    callback foo1_clicked <=> foo1.clicked;

    pure callback call_foo2(int) -> int;
    call_foo2(a) => { return foo2.hallo_alias(a); }

    foo1 := Foo {
        hallo_alias(a) => { return a + 22; }
    }

    foo2 := Foo {
        clicked => { debug(42) }
    }

    in-out property <bool> test: foo1_alias(100) == 122 && foo2_alias(100) == 188;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.invoke_foo1_alias(100), 122);
assert_eq!(instance.invoke_foo2_alias(100), 188);
assert_eq!(instance.invoke_call_foo2(100), 188);
instance.on_foo2_alias(|val| val - 20);
assert_eq!(instance.invoke_call_foo2(200), 180);

Ok(())
}
}
// tests/cases/callbacks/init_listview.slint
mod callbacks_init_listview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Verify that the init callback is invoked in the correct order


import { ListView } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 300px;
    height: 300px;
    in-out property <string> result;
    lv := ListView {
        for idx in 30 : Rectangle {
            height: 100px;
            init => { result += "(" + idx + ")"; }
        }
    }
    in-out property scroll <=> lv.content-y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), "(0)(1)(2)");
instance.set_result("".into());
instance.set_scroll(-150.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), "(3)(4)");
instance.set_result("".into());
instance.set_scroll(-1000.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), "(10)(11)(12)");
instance.set_result("".into());
instance.set_scroll(-850.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), "(9)(8)");



Ok(())
}
}
// tests/cases/crashes/issue_983_listview_const_width.slint
mod crashes_issue_983_listview_const_width {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

component FileLine inherits Rectangle {
    in-out property <string> filename;
    HorizontalLayout {
        t_filename := Text {
            text: filename;
        }
    }
}

export struct FileItem  {
    filename: string,
}

component MainWindow inherits Window {
    in-out property <[FileItem]> file-model: [ ];
    height: 500px;
    width: 500px;

    vb := VerticalLayout {
        list-view := ListView {
            for file in file-model:  FileLine {
                filename: file.filename;
            }
        }
    }


}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let ui = MainWindow::new().unwrap();
let file_model = vec![
    FileItem { filename: "one".into() },
    FileItem { filename: "two".into() },
];
let file_model = std::rc::Rc::new(slint::VecModel::from(file_model));
// this should not panic
ui.set_file_model(file_model.into());
slint_testing::send_mouse_click(&ui, 10., 10.);

Ok(())
}
}
// tests/cases/elements/contextmenu_close.slint
mod elements_contextmenu_close {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component Recorder inherits TouchArea {
    in-out property <string> events;
    pointer-event(e) => {
        if e.kind == PointerEventKind.move {
            events += "move(" + self.mouse-x / 1px + "," + self.mouse-y / 1px + ")";
        } else if e.kind == PointerEventKind.down {
            events += "down(" + self.mouse-x / 1px + "," + self.mouse-y / 1px + ")";
        }
    }
    clicked => {
        events += "clicked";
    }
}

export component TestCase inherits Window {
    in-out property <string> result;
    width: 700px;
    height: 700px;
    callback close-menu();
    close-menu => { area.close(); }
    TouchArea {
        clicked => { result += "Background"; }
    }
    area := ContextMenuArea {
        Menu {
            MenuItem {
                title: "Entry1";
                activated => { result += "Entry1"; }
            }
        }
    }

    // #14368: the items outside an open context menu get no pointer events,
    // also when the area has an offset parent.
    out property <string> nested-events: nested.events;
    out property <bool> nested-has-hover: nested.has-hover;
    Rectangle {
        x: 400px;
        y: 350px;
        width: 250px;
        height: 200px;
        Rectangle {
            x: 30px;
            y: 20px;
            width: 200px;
            height: 160px;
            nested := Recorder { }
            ContextMenuArea {
                Menu {
                    MenuItem { title: "Item"; }
                }
            }
        }
    }

    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();
let click = |x, y, button| {
    let position = LogicalPosition::new(x, y);
    instance.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    instance.window().dispatch_event(WindowEvent::PointerReleased { position, button });
};

// open the menu, then press on the entry
click(15.0, 15.0, PointerEventButton::Right);
click(25.0, 25.0, PointerEventButton::Left);
assert_eq!(instance.get_result(), "Entry1");

// open the menu and close it, then press where the entry was
click(15.0, 15.0, PointerEventButton::Right);
instance.invoke_close_menu();
click(25.0, 25.0, PointerEventButton::Left);
assert_eq!(instance.get_result(), "Entry1Background");

// a click outside the menu closes it without reaching the items under it
click(15.0, 15.0, PointerEventButton::Right);
click(300.0, 300.0, PointerEventButton::Left);
assert_eq!(instance.get_result(), "Entry1Background");
click(300.0, 300.0, PointerEventButton::Left);
assert_eq!(instance.get_result(), "Entry1BackgroundBackground");

let move_to = |x, y| {
    instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
};
move_to(440.0, 380.0);
click(440.0, 380.0, PointerEventButton::Right);
// outside the menu, but over the nested TouchArea
move_to(600.0, 500.0);
assert_eq!(instance.get_nested_events(), "move(10,10)");
assert!(!instance.get_nested_has_hover());
click(600.0, 500.0, PointerEventButton::Left);
assert_eq!(instance.get_nested_events(), "move(10,10)");
assert!(!instance.get_nested_has_hover());
move_to(601.0, 501.0);
assert!(instance.get_nested_has_hover());
assert_eq!(instance.get_nested_events(), "move(10,10)move(171,131)");

// Escape closes the menu without a press
click(440.0, 380.0, PointerEventButton::Right);
move_to(600.0, 500.0);
assert!(!instance.get_nested_has_hover());
slint_testing::send_keyboard_string_sequence(&instance, &slint::SharedString::from(slint::platform::Key::Escape));
move_to(601.0, 501.0);
assert!(instance.get_nested_has_hover());
assert_eq!(instance.get_nested_events(), "move(10,10)move(171,131)move(171,131)");

Ok(())
}
}
// tests/cases/elements/flickable3.slint
mod elements_flickable3 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component TestCase inherits Window {
  width: 500phx;
  height: 500phx;

  f1 := Flickable {
    x: 0phx;
    width: 250phx;
    content-height: 800phx;

    t1 := TouchArea {
      height: 50phx;
      y: 0px;
      Rectangle { background: parent.has-hover ? red: blue; }
    }
    t1sec := TouchArea {
      height: 10phx;
      y: 50px;
      Rectangle { background: parent.has-hover ? red: blue; }
    }
  }

  // Flickable side by side to the first one
  Flickable {
    x: 250phx;
    width: 250phx;
    content-width: 800phx;
    y: 0;
    height: 300phx;

    t2 := TouchArea {
      x:0;
      width: 50phx;
      Rectangle { background: parent.has-hover ? green: yellow; }
      pointer-event(event) => {
        if event.kind == PointerEventKind.cancel {
            pointer-events += "C";
        } else if event.kind == PointerEventKind.down {
            pointer-events += "D(" + self.mouse-y/1px + ")";
        } else if event.kind == PointerEventKind.up {
            pointer-events += "U(" + self.mouse-y/1px + ")";
        } else if event.kind == PointerEventKind.move {
            pointer-events += "M(" + self.mouse-y/1px + ")";
        }
        }
    }
  }

  out property<bool> t1-has-hover: t1.has-hover;
  out property<bool> t1sec-has-hover: t1sec.has-hover;
  out property<bool> t2-has-hover: t2.has-hover;
  out property <string> pointer-events;

  in-out property f1_pos <=> f1.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();

// Center of T1
const LOCATION_T1: LogicalPosition = LogicalPosition::new(25.0, 25.0);
// Center of T2
const LOCATION_T2: LogicalPosition = LogicalPosition::new(275.0, 25.0);

// Test that mouse exit events are dispatched while scrolling
use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};
let instance = TestCase::new().unwrap();
// Vertical
assert_eq!(instance.get_t1_has_hover(), false);
assert_eq!(instance.get_t1sec_has_hover(), false);
assert_eq!(instance.get_t2_has_hover(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LOCATION_T1 });
assert_eq!(instance.get_t1_has_hover(), true);
assert_eq!(instance.get_t1sec_has_hover(), false);
assert_eq!(instance.get_t2_has_hover(), false);
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LOCATION_T1, delta_x: 0.0, delta_y: -30.0 });
assert_eq!(instance.get_t1_has_hover(), false);
assert_eq!(instance.get_t1sec_has_hover(), true, "Scrolled vertically so now t1 is active (25 + 30 = 55) (center of t1sec)");
assert_eq!(instance.get_t2_has_hover(), false);
assert_eq!(instance.get_f1_pos(), -30.0);

instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LOCATION_T1, delta_x: 0.0, delta_y: -30.0 });
assert_eq!(instance.get_t1_has_hover(), false);
assert_eq!(instance.get_t1sec_has_hover(), false);
assert_eq!(instance.get_t2_has_hover(), false);
assert_eq!(instance.get_f1_pos(), -60.0);


// Horizontal
assert_eq!(instance.get_t2_has_hover(), false);
assert_eq!(instance.get_t1_has_hover(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LOCATION_T2 });
assert_eq!(instance.get_t2_has_hover(), true);
assert_eq!(instance.get_t1_has_hover(), false);
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LOCATION_T2, delta_x: -30.0, delta_y: 0.0 });
assert_eq!(instance.get_t2_has_hover(), false);
assert_eq!(instance.get_t1_has_hover(), false);




// Test that it's not flicking when the mouse is released
assert_eq!(instance.get_f1_pos(), -60.0);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 125.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(100);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 125.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_f1_pos(), -60.0);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(30.0, 25.0) });
assert_eq!(instance.get_f1_pos(), -60.0);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test pointer event of the inner touch area
use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};
let instance = TestCase::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(255.0, 25.0) });
assert_eq!(instance.get_t2_has_hover(), true);
assert_eq!(instance.get_pointer_events(), "M(25)");
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(255.0, 28.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_t2_has_hover(), true);
assert_eq!(instance.get_pointer_events(), "M(25)D(28)");
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(255.0, 30.0) });
assert_eq!(instance.get_pointer_events(), "M(25)D(28)M(30)");
slint_testing::mock_elapsed_time(200);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(255.0, 350.0) });
assert_eq!(instance.get_pointer_events(), "M(25)D(28)M(30)M(350)");
slint_testing::mock_elapsed_time(100);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(255.0, 380.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_pointer_events(), "M(25)D(28)M(30)M(350)U(380)");


Ok(())
}
}
// tests/cases/elements/flickable_click_passthrough_nested.slint
mod elements_flickable_click_passthrough_nested {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// #13118
export component TestCaseNestedAncestor inherits Window {
    width: 200px;
    height: 100px;

    Rectangle {
        x: 60px;
        y: 0px;
        width: 100px;
        height: 100px;

        flick := Flickable {
            width: 100px;
            height: 100px;
            content-width: 150px;
            content-height: 100px;

            ta := TouchArea {
                x: 0px;
                y: 0px;
                width: 50px;
                height: 100px;
            }
        }
    }

    out property <bool> ta-pressed: ta.pressed;
}

export component TestCaseNestedDelayingChild inherits Window {
    width: 100px;
    height: 100px;

    outer := Flickable {
        width: 100px;
        height: 100px;
        content-width: 100px;
        content-height: 200px;

        ta := TouchArea {
            width: 100px;
            height: 100px;
            clicked => { root.counter += 1; }
        }
        inner := Flickable {
            width: 100px;
            height: 100px;
            content-width: 200px;
            content-height: 100px;
        }
    }

    out property <int> counter: 0;
    out property <length> inner-content-x: inner.content-x;
    out property <bool> ta-pressed: ta.pressed;
}

component NestedEmptyFlickables inherits Flickable {
    width: 100px;
    height: 100px;
    content-width: 200px;
    content-height: 100px;

    Flickable {
        width: 100px;
        height: 100px;
        content-width: 100px;
        content-height: 200px;
    }
}

export component TestCaseNestedEmptyChild inherits Window {
    width: 200px;
    height: 100px;

    TouchArea {
        x: 0;
        width: 100px;
        clicked => { root.counter += 1; }

        NestedEmptyFlickables { }
    }

    TouchArea {
        x: 100px;
        width: 100px;
        clicked => { root.sibling-counter += 1; }
    }
    NestedEmptyFlickables {
        x: 100px;
    }

    out property <int> counter: 0;
    out property <int> sibling-counter: 0;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseNestedAncestor::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(75.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_ta_pressed(), false);

slint_testing::mock_elapsed_time(150);
assert_eq!(instance.get_ta_pressed(), true);

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(75.0, 50.0), button: PointerEventButton::Left });

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseNestedDelayingChild::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
assert_eq!(instance.get_ta_pressed(), false);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(30.0, 50.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(10.0, 50.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(10.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_inner_content_x(), -40.);
assert_eq!(instance.get_counter(), 0);

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseNestedEmptyChild::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(150.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(150.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_sibling_counter(), 0);

Ok(())
}
}
// tests/cases/elements/flickable_deprecated_viewport.slint
mod elements_flickable_deprecated_viewport {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Verify that the deprecated viewport-* property aliases of the Flickable and the
// ScrollView still work and stay in sync with the content-* properties they alias.

import { ListView, ScrollView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300phx;
    height: 300phx;

    f := Flickable {
        viewport-width: 1000phx;
        viewport-height: 1200phx;
        Rectangle { }
    }

    sv := ScrollView {
        viewport-width: 800phx;
        viewport-height: 900phx;
    }

    // setting the size through the deprecated name must also keep the ListView
    // layouting code from overwriting it
    lv := ListView {
        viewport-width: 5000phx;
        for _ in [1, 2, 3]: Rectangle { height: 100phx; }
    }

    // old name in, new name out and vice versa
    out property <length> flickable-content-width: f.content-width;
    out property <length> flickable-content-height: f.content-height;
    in-out property <length> flickable-viewport-x <=> f.viewport-x;
    out property <length> flickable-content-x: f.content-x;

    out property <length> scrollview-content-width: sv.content-width;
    out property <length> scrollview-content-height: sv.content-height;
    in-out property <length> scrollview-viewport-y <=> sv.viewport-y;
    out property <length> scrollview-content-y: sv.content-y;

    out property <length> listview-content-width: lv.content-width;

    public function scroll-to(x: length, y: length) {
        f.viewport-x = -x;
        sv.viewport-y = -y;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
// the deprecated viewport-* names alias the content-* properties
assert_eq!(instance.get_flickable_content_width(), 1000.);
assert_eq!(instance.get_flickable_content_height(), 1200.);
assert_eq!(instance.get_scrollview_content_width(), 800.);
assert_eq!(instance.get_scrollview_content_height(), 900.);
assert_eq!(instance.get_listview_content_width(), 5000.);

// writing through the old names is reflected in the new ones
instance.invoke_scroll_to(50., 60.);
assert_eq!(instance.get_flickable_content_x(), -50.);
assert_eq!(instance.get_scrollview_content_y(), -60.);

// and writing through an alias of the old name as well
instance.set_flickable_viewport_x(-70.);
assert_eq!(instance.get_flickable_content_x(), -70.);
instance.set_scrollview_viewport_y(-80.);
assert_eq!(instance.get_scrollview_content_y(), -80.);

Ok(())
}
}
// tests/cases/elements/flickable_in_flickable_with_toucharea.slint
mod elements_flickable_in_flickable_with_toucharea {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// The same two Flickables with an interactive element in the inner one
export component TestCaseTouchArea inherits Window {
    width: 500px;
    height: 500px;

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

            touch-area := TouchArea {
                x: 100px;
                y: 100px;
                width: 200px;
                height: 50px;
                clicked => {
                    root.clicked += 1;
                }
            }
        }
    }

    in-out property<int> clicked;
    out property<bool> touch_area_has_hover: touch-area.has-hover;
    out property<length> inner_x: - inner.content-x;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Dragging the inner Flickable and releasing it must leave its children reachable
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
// Empty content of the inner Flickable
const EMPTY: LogicalPosition = LogicalPosition::new(400., 300.);
// Inside the TouchArea, before and after the inner Flickable is scrolled by 50px
const TOUCH_AREA: LogicalPosition = LogicalPosition::new(150., 135.);
let instance = TestCaseTouchArea::new().unwrap();
let window = instance.window();

window.dispatch_event(WindowEvent::PointerMoved { position: EMPTY });
window.dispatch_event(WindowEvent::PointerPressed { position: EMPTY, button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(120); // The outer Flickable delays the press for 100ms
for step in 1..=5 {
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(EMPTY.x - 10. * step as f32, EMPTY.y) });
    slint_testing::mock_elapsed_time(16);
}
assert!(instance.get_inner_x() > 0., "The drag scrolls the inner Flickable: {}", instance.get_inner_x());
slint_testing::mock_elapsed_time(1000); // No fling after the release
window.dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(EMPTY.x - 50., EMPTY.y), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(300);

window.dispatch_event(WindowEvent::PointerMoved { position: TOUCH_AREA });
assert!(instance.get_touch_area_has_hover(), "The TouchArea gets hover events after the drag");
window.dispatch_event(WindowEvent::PointerPressed { position: TOUCH_AREA, button: PointerEventButton::Left });
window.dispatch_event(WindowEvent::PointerReleased { position: TOUCH_AREA, button: PointerEventButton::Left });
assert_eq!(instance.get_clicked(), 1, "The TouchArea is clickable after the drag");

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// A tap (press and release without a move) on empty content of the inner Flickable
// must not leave it swallowing the events of its children
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
// Empty content of the inner Flickable
const EMPTY: LogicalPosition = LogicalPosition::new(400., 300.);
// Inside the TouchArea
const TOUCH_AREA: LogicalPosition = LogicalPosition::new(150., 135.);

// The outer Flickable forwards the press to the inner one on the release or after 100ms,
// whichever comes first
for hold in [20, 150] {
    let instance = TestCaseTouchArea::new().unwrap();
    let window = instance.window();
    let tap = |position: LogicalPosition| {
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        slint_testing::mock_elapsed_time(hold);
        window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        slint_testing::mock_elapsed_time(300);
    };

    tap(TOUCH_AREA);
    assert_eq!(instance.get_clicked(), 1, "The TouchArea is clickable (press held for {hold}ms)");

    tap(EMPTY);
    assert_eq!(instance.get_clicked(), 1);

    window.dispatch_event(WindowEvent::PointerMoved { position: TOUCH_AREA });
    assert!(instance.get_touch_area_has_hover(), "The TouchArea gets hover events after a tap on empty content (press held for {hold}ms)");
    tap(TOUCH_AREA);
    assert_eq!(instance.get_clicked(), 2, "The TouchArea is clickable after a tap on empty content (press held for {hold}ms)");
}

Ok(())
}
}
// tests/cases/elements/flickable_scroll_to_from_flicked.slint
mod elements_flickable_scroll_to_from_flicked {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    in property <ScrollBehavior> snap-behavior: ScrollBehavior.instant;
    out property <int> flicked-count;

    f := Flickable {
        content_width: 500phx;
        content_height: 2000phx;
        flicked => {
            flicked-count += 1;
            self.scroll-to({ x: 0, y: 300px }, snap-behavior);
        }
    }

    out property <length> offset_x: -f.content_x;
    out property <length> offset_y: -f.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Wheel
use slint::{platform::WindowEvent, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(250.0, 250.0), delta_x: 0.0, delta_y: -50.0 });
assert_eq!(instance.get_flicked_count(), 1);
assert_eq!(instance.get_offset_y(), 300.);
slint_testing::mock_elapsed_time(5000);
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 300.);
assert_eq!(instance.get_flicked_count(), 1);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Mouse wheel, which animates
use slint::platform::WindowEvent;
use slint_testing::{LogicalPoint, BackendMouseEvent, TouchPhase};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
    position: LogicalPoint::new(250., 250.),
    delta_x: 0.,
    delta_y: -50.,
    phase: TouchPhase::Moved,
}));
assert_eq!(instance.get_flicked_count(), 1);
assert_eq!(instance.get_offset_y(), 300.);
slint_testing::mock_elapsed_time(5000);
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 300.);

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Wheel with a smooth snap
use slint::{platform::WindowEvent, LogicalPosition};
use slint::language::ScrollBehavior;
let instance = TestCase::new().unwrap();
instance.set_snap_behavior(ScrollBehavior::Smooth);
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(250.0, 250.0), delta_x: 0.0, delta_y: -50.0 });
assert_eq!(instance.get_flicked_count(), 1);
slint_testing::mock_elapsed_time(5000);
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 300.);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Drag and fling
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 400.0) });
slint_testing::mock_elapsed_time(5000);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(250.0, 400.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 350.0) });
assert_eq!(instance.get_flicked_count(), 1);
assert_eq!(instance.get_offset_y(), 300.);
slint_testing::mock_elapsed_time(10);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 300.0) });
assert_eq!(instance.get_flicked_count(), 2);
assert_eq!(instance.get_offset_y(), 300.);
slint_testing::mock_elapsed_time(10);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 250.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(250.0, 250.0), button: PointerEventButton::Left });
assert_eq!(instance.get_flicked_count(), 4, "the release flings");
slint_testing::mock_elapsed_time(5000);
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 300.);

Ok(())
}
}
// tests/cases/elements/flickable_touch_pan.slint
mod elements_flickable_touch_pan {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Panning with a touch screen or the mouse wheel works even when
// `mouse-drag-pan-enabled` is false, while `interactive: false` disables
// both mouse and touch panning.

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    f := Flickable {
        content-width: 2100phx;
        content-height: 2100phx;
        mouse-drag-pan-enabled: false;

        flicked => {
            root.flicked-count += 1;
        }
    }

    in-out property <bool> interactive <=> f.interactive;
    in-out property <length> content-x <=> f.content-x;
    in-out property <length> content-y <=> f.content-y;
    in-out property <int> flicked-count;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};
const DISTANCE_THRESHOLD: f32 = 8.;
let instance = TestCase::new().unwrap();

// Dragging with the mouse doesn't pan
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(300.0, 100.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 100.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0, 50.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(200.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);
assert_eq!(instance.get_flicked_count(), 0);

// Scrolling with the mouse wheel pans
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(300.0, 100.0), delta_x: -30.0, delta_y: -50.0 });
assert_eq!(instance.get_content_x(), -30.);
assert_eq!(instance.get_content_y(), -50.);
assert_eq!(instance.get_flicked_count(), 1);
instance.set_content_x(0.);
instance.set_content_y(0.);
instance.set_flicked_count(0);

// Dragging with a finger pans
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 7, position: LogicalPoint::new(300.0, 100.0), phase: TouchPhase::Started, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 7, position: LogicalPoint::new(300.0, 100.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 7, position: LogicalPoint::new(200.0, 50.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
assert_eq!(instance.get_content_x(), -100. + DISTANCE_THRESHOLD);
assert_eq!(instance.get_content_y(), -50. + DISTANCE_THRESHOLD);
assert!(instance.get_flicked_count() > 0);
// Release long after the last move so no fling animation starts
slint_testing::mock_elapsed_time(1000);
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 7, position: LogicalPoint::new(200.0, 50.0), phase: TouchPhase::Ended, event_time: None, history: Default::default() }));
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_x(), -100. + DISTANCE_THRESHOLD);
assert_eq!(instance.get_content_y(), -50. + DISTANCE_THRESHOLD);
instance.set_content_x(0.);
instance.set_content_y(0.);
instance.set_flicked_count(0);

// interactive: false disables touch panning too
instance.set_interactive(false);
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 8, position: LogicalPoint::new(300.0, 100.0), phase: TouchPhase::Started, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 8, position: LogicalPoint::new(300.0, 100.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 8, position: LogicalPoint::new(200.0, 50.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 8, position: LogicalPoint::new(200.0, 50.0), phase: TouchPhase::Ended, event_time: None, history: Default::default() }));
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);
assert_eq!(instance.get_flicked_count(), 0);

// ... but wheel scrolling still works
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(300.0, 100.0), delta_x: -30.0, delta_y: -50.0 });
assert_eq!(instance.get_content_x(), -30.);
assert_eq!(instance.get_content_y(), -50.);

Ok(())
}
}
// tests/cases/elements/listview-millions.slint
mod elements_listview_millions {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";
export component TestCase inherits Window {
    preferred-width: 300px;
    preferred-height: 300px;

    in-out property <string> result;
    callback clicked(int);
    in-out property <length> content-y <=> lv.content-y;

    lv := ListView {
        for _[num] in 2130000000: HorizontalLayout {
            if true: Rectangle {
                height: 20px;
                border-width: 1px;
                border-color: red;
                Text { text: num; }
                TouchArea {
                    clicked => { result = "|"+num; root.clicked(num) }
                }
            }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
let clicked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
let clicked2 = clicked.clone();
instance.on_clicked(move |x| clicked2.borrow_mut().push(x) );
slint_testing::send_mouse_click(&instance, 5., 250.);
assert_eq!(clicked.borrow().as_slice(), &[12]);
slint_testing::send_mouse_click(&instance, 5., 263.);
slint_testing::send_mouse_click(&instance, 5., 239.);
assert_eq!(clicked.borrow().as_slice(), &[12, 13, 11]);

instance.set_content_y(-20. * 1000.);
clicked.borrow_mut().clear();
slint_testing::send_mouse_click(&instance, 5., 250.);
assert_eq!(clicked.borrow().as_slice(), &[1012]);
slint_testing::send_mouse_click(&instance, 5., 263.);
slint_testing::send_mouse_click(&instance, 5., 239.);
assert_eq!(clicked.borrow().as_slice(), &[1012, 1013, 1011]);

instance.set_content_y(-20. * 100000.);
clicked.borrow_mut().clear();
slint_testing::send_mouse_click(&instance, 5., 250.);
assert_eq!(clicked.borrow().as_slice(), &[100012]);
slint_testing::send_mouse_click(&instance, 5., 263.);
slint_testing::send_mouse_click(&instance, 5., 239.);
assert_eq!(clicked.borrow().as_slice(), &[100012, 100013, 100011]);

instance.set_content_y(-20. * 10000000.);
clicked.borrow_mut().clear();
slint_testing::send_mouse_click(&instance, 5., 250.);
assert_eq!(clicked.borrow().as_slice(), &[10000012]);
slint_testing::send_mouse_click(&instance, 5., 263.);
slint_testing::send_mouse_click(&instance, 5., 239.);
assert_eq!(clicked.borrow().as_slice(), &[10000012, 10000013, 10000011]);

instance.set_content_y(-20. * 210000000.);
clicked.borrow_mut().clear();
slint_testing::send_mouse_click(&instance, 5., 250.);
assert_eq!(clicked.borrow().as_slice(), &[210000012]);
slint_testing::send_mouse_click(&instance, 5., 263.);
slint_testing::send_mouse_click(&instance, 5., 239.);
assert_eq!(clicked.borrow().as_slice(), &[210000012, 210000013, 210000011]);

// go all the way to the end, it shouldn't crash or loop forever
instance.set_content_y(-20. * (2130000000. - 5.));
slint_testing::send_mouse_click(&instance, 5., 250.);

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_differing_heights.slint
mod elements_listview_ensure_row_visible_differing_heights {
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
    out property <length> clicked-y;

    listview := ListView {
        x: 0;
        y: 0;
        width: 600px;
        height: 600px;

        for i in 1000: Rectangle {
            // Row 700 is taller than the viewport.
            height: (i == 700 ? 1000 : i.mod(10) * 50 + 10) * 1px;
            background: i.mod(2) == 0 ? blue : red;

            TouchArea {
                clicked => {
                    root.clicked-index = i;
                    root.clicked-y = self.mouse-y;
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

const PROBE_INSET: f32 = 2.;
const OUTSIDE_LISTVIEW: LogicalPosition = LogicalPosition::new(300., 620.);
const TALL_ROW: i32 = 700;

let instance = TestCase::new().unwrap();
let window = instance.window();
let viewport = instance.get_visible_height();
let row_height = |row: i32| if row == TALL_ROW { 1000. } else { ((row % 10) * 50 + 10) as f32 };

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
    instance.invoke_ensure_row_visible(row, ScrollBehavior::Instant);
    window.dispatch_event(WindowEvent::PointerMoved { position: OUTSIDE_LISTVIEW });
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

// A row taller than the viewport, below it and without an instance yet, starts at the top edge.
assert!(row_height(TALL_ROW) > viewport);
scroll_to(TALL_ROW);
assert_eq!(row_at(PROBE_INSET), TALL_ROW);
assert_eq!(instance.get_clicked_y(), PROBE_INSET, "row {TALL_ROW} must start at the viewport's top edge");

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_smooth_model_shrink.slint
mod elements_listview_ensure_row_visible_smooth_model_shrink {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A smooth `ensure-row-visible` whose target row gets removed must leave rows in the viewport.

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
    in-out property <int> count: 1000;
    in-out property <int> clicked-index: -1;

    listview := ListView {
        x: 0;
        y: 0;
        width: 600px;
        height: 600px;

        for i in count: Rectangle {
            height: 50px;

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

const ROW_HEIGHT: f32 = 50.;
const FRAME_MS: u64 = 16;
const MAX_SCROLL_DURATION_MS: u64 = 3000;
const PROBE_INSET: f32 = 2.;
const OUTSIDE_LISTVIEW: LogicalPosition = LogicalPosition::new(300., 620.);

let instance = TestCase::new().unwrap();
let window = instance.window();
let viewport = instance.get_visible_height();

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

let reset = || {
    instance.set_count(1000);
    instance.invoke_ensure_row_visible(0, ScrollBehavior::Instant);
    advance_frame_and_layout();
    assert_eq!(instance.get_content_y(), 0.);
};

let assert_filled_after_settling = |count: i32| {
    run_until_settled();
    let content_y = instance.get_content_y();
    let min_content_y = -(count as f32 * ROW_HEIGHT - viewport);
    assert!(
        content_y >= min_content_y && content_y <= 0.,
        "content-y {content_y} must stay within [{min_content_y}, 0] for {count} rows"
    );
    let top = row_at(PROBE_INSET);
    let bottom = row_at(viewport - PROBE_INSET);
    assert!(top >= 0 && bottom >= 0, "the viewport must show rows, found {top} at the top and {bottom} at the bottom");
    assert!(bottom < count, "row {bottom} doesn't exist in a model of {count} rows");
};

// Shrinks while the scroll accelerates.
reset();
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..5 {
    advance_frame_and_layout();
}
instance.set_count(100);
assert_filled_after_settling(100);

// Shrinks right after the jump.
reset();
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..20 {
    advance_frame_and_layout();
}
instance.set_count(20);
assert_filled_after_settling(20);

// Shrinks while the scroll decelerates.
reset();
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
let mut frames = 0;
while instance.get_content_y() > -30000. {
    assert!(frames * FRAME_MS <= MAX_SCROLL_DURATION_MS, "the scroll to row 900 didn't jump");
    advance_frame_and_layout();
    frames += 1;
}
for _ in 0..3 {
    advance_frame_and_layout();
}
instance.set_count(800);
assert_filled_after_settling(800);

// Empties and refills the model during the scroll.
reset();
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..20 {
    advance_frame_and_layout();
}
instance.set_count(0);
for _ in 0..5 {
    advance_frame_and_layout();
}
instance.set_count(1000);
assert_filled_after_settling(1000);

Ok(())
}
}
// tests/cases/elements/listview_interactive_animation_xy_animation.slint
mod elements_listview_interactive_animation_xy_animation {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Testing if the animation is applied to the flickable after mouse release. In this scenario the x and y animations are triggered
// This is the difference to listview_interactive_animation.slint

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
    time: u64, // Time between press and release
) {
    use slint::*;

    let window = component.window();
    let pressed_position = LogicalPosition::new(pressed_x, pressed_y);
    let released_position = LogicalPosition::new(released_x, released_y);
    let button = platform::PointerEventButton::Left;

    const NUM_MOVEMENTS: u64 = 5;
    let diff_x = (released_position.x - pressed_position.x) / NUM_MOVEMENTS as f32;
    let diff_y = (released_position.y - pressed_position.y) / NUM_MOVEMENTS as f32;

    window.dispatch_event(platform::WindowEvent::PointerMoved { position: pressed_position });
    window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button });
    for i in 0..NUM_MOVEMENTS {
        window.dispatch_event(platform::WindowEvent::PointerMoved { position: LogicalPosition::new(pressed_position.x + i as f32 * diff_x, pressed_position.y + i as f32 * diff_y) });
        slint_testing::mock_elapsed_time(time / NUM_MOVEMENTS);
    }
    window.dispatch_event(platform::WindowEvent::PointerReleased { position: released_position, button });
}

let instance = TestCase::new().unwrap();

// Scroll down
let time = 5; // Time between press and release is really short
let x_release = 30.; // Set this to 5. to see even without the fix it is pass
send_mouse_press_and_release(&instance, 5., 130., x_release, 5., time); // Scrolling up. Larger y is display bottom (Diff: 130 - 30 = 100).
// let the animation run for a bit
slint_testing::mock_elapsed_time(10);
// Due to the animation the value must be more than the diff of scrolling
assert!(instance.get_content_y() < -125., "Received: {}, Desired: smaller than {}", instance.get_content_y(), -125);
let content_y = instance.get_content_y();
slint_testing::mock_elapsed_time(100);
assert!(instance.get_content_y() < content_y, "Received: {}, Desired: smaller than {}", instance.get_content_y(), content_y);

Ok(())
}
}
// tests/cases/elements/listview_viewport_size.slint
mod elements_listview_viewport_size {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView  } from "std-widgets.slint";

export component TestCaseFixedViewPort inherits Window  {
    width: 400px;
    height: 540px;

    out property listview-content-height <=> listview.content-height;
    out property listview-content-width <=> listview.content-width;
    out property<length> listview-content-offset_y <=> listview.content_y;

    out property <bool> test: listview.content-width == 30000px && listview.content-height == 1000px;

    public function scroll-to-end() {
        listview.content-y = -30000px;
    }

    listview := ListView {
        content-width: 30000px;
        content-height: 1000px;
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
            height: 100px;
            background: @linear-gradient(90deg, data.bg,data.bg.brighter(0.5));
            HorizontalLayout {
                text_Name := Text {
                    text: data.text;
                    color: data.color;
                    font_size: 20px ;
                    min-width: 1500px;
                }
            }
        }
    }
}

export component TestCaseFlexibleViewPort inherits Window  {
    width: 400px;
    height: 540px;

    out property listview-content-height <=> listview.content-height;
    out property listview-content-width <=> listview.content-width;


    out property <bool> test: listview.content-width == 1500px && listview.content-height == 800px;

    listview := ListView {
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
            height: 100px;
            background: @linear-gradient(90deg, data.bg,data.bg.brighter(0.5));
            HorizontalLayout {
                text_Name := Text {
                    text: data.text;
                    color: data.color;
                    font_size: 20px ;
                    min-width: 1500px;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCaseFixedViewPort::new().unwrap();
assert!(instance.get_test());
assert_eq!(instance.get_listview_content_height(), 1000.);
assert_eq!(instance.get_listview_content_width(), 30000.);

// Test if scrolling to end of listview
instance.invoke_scroll_to_end();
assert_eq!(instance.get_listview_content_offset_y(), -30000.);

let instance = TestCaseFlexibleViewPort::new().unwrap();
assert!(instance.get_test());

assert_eq!(instance.get_listview_content_height(), 800.);
assert_eq!(instance.get_listview_content_width(), 1500.);

Ok(())
}
}
// tests/cases/elements/timer_restart_from_other_component.slint
mod elements_timer_restart_from_other_component {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cspell:ignore tatbt tatbtr tatbtrt tatbtrtct tatbtrtctdt

// `restart()` on a timer declared in a different component than the calling expression (#12602):
// directly from conditional elements one and two levels below,
// directly from a repeated element,
// through a function inlined into the conditional,
// and through a function of a child component inlined into the parent.
// `Inner` is used twice so it stays a real sub-component;
// only i1's timer must be restarted.

component Inner {
    out property <string> result;

    t := Timer {
        interval: 100ms;
        triggered => {
            root.result += "t";
            self.stop();
        }
    }

    public function restart-it() {
        t.restart();
    }
}

export component TestCase inherits Window {
    width: 100px;
    height: 100px;
    out property <string> result;
    in-out property <bool> cond: true;

    t := Timer {
        interval: 100ms;
        triggered => {
            root.result += "t";
            self.stop();
        }
    }

    function resume() {
        result += "r";
        t.restart();
    }

    i1 := Inner { }
    i2 := Inner { }
    out property <string> inner-result: i1.result + "/" + i2.result;

    public function restart-first-inner() {
        i1.restart-it();
    }

    if cond: Rectangle {
        // Direct restart, one level below the timer's component.
        TouchArea {
            x: 0;
            y: 0;
            width: 50px;
            height: 50px;
            clicked => {
                root.result += "a";
                t.restart();
            }
        }

        // Direct restart, two levels below.
        if true: TouchArea {
            x: 50px;
            y: 0;
            width: 50px;
            height: 50px;
            clicked => {
                root.result += "b";
                t.restart();
            }
        }

        // The single call site of `resume`, whose inlined body restarts the timer.
        TouchArea {
            x: 0;
            y: 50px;
            width: 50px;
            height: 50px;
            clicked => {
                root.resume();
            }
        }
    }

    // Direct restart from repeated elements.
    for i in 2: TouchArea {
        x: 50px;
        y: 50px + i * 25px;
        width: 50px;
        height: 25px;
        clicked => {
            root.result += i == 0 ? "c" : "d";
            t.restart();
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "t");
assert_eq!(instance.get_inner_result(), "t/t");
// Direct restart from one level below.
slint_testing::send_mouse_click(&instance, 25., 25.);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tat");
// Direct restart from two levels below.
slint_testing::send_mouse_click(&instance, 75., 25.);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tatbt");
// Through the function inlined into the conditional.
slint_testing::send_mouse_click(&instance, 25., 75.);
assert_eq!(instance.get_result(), "tatbtr");
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tatbtrt");
// Direct restart from each repeated element.
slint_testing::send_mouse_click(&instance, 75., 62.);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tatbtrtct");
slint_testing::send_mouse_click(&instance, 75., 87.);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tatbtrtctdt");
// Through the child component's function inlined into the parent.
instance.invoke_restart_first_inner();
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_inner_result(), "tt/t");

Ok(())
}
}
// tests/cases/focus/event_propagation_2.slint
mod focus_event_propagation_2 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;
    FocusScope {
        key-pressed(event) => {
            r1 += event.text;
            return event.text == "a" ? accept : reject;
        }

        FocusScope {
            key-pressed(event) => {
                r2 += event.text;
                return event.text == "b" ? accept : reject;
            }
            Rectangle {
                FocusScope {
                    key-pressed(event) => {
                        r3 += event.text;
                        return event.text == "c" ? accept : reject;
                    }

                    if (toggle) : FocusScope {
                        key-pressed(event) => {
                            r4 += event.text;
                            return event.text == "d" ? accept : reject;
                        }
                        FocusScope {
                            key-pressed(event) => {
                                r5 += event.text;
                                return event.text == "e" ? accept : reject;
                            }
                            TouchArea {
                                clicked => {
                                    parent.focus();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    in-out property<bool> toggle: true;
    in-out property<string> r1;
    in-out property<string> r2;
    in-out property<string> r3;
    in-out property<string> r4;
    in-out property<string> r5;
}

// cSpell:disable

}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 50., 50.);
slint_testing::send_keyboard_string_sequence(&instance, "__abcdefghij__");
assert_eq!(instance.get_r1(), "__afghij__");
assert_eq!(instance.get_r2(), "__abfghij__");
assert_eq!(instance.get_r3(), "__abcfghij__");
assert_eq!(instance.get_r4(), "__abcdfghij__");
assert_eq!(instance.get_r5(), "__abcdefghij__");

Ok(())
}
}
// tests/cases/focus/focus_policy.slint
mod focus_focus_policy {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button, VerticalBox } from "std-widgets.slint";
export component TestCase inherits Rectangle {
    width: 400phx;
    height: 400phx;

    function reason-str(reason: FocusReason) -> string {
        if reason == FocusReason.tab-navigation {
            return "Tab";
        } else if reason == FocusReason.pointer-click {
            return "Click";
        } else if reason == FocusReason.popup-activation {
            return "Popup";
        } else if reason == FocusReason.window-activation {
            return "Window";
        } else if reason == FocusReason.programmatic {
            return "Programmatic";
        } else {
            return "Unknown";
        }
    }


    VerticalLayout {
        fs1 := FocusScope {
            focus-on-click: true;
            focus-on-tab-navigation: true;
            Rectangle {
                width: 100%;
                height: 100%;
                background: red;
            }

            focus-gained(reason) => { events += "1 In " + reason-str(reason) + "\n"; }
            focus-lost(reason) => { events += "1 Out " + reason-str(reason) + "\n"; }
        }

        // tab only
        fs2 := FocusScope {
            focus-on-click: false;
            Rectangle {
                width: 100%;
                height: 100%;
                background: green;
            }

            focus-gained(reason) => { events += "2 In " + reason-str(reason) + "\n"; }
            focus-lost(reason) => { events += "2 Out " + reason-str(reason) + "\n"; }
        }

        // click only
        fs3 := FocusScope {
            focus-on-tab-navigation: false;
            Rectangle {
                width: 100%;
                height: 100%;
                background: blue;
            }

            focus-changed-event(reason) => {
                if self.has-focus {
                    events += "3 In " + reason-str(reason) + "\n";
                } else {
                    events += "3 Out " + reason-str(reason) + "\n";
                }
            }
        }
    }

    popup := PopupWindow { }

    public function show-popup() {
        popup.show();
    }

    public function focus-fs1() {
        fs1.focus();
    }

    public function focus-fs2() {
        fs2.focus();
    }

    public function focus-fs3() {
        fs3.focus();
    }

    out property <bool> fs1-has-focus: fs1.has-focus;
    out property <bool> fs2-has-focus: fs2.has-focus;
    out property <bool> fs3-has-focus: fs3.has-focus;
    in-out property <string> events;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// initial tab into fs1
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 In Tab\n");
instance.set_events(Default::default());

// tab to fs2
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(!instance.get_fs1_has_focus());
assert!(instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 Out Tab\n2 In Tab\n");
instance.set_events(Default::default());

// skip fs3 and tab back to fs1
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "2 Out Tab\n1 In Tab\n");
instance.set_events(Default::default());

// click to focus fs3
slint_testing::send_mouse_click(&instance, 5., 300.);
assert!(!instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 Out Click\n3 In Click\n");
instance.set_events(Default::default());

// click to focus fs1
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "3 Out Click\n1 In Click\n");
instance.set_events(Default::default());

// click shouldn't focus fs2
slint_testing::send_mouse_click(&instance, 5., 200.);
assert!(instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "");

// opening a popup should still remove focus
instance.invoke_show_popup();
assert!(!instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 Out Popup\n");
instance.set_events(Default::default());

// programmatic focus should still work too
instance.invoke_focus_fs1();
assert!(instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 In Programmatic\n");
instance.set_events(Default::default());
instance.invoke_focus_fs2();
assert!(!instance.get_fs1_has_focus());
assert!(instance.get_fs2_has_focus());
assert!(!instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "1 Out Programmatic\n2 In Programmatic\n");
instance.set_events(Default::default());
instance.invoke_focus_fs3();
assert!(!instance.get_fs1_has_focus());
assert!(!instance.get_fs2_has_focus());
assert!(instance.get_fs3_has_focus());
assert_eq!(instance.get_events(), "2 Out Programmatic\n3 In Programmatic\n");

Ok(())
}
}
// tests/cases/focus/keyboard_focus_repeater_in_layout.slint
mod focus_keyboard_focus_repeater_in_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test keyboard focus with a for-repeater (not a ListView) inside a conditional
// and layout. Verifies that ensure_children_instantiated works correctly when
// repeaters are nested inside layouts and conditionals, including when the
// model is mutated during event handling.

import { VerticalBox } from "std-widgets.slint";

export component TestCase inherits Window {
  width: 500px;
  height: 400px;

  in-out property <[string]> features : [ "f" ];
  in-out property <string> result;

  VerticalBox {
    VerticalBox {
      if true: VerticalLayout {
        for f in features: FocusScope {
          key-pressed(event) => {
              if (event.text == "x") {
                  result += f + ":";
                  return accept;
              }
              if (event.text == "a") {
                  // Mutate the model during event handling to exercise
                  // repeater re-instantiation while processing input.
                  features = ["f", "g"];
                  return accept;
              }
              return reject;
          }
        }
      }
      if false: Rectangle { }
    }
    FocusScope {
      key-pressed(event) => {
          if (event.text == "x") {
              result += "end:";
              return accept;
          }
          return reject;
      }
    }
  }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Tab into the first repeater item and verify focus works.
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "f:");

// Tab to the trailing FocusScope.
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
assert_eq!(instance.get_result(), "f:end:");

// Tab back to the repeater item and grow the model from inside key-pressed.
instance.set_result("".into());
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "a");

// The model now has two items ["f", "g"]. Tab through the full cycle to
// verify all items are reachable after the model change.
instance.set_result("".into());
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "x");
let r = instance.get_result();
assert!(r.contains("f:"), "should reach f, got {r}");
assert!(r.contains("g:"), "should reach g, got {r}");
assert!(r.contains("end:"), "should reach end, got {r}");

Ok(())
}
}
// tests/cases/focus/tab-into-flickable-taller-than-its-clip.slint
mod focus_tab_into_flickable_taller_than_its_clip {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Tab reaches an item inside a Flickable that is taller than the clip around it.
// The item is within the Flickable's rectangle but past the edge of that clip, so scrolling can bring it into view.

export component TestCase inherits Window {
    width: 200px;
    height: 200px;

    out property <int> focused-index: -1;

    Rectangle {
        height: 100px;
        clip: true;

        Flickable {
            y: 0px;
            height: 300px;
            content-height: 1000px;

            // At 0, 60 and 120: all within the Flickable's 300px, the last one past the clip's 100px.
            for index in 3: FocusScope {
                y: index * 60px;
                height: 50px;
                focus-gained(_) => {
                    root.focused-index = index;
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

for i in 0..=2 {
    slint_testing::send_keyboard_string_sequence(&instance, "\t");
    assert_eq!(instance.get_focused_index(), i, "tab to item {i}");
}
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert_eq!(instance.get_focused_index(), 0, "tab wraps to item 0");

Ok(())
}
}
// tests/cases/input/scroll-event.slint
mod input_scroll_event {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component TestCase inherits Window {
    width: 500px;
    height: 500px;
    in-out property<string> result;
    f := Flickable {
        content_width: 2100px;
        content_height: 2100px;
        ta1 := TouchArea {
            x: 20px;
            y: 20px;
            width: 50px;
            height: 50px;
            Rectangle { background: red; }
            scroll-event(e) => {
                result += "ta1{" + e.delta-x/1px + "," + e.delta-y/1px + " at " + self.mouse-x/1px + "," + self.mouse-y/1px + "}";
                accept
            }
        }

        ta2 := TouchArea {
            x: 120px;
            y: 20px;
            width: 50px;
            height: 50px;
            Rectangle { background: green; }
            scroll-event(e) => {
                result += "ta2{" + e.delta-x/1px + "," + e.delta-y/1px + " at " + self.mouse-x/1px + "," + self.mouse-y/1px + "}";
                EventResult.reject
            }
        }
    }


    out property<length> offset_x: -f.content_x;
    out property<length> offset_y: -f.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test wheel events
use slint::{LogicalPosition, platform::WindowEvent };
let instance = TestCase::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(25.0, 30.0), delta_x: -3.0, delta_y: -50.0 });
assert_eq!(instance.get_result(), "ta1{-3,-50 at 5,10}");
assert_eq!(instance.get_offset_y(), 0.0);
assert_eq!(instance.get_offset_x(), 0.0);

instance.set_result("".into());

instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(155.0, 50.0), delta_x: -30.0, delta_y: -50.0 });
assert_eq!(instance.get_result(), "ta2{-30,-50 at 35,30}");
assert_eq!(instance.get_offset_x(), 30.0);
assert_eq!(instance.get_offset_y(), 50.0);

Ok(())
}
}
// tests/cases/issues/flickable_centering.slint
mod issues_flickable_centering {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 800px;
    height: 600px;

    out property <length> inner_x <=> inner.x;
    out property <length> inner_y <=> inner.y;

    Flickable {
        viewport-height: 1000px;
        viewport-width: 1000px;

        inner:= Rectangle {
            // In this case the 100% should not trigger the optimization of skipping the centering.
            width: 100%;
            height: 100%;
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
instance.show().unwrap();

assert_eq!(instance.get_inner_x(), 100.);
assert_eq!(instance.get_inner_y(), 200.);

Ok(())
}
}
// tests/cases/issues/issue_10496_text_cursor_movement.slint
mod issues_issue_10496_text_cursor_movement {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { TextEdit } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 80px;
    height: 32px;
    forward-focus: edit;
    out property content-y <=> edit.content-y;

    public function set-selection-offsets(start: int, end: int) {
        edit.set-selection-offsets(start, end);
    }

    edit := TextEdit {
        text: "Abc\nabc\nabc";
        font-family: "FixedTestFont";
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
instance.show().unwrap();

instance.invoke_set_selection_offsets(11, 11);

slint_testing::send_keyboard_string_sequence(&instance, "a");

let y = instance.get_content_y();

slint_testing::send_keyboard_string_sequence(&instance, "b");

assert_eq!(instance.get_content_y(), y);

Ok(())
}
}
// tests/cases/issues/issue_11127_listview-no-flickable.slint
mod issues_issue_11127_listview_no_flickable {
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

    Rectangle {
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
// tests/cases/issues/issue_1846_visibility_in_for.slint
mod issues_issue_1846_visibility_in_for {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component TestCase inherits Rectangle {
    height: 100phx;
    width: 100phx;
    in-out property <int> clicked;
    in-out property <bool> condition;

    if true : TouchArea {
        visible: condition;
        clicked => { clicked += 1; }
    }

    HorizontalLayout {
        for xx in [10] : TouchArea {
            visible: false;
            clicked => { clicked += xx; }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 37., 27.);
assert_eq!(instance.get_clicked(), 0);

instance.set_condition(true);
slint_testing::send_mouse_click(&instance, 37., 27.);
assert_eq!(instance.get_clicked(), 1);



Ok(())
}
}
// tests/cases/issues/issue_4163_flickable_parent_percent.slint
mod issues_issue_4163_flickable_parent_percent {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

component ShowResult inherits Rectangle {
    width: 50%;
    height: 100%;

    VerticalLayout {
        ListView {
            for file[idx] in [1,2,3]:Rectangle {
                height: 20px;
                // width: parent.width;    // change to this line compiles fine
                width: 100%;  // An error occurred!!!
            }
        }
    }
}
export component TestCase inherits Window {
    width: 300px;
    height: 326px;

    HorizontalLayout {
        width: 100%;
        height: 100%;

        ShowResult {}
    }


    fli := Flickable {
        content-height: 1000px;
        content-width: 2000px;
        rec := Rectangle {
            width: 100%;
            height: parent.height;
        }
    }

    out property <bool> test:
        rec.width == 300px &&
        rec.height == 326px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/issues/member_fun_from_parent.slint
mod issues_member_fun_from_parent {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Make sure that we generate the correct code to call a built-in member function through a parent.

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;

    out property<bool> selection-set;

    input := TextInput {
        text: "Hello World";
        if (true): TouchArea {
            clicked => {
                input.select-all();
                root.selection-set = input.anchor-position-byte-offset == 0 && input.cursor-position-byte-offset == 11;
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_selection_set());
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_selection_set());

Ok(())
}
}
// tests/cases/layout/flickable_inherited_layout.slint
mod layout_flickable_inherited_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © Klarälvdalens Datakonsult AB, a KDAB Group company, info@kdab.com, author David Faure <david.faure@kdab.com>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// #13592

component MyBox inherits VerticalLayout {
    Rectangle {
        min-width: 231px;
        min-height: 40px;
    }

    Rectangle {
        min-width: 100px;
        min-height: 24px;
    }
}

component MyDerivedBox inherits MyBox { }

export component TestCase inherits Window {
    width: 100px;
    height: 50px;

    out property <length> via-component: a.preferred-width;
    out property <length> via-derived: d.preferred-width;
    out property <length> via-inline: b.preferred-width;
    out property <length> via-repeated: r.preferred-width;
    out property <length> content-width: fa.content-width;
    out property <length> content-height: fa.content-height;
    out property <length> derived-content-height: fd.content-height;
    out property <length> repeated-content-height: fr.content-height;

    a := Rectangle {
        fa := Flickable {
            MyBox { }
        }
    }

    d := Rectangle {
        fd := Flickable {
            MyDerivedBox { }
        }
    }

    b := Rectangle {
        Flickable {
            VerticalLayout {
                Rectangle {
                    min-width: 231px;
                    min-height: 64px;
                }
            }
        }
    }

    r := Rectangle {
        fr := Flickable {
            for x in 1: MyBox { }
        }
    }

    out property <bool> test: via-component == 231px && via-derived == 231px && via-inline == 231px && via-repeated == 231px && content-width == 231px && content-height == 64px && derived-content-height == 64px && repeated-content-height == 64px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_via_component(), 231.);
assert_eq!(instance.get_via_derived(), 231.);
assert_eq!(instance.get_via_inline(), 231.);
assert_eq!(instance.get_via_repeated(), 231.);
assert_eq!(instance.get_content_width(), 231.);
assert_eq!(instance.get_content_height(), 64.);
assert_eq!(instance.get_derived_content_height(), 64.);
assert_eq!(instance.get_repeated_content_height(), 64.);
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/layout/issue_407_for_layout_in_flickable.slint
mod layout_issue_407_for_layout_in_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    preferred-width: 640px;
    preferred-height: 480px;

    f := Flickable {
        for blah in 1: HorizontalLayout {
            Rectangle { height: 55px; }
        }
    }

    // A second Flickable with `height` pinned below the content's natural size, so
    // `content-height`'s `max(self.height, child.min-height)` fold actually reflects
    // the child instead of saturating at the first Flickable's (parent-filling)
    // height -- fixing `height` explicitly disables that same fold's forwarding of
    // `preferred-height`, so this needs its own element from `f` above.
    fc := Flickable {
        height: 10px;
        for blah in 1: HorizontalLayout {
            Rectangle { height: 55px; }
        }
    }

    // An empty repeater merges to a zero `preferred`, and the fold takes the
    // smallest: it must not drag the Flickable down to nothing. `height` is
    // deliberately not set here -- pinning it disables the very fold under test.
    fe := Flickable {
        HorizontalLayout { Rectangle { height: 15px; } }
        for blah in 0: HorizontalLayout { Rectangle { height: 999px; } }
    }
    fe-ref := Flickable {
        HorizontalLayout { Rectangle { height: 15px; } }
    }

    // Same, for a condition that is false rather than an empty model.
    fi := Flickable {
        HorizontalLayout { Rectangle { height: 15px; } }
        if false: HorizontalLayout { Rectangle { height: 999px; } }
    }

    // Differing per-row constraints: the merge must pick up the largest row.
    fr := Flickable {
        height: 10px;
        for h in [10, 30, 20]: HorizontalLayout {
            Rectangle { height: h * 1px; }
        }
    }

    // The horizontal axis, which reverses the orientation the merge is computed
    // at: a repeated column contributes its width.
    fw := Flickable {
        width: 10px;
        for w in [10, 40, 20]: VerticalLayout {
            Rectangle { width: w * 1px; }
        }
    }

    // An explicit constraint on the repeated body's own root applies too, not
    // just what its children merge into it (covers `root_constraints`).
    fk := Flickable {
        height: 10px;
        for blah in 1: HorizontalLayout {
            min-height: 100px;
            Rectangle { height: 10px; }
        }
    }

    // A body that sets its own `height` still says how far the Flickable scrolls:
    // the body keeps that size, unlike a cell whose size a layout assigns
    // (see `MergedFixedSize`).
    fs := Flickable {
        height: 10px;
        for blah in 1: HorizontalLayout {
            height: 50px;
            Rectangle { }
        }
    }

    out property <bool> test: t-f-pref && t-f-content && t-empty && t-if-false
        && t-rows && t-width && t-constrained && t-self-sized;
    out property <bool> t-f-pref: f.preferred-height == 55px;
    out property <bool> t-f-content: fc.content-height == 55px;
    out property <bool> t-empty: fe.preferred-height == fe-ref.preferred-height;
    out property <bool> t-if-false: fi.preferred-height == fe-ref.preferred-height;
    out property <bool> t-rows: fr.content-height == 30px;
    out property <bool> t-width: fw.content-width == 40px;
    out property <bool> t-constrained: fk.content-height == 100px;
    out property <bool> t-self-sized: fs.content-height == 50px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/models/delete_from_clicked.slint
mod models_delete_from_clicked {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// C++ live preview: interpreted models don't write back
//ignore: cpp-live-preview

export global Glob {
    in-out property <[string]> model: ["Hello", "World"];
    in-out property <bool> condition: true;
    callback clicked(string);
    clicked => {
        model = ["oops"];
    }
    in-out property <string> value;
    in-out property <string> value_after: "XXXXX";
    in-out property <string> callback_result: "XXXXX";
}

component Button {
    callback clicked();
    in property <string> text;
    in property enabled <=> fs.enabled;

    HorizontalLayout {
        fs := FocusScope {
            width: 1px;
            height: 3%;
            key-pressed(k) => {
                if k.text == " " {
                    clicked();
                    return accept;
                }
                return reject;
            }
        }
        Rectangle {}
    }
    Rectangle {
        background: yellow;
        Text { text: text; }
        TouchArea {
            clicked => {clicked();}
            enabled: root.enabled;
        }
    }
}


export component TestCase inherits Window {
    width: 300px;
    height: 300px;
    in property <bool> some-variable: true;
    VerticalLayout {
        for string in Glob.model: Rectangle {
            // The repeated Button constrains its row, so without a fixed height the rows
            // shrink to the font-dependent text height and the clicks below miss.
            height: 100px;
            function row-function() -> string { string }
            callback row-callback() -> string;
            row-callback => { string }
            if Glob.condition: Button {
                text: string;
                enabled: some-variable;
                width: 80%;
                height: 80%;
                clicked => {
                    Glob.value = string;
                    Glob.clicked(string);
                    // `string` belongs to the row that `clicked` just removed
                    Glob.value_after = string + row-function();
                    Glob.callback_result = row-callback();
                }
            }
        }
        Rectangle {}
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
let model = std::rc::Rc::new(slint::VecModel::<slint::SharedString>::from(
    vec!["hello".into(), "world".into()]));
instance.global::<Glob<'_>>().set_model(model.clone().into());
instance.global::<Glob<'_>>().on_clicked(move |val|{
    assert_eq!(val, "world");
    model.remove(1);
});
slint_testing::send_mouse_click(&instance, 150., 150.);
assert_eq!(instance.global::<Glob<'_>>().get_value(), "world");
assert_eq!(instance.global::<Glob<'_>>().get_value_after(), "");
assert_eq!(instance.global::<Glob<'_>>().get_callback_result(), "");

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
let model = std::rc::Rc::new(slint::VecModel::<slint::SharedString>::from(
    vec!["hello".into(), "world".into()]));
instance.global::<Glob<'_>>().set_model(model.clone().into());
instance.global::<Glob<'_>>().on_clicked(move |val|{
    assert_eq!(val, "world");
    model.remove(1);
});
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, " ");
slint_testing::send_keyboard_string_sequence(&instance, " ");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert_eq!(instance.global::<Glob<'_>>().get_value(), "world");
assert_eq!(instance.global::<Glob<'_>>().get_value_after(), "");
assert_eq!(instance.global::<Glob<'_>>().get_callback_result(), "");

Ok(())
}
}
// tests/cases/models/if.slint
mod models_if {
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
    in-out property<bool> cond2;
    in-out property<bool> cond3;

    if (cond1) : TouchArea {
        y:0;
        width: parent.width;
        height: root.height;
        property<int> xx: top_level;
        clicked => {
            top_level += self.xx + 8;
        }
    }

    if (cond1 ? cond2 : cond3) : Rectangle {
        background: root.background;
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
// tests/cases/models/issue_4961_model_index_property.slint
mod models_issue_4961_model_index_property {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase {
    width: 100px;
    height: 100px;
    out property <string> clicked_value;
    l := VerticalLayout {
        for val[i] in [10,20,30] : TouchArea {
            // issue 4961 was about index, but also add other names that are commonly used
            property <string> index: "index" + i;
            property <string> model-data: "model-data" + val;
            property <string> model: "model" + val;
            property <string> value: "value" + val;
            property <string> idx: "idx" +i;
            txt := Text { text: index+model-data+model+value+idx; }
            clicked => { clicked_value = txt.text; }
            height: txt.text != "" ? val*1px : 0px;
        }
    }

    out property <bool> test: l.preferred-height == 10px+20px+30px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_clicked_value(), "index0model-data10model10value10idx0");


Ok(())
}
}
// tests/cases/models/model.slint
mod models_model {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


// cSpell: ignore roundtripped
export component TestCase inherits Window {
    width: 300phx;
    height: 300phx;
    in-out property<[{name: string, account: string, score: float}]> model: [
        {
            name: "Olivier",
            account: "ogoffart",
            score: 456,
        },
        {
            name: "Simon",
            account: "tronical",
            score: 789,
        }
    ];

    in-out property <int> clicked_score;
    in-out property <string> clicked_name;
    in-out property <int> clicked_internal_state;
    in-out property <int> clicked_index;

    for person[i] in model: TouchArea {
        x: i*10phx;
        y: 0phx;
        width: 10phx;
        height: 10phx;
        property <length> model; // this is not the model
        property <string> text: person.name;
        property <int> score: person.score * 1000;
        property <int> internal_state: 0;
        clicked => {
            internal_state += 1;
            clicked_internal_state = internal_state;
            clicked_score = score;
            clicked_name = text;
            clicked_index = i;
        }
    }

    public function push_person(name: string, account: string, score: float) {
        model.push({name: name, account: account, score: score})
    }
    public function remove_person(index: int) { model.remove(index) }
    public function insert_person(index: int, name: string, account: string, score: float) {
        model.insert(index, {name: name, account: account, score: score})
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// there should be nothing there
slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 0);
assert_eq!(instance.get_clicked_internal_state(), 0);

slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 789000);
assert_eq!(instance.get_clicked_internal_state(), 1);

type ModelData = (slint::SharedString, slint::SharedString, f32);
let another_model = std::rc::Rc::new(slint::VecModel::<ModelData>::from(
    vec![
        ("a1".into(), "hello".into(), 111.),
        ("a2".into(), "cruel".into(), 222.),
        ("a3".into(), "world".into(), 333.),
    ]));

instance.set_model(slint::ModelRc::from(another_model.clone()));

slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 333000);
assert_eq!(instance.get_clicked_internal_state(), 1);
assert_eq!(instance.get_clicked_index(), 2);

slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 222000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("cruel"));
assert_eq!(instance.get_clicked_internal_state(), 1);

another_model.push(("a4".into(), "!".into(), 444.));
slint_testing::send_mouse_click(&instance, 35., 5.);
assert_eq!(instance.get_clicked_score(), 444000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("!"));
assert_eq!(instance.get_clicked_internal_state(), 1);

use slint::Model;
another_model.set_row_data(1, ("a2".into(), "idyllic".into(), 555.));
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 555000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("idyllic"));
assert_eq!(instance.get_clicked_internal_state(), 2);
assert_eq!(instance.get_clicked_index(), 1);

another_model.remove(1);
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 333000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("world"));
assert_eq!(instance.get_clicked_internal_state(), 2);
assert_eq!(instance.get_clicked_index(), 1);


Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test a broken model
// The behavior is not really defined, but at least it shouldn't panic

let instance = TestCase::new().unwrap();

type ModelData = (slint::SharedString, slint::SharedString, f32);
struct BrokenModel;

impl slint::Model for BrokenModel {
    type Data = ModelData;
    fn row_count(&self) -> usize { 3 }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        // The model is "broken" because it doesn't return anything for when row == 1
        if row == 0 || row == 2 {
            Some(("Hello".into(), "World".into(), row as f32 + 42.))
        } else {
            None
        }
    }
    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
}

slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 789000);
assert_eq!(instance.get_clicked_internal_state(), 1);

instance.set_model(slint::ModelRc::new(BrokenModel));

slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_index(), 2);
assert_eq!(instance.get_clicked_score(), 44000);

// At position 0 there is the invalid item
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_clicked_score(), 42000);
assert_eq!(instance.get_clicked_index(), 0);


Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

instance.invoke_push_person("world".into(), "a3".into(), 333.);
slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 333000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("world"));
assert_eq!(instance.get_clicked_index(), 2);

instance.invoke_remove_person(0);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_clicked_score(), 789000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("Simon"));
assert_eq!(instance.get_clicked_index(), 0);

instance.invoke_insert_person(1, "inserted".into(), "a_new".into(), 999.);
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 999000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("inserted"));
assert_eq!(instance.get_clicked_index(), 1);
slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 333000);
assert_eq!(instance.get_clicked_name(), slint::SharedString::from("world"));
assert_eq!(instance.get_clicked_index(), 2);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();

type ModelData = (slint::SharedString, slint::SharedString, f32);

struct MyModel {
    window_weak: slint::Weak<TestCase>,
}

impl slint::Model for MyModel {
    type Data = ModelData;

    fn row_count(&self) -> usize {
        42
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let name = self.window_weak.unwrap().get_clicked_name();
        let account = format!("row: {row}").into();
        Some((name, account, row as f32))
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
}


let instance = TestCase::new().unwrap();
let model = std::rc::Rc::new(MyModel { window_weak: instance.as_weak() });
instance.set_model(slint::ModelRc::from(model));

Ok(())
}
}
// tests/cases/models/scrolled_model.slint
mod models_scrolled_model {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button, ListView } from "std-widgets.slint";

export component TestCase inherits Rectangle {
    width: 300phx;
    height: 50phx;

    in-out property<[{name: string}]> model: [
        { name: "1Olivier", },
        { name: "1Simon", },
        { name: "2Olivier", },
        { name: "2Simon", },
        { name: "3Olivier", },
        { name: "3Simon", },
        { name: "4Olivier", },
        { name: "4Simon", },
        { name: "5Olivier", },
        { name: "6Simon", },
        { name: "7Olivier", },
        { name: "7Simon", },
        { name: "8Olivier", },
        { name: "8Simon", },
        { name: "9Olivier", },
        { name: "9Simon", },
        { name: "10Olivier", },
        { name: "10Simon", },
        { name: "11Olivier", },
        { name: "11Simon", }
    ];

    VerticalLayout {
        ListView {
            for data in model : Button {
                height: 20px;
                text: data.name;
            }

            content-y: -200px;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// This should not crash:
slint_testing::send_keyboard_string_sequence(&instance, &"\t");

Ok(())
}
}
// tests/cases/popups/contextmenu_delete.slint
mod popups_contextmenu_delete {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]

// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { AboutSlint, Button } from "std-widgets.slint";

export component TestCase inherits Window {
    in-out property <bool> condition: true;
    in-out property <string> result;
    width: 700px;
    height: 700px;
    TouchArea {
        clicked => { result += "Background"; condition = true; }
    }
    if condition : ContextMenuArea {
        Menu {
            MenuItem {
                title: "Entry1";
                activated => {
                    condition = false;
                    result += "Entry1";
                }
            }
            Menu {
                title: "SubMenu";
                MenuItem {
                    title: result;
                    activated => {
                        condition = false;
                        result += "SubMenu";
                    }
                }
            }
        }
    }


    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition, SharedString, platform::Key};

let instance = TestCase::new().unwrap();
assert!(instance.get_test());

// right click to open the menu
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
// press on entry1
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "Entry1");

// press on the background
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 40.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 40.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "Entry1Background");

// right click to open the menu
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });

// use key shortcut to open the submenu:
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::UpArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::RightArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::Return));
assert_eq!(instance.get_result(), "Entry1BackgroundSubMenu");

// press on the background
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 40.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 40.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "Entry1BackgroundSubMenuBackground");


Ok(())
}
}
// tests/cases/popups/contextmenu_root_menu_properties.slint
mod popups_contextmenu_root_menu_properties {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// The root Menu of a ContextMenuArea isn't part of the menu tree, but its properties stay accessible

component Sub inherits Rectangle {
    in property <string> name;
    out property <string> menu-title: sm.title;
    callback report(string);
    ContextMenuArea {
        sm := Menu {
            title: "Sub " + root.name;
            MenuItem {
                title: sm.title;
                activated => root.report(self.title);
            }
        }
    }
}

component MyArea inherits ContextMenuArea {
    out property <string> area-title: am.title;
    callback report(string);
    am := Menu {
        property <int> count: 3;
        title: "Area";
        MenuItem {
            title: am.title + am.count;
            activated => {
                root.report(self.title);
                am.count += 1;
            }
        }
    }
}

export component TestCase inherits Window {
    width: 400px;
    height: 400px;

    in-out property <string> result;
    in-out property <string> shared: "shared";
    in-out property <int> changes;
    in-out property <string> collected;
    in property <[string]> names: ["a", "b"];

    area := ContextMenuArea {
        x: 0;
        y: 0;
        width: 100px;
        height: 100px;
        // Same name as the one `m.title` would get when moved here
        property <string> m-title: "clash";
        m := Menu {
            property <string> label: "hi";
            property <int> counter;
            callback notify(string);
            notify(s) => {
                root.result = s;
            }
            title: label + "!";
            changed label => {
                root.changes += 1;
            }
            MenuItem {
                title: m.label;
                activated => m.notify(self.title);
            }
            MenuItem {
                title: parent.title;
                enabled: parent.enabled;
                activated => {
                    m.counter += 1;
                    m.notify(self.title + m.counter);
                }
            }
            Menu {
                title: "Sub";
                MenuItem {
                    title: m.icon.width == 0 ? "no icon" : "icon";
                    activated => m.notify(self.title);
                }
            }
        }
    }

    ContextMenuArea {
        x: 100px;
        y: 0;
        width: 100px;
        height: 100px;
        d := Menu {
            enabled: false;
            MenuItem {
                title: "disabled";
                enabled: d.enabled;
                activated => {
                    root.result = "should not happen";
                }
            }
        }
    }

    ContextMenuArea {
        x: 200px;
        y: 0;
        width: 100px;
        height: 100px;
        t := Menu {
            title <=> root.shared;
            MenuItem {
                title: t.title;
                activated => {
                    t.title = "changed";
                    root.result = root.shared;
                }
            }
        }
    }

    ContextMenuArea {
        x: 300px;
        y: 0;
        width: 100px;
        height: 100px;
        Menu {
            title: "anon";
            MenuItem {
                title: parent.title;
                activated => {
                    root.result = self.title;
                }
            }
        }
    }

    ContextMenuArea {
        x: 300px;
        y: 100px;
        width: 100px;
        height: 100px;
        // `sub.menu` would become `sub-menu`, a callback of the lowered ContextMenuArea
        sub := Menu {
            property <string> menu: "sub menu";
            MenuItem {
                title: sub.menu;
                activated => {
                    root.result = self.title;
                }
            }
        }
    }

    for name[idx] in names: Rectangle {
        x: idx * 100px;
        y: 100px;
        width: 100px;
        height: 100px;
        init => {
            root.collected += rm.title;
        }
        ContextMenuArea {
            rm := Menu {
                title: name + idx;
                MenuItem {
                    title: rm.title;
                    activated => {
                        root.result = self.title;
                    }
                }
            }
        }
    }

    if true: ContextMenuArea {
        x: 0;
        y: 200px;
        width: 100px;
        height: 100px;
        cm := Menu {
            title: "cond";
            MenuItem {
                title: cm.title;
                activated => {
                    root.result = self.title;
                }
            }
        }
    }

    sub-comp := Sub {
        x: 100px;
        y: 200px;
        width: 100px;
        height: 100px;
        name: "S";
        report(s) => {
            root.result = s;
        }
    }

    my := MyArea {
        x: 200px;
        y: 200px;
        width: 100px;
        height: 100px;
        report(s) => {
            root.result = s;
        }
    }

    out property <string> menu-title: m.title;
    out property <bool> menu-enabled: m.enabled;
    out property <bool> disabled-enabled: d.enabled;
    out property <int> counter: m.counter;
    out property <string> clash: area.m-title;
    in-out property <string> label <=> m.label;
    public function rename() {
        m.title = "renamed";
    }

    out property <bool> test: menu-title == "hi!" && menu-enabled && !disabled-enabled && counter == 0
        && clash == "clash" && collected == "a0b1" && sub-comp.menu-title == "Sub S" && my.area-title == "Area";
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition, SharedString, platform::Key};
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

let open = |x: f32, y: f32| {
    let position = LogicalPosition::new(x, y);
    instance.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
    instance.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
};
let keys = |keys: &[Key]| {
    for k in keys {
        slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(*k));
    }
};

open(50., 50.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "hi");

instance.set_label("x".into());
assert_eq!(instance.get_menu_title(), "x!");
slint_testing::mock_elapsed_time(1);
assert_eq!(instance.get_changes(), 1);

open(50., 50.);
keys(&[Key::DownArrow, Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "x!1");
assert_eq!(instance.get_counter(), 1);

open(50., 50.);
keys(&[Key::UpArrow, Key::RightArrow, Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "no icon");

instance.invoke_rename();
assert_eq!(instance.get_menu_title(), "renamed");
open(50., 50.);
keys(&[Key::DownArrow, Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "renamed2");

open(250., 50.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "changed");
assert_eq!(instance.get_shared(), "changed");

open(350., 50.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "anon");

open(350., 150.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "sub menu");

open(150., 150.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "b1");
open(50., 150.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "a0");

open(50., 250.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "cond");

open(150., 250.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "Sub S");

open(250., 250.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "Area3");
open(250., 250.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "Area4");

// Last, since the menu may stay open
instance.set_result("".into());
open(150., 50.);
keys(&[Key::DownArrow, Key::Return]);
assert_eq!(instance.get_result(), "");

Ok(())
}
}
// tests/cases/popups/popupwindow_close_in_repeater.slint
mod popups_popupwindow_close_in_repeater {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// close() drops the popup component, while the handler that called it keeps running. In a repeated
// element that handler lives in its own item tree, kept alive by the event dispatch, so its parent
// chain now dangles. Nothing the handler reaches for outside the popup afterwards may panic; it all
// simply does nothing.
//
// Both halves cover the same generated code but a different dispatch path holding the repeated
// tree alive: the mouse grab for the click, the focus item for the key press.

export component TestCase {
    width: 300px;
    height: 300px;

    out property <bool> popup-clicked;
    out property <bool> popup-key-pressed;
    out property <bool> fs-has-focus: fs.has-focus;
    in-out property <int> counter;

    callback noop() -> int;
    callback noop2() -> int;

    callback show-click-popup;
    show-click-popup => {
        click-popup.show();
    }

    callback show-key-popup;
    show-key-popup => {
        key-popup.show();
    }

    fs := FocusScope { }

    click-popup := PopupWindow {
        close-policy: no-auto-close;
        x: 0px;
        y: 0px;
        width: 100px;
        height: 100px;

        for _idx in 1: TouchArea {
            clicked => {
                root.popup-clicked = true;
                click-popup.close();
                fs.focus();
                // Two callbacks, so one operator has a missing value on both sides.
                root.counter = root.noop() + root.noop2();
                click-popup.show();
                click-popup.close();
            }
        }
    }

    key-popup := PopupWindow {
        close-policy: no-auto-close;
        x: 0px;
        y: 0px;
        width: 100px;
        height: 100px;

        for _idx in 1: FocusScope {
            key-pressed(event) => {
                root.popup-key-pressed = true;
                key-popup.close();
                fs.focus();
                accept
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

instance.invoke_show_click_popup();
slint_testing::send_mouse_click(&instance, 50., 50.);
assert!(instance.get_popup_clicked());
// fs is outside the closed popup, so the focus call was a no-op
assert!(!instance.get_fs_has_focus());
assert_eq!(instance.get_counter(), 0);

instance.invoke_show_key_popup();
// Tab focuses the repeated FocusScope in the popup, "a" then runs its key handler.
slint_testing::send_keyboard_string_sequence(&instance, "\ta");
assert!(instance.get_popup_key_pressed());
assert!(!instance.get_fs_has_focus());

Ok(())
}
}
// tests/cases/popups/popupwindow_is_open.slint
mod popups_popupwindow_is_open {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Verify that `PopupWindow::is-open` reflects the visibility of the popup, becoming `true` when it is
// shown and `false` again on every close path (auto-close on click, and programmatic `close()`).
//
// The popups live inside reusable components that read their *own* `popup.is-open` internally (like a
// ComboBox styling its arrow). `AutoDropdown` is instantiated twice, exercising the sub-component /
// `parent_level` code path that a single root-level popup would not.
// From inside a popup, `is-open` reads `true` (#14677).

component AutoDropdown inherits Rectangle {
    width: 40px;
    height: 20px;
    out property <bool> open: popup.is-open;
    out property <bool> inner-open;

    TouchArea {
        clicked => {
            popup.show();
        }
    }

    popup := PopupWindow {
        x: 0;
        y: 20px;
        width: 40px;
        height: 40px;
        init => { root.inner-open = self.is-open; }
        changed is-open => { debug(self.is-open); }
        Rectangle { background: blue; }
    }
}

component ManualPopup inherits PopupWindow {
    callback opened(bool);
    close-policy: no-auto-close;
    init => { self.opened(self.is-open); }
    TouchArea {
        width: 100%;
        height: 100%;
        clicked => {
            root.close();
        }
    }
}

component ManualDropdown inherits Rectangle {
    width: 40px;
    height: 20px;
    out property <bool> open: popup.is-open;
    out property <bool> inner-open;

    TouchArea {
        clicked => {
            popup.show();
        }
    }

    popup := ManualPopup {
        opened(value) => { root.inner-open = value; }
        x: 0;
        y: 20px;
        width: 40px;
        height: 40px;
    }
}

export component TestCase {
    width: 300px;
    height: 300px;

    out property <bool> a-open: a.open;
    out property <bool> a2-open: a2.open;
    out property <bool> b-open: b.open;
    out property <bool> a-inner-open: a.inner-open;
    out property <bool> b-inner-open: b.inner-open;

    a := AutoDropdown {
        x: 0;
        y: 0;
    }

    a2 := AutoDropdown {
        x: 50px;
        y: 0;
    }

    b := ManualDropdown {
        x: 150px;
        y: 0;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_a_open(), false);
assert_eq!(instance.get_a2_open(), false);
assert_eq!(instance.get_b_open(), false);
assert_eq!(instance.get_a_inner_open(), false);
assert_eq!(instance.get_b_inner_open(), false);

// --------- `a`: close-on-click — opens on click, closes again on the next click
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_a_open(), true);
assert_eq!(instance.get_a_inner_open(), true);
assert_eq!(instance.get_a2_open(), false);

// Any click dismisses a close-on-click popup, which must reset is-open to false.
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_a_open(), false);

// --------- `a2`: a second instance of the same component opens/closes independently
slint_testing::send_mouse_click(&instance, 55., 5.);
assert_eq!(instance.get_a2_open(), true);
assert_eq!(instance.get_a_open(), false);
slint_testing::send_mouse_click(&instance, 55., 5.);
assert_eq!(instance.get_a2_open(), false);

// --------- `b`: no-auto-close, closed via close()
slint_testing::send_mouse_click(&instance, 155., 5.);
assert_eq!(instance.get_b_open(), true);
assert_eq!(instance.get_b_inner_open(), true);

// Clicking inside `b`'s popup calls close(), which must reset is-open to false.
slint_testing::send_mouse_click(&instance, 155., 35.);
assert_eq!(instance.get_b_open(), false);

Ok(())
}
}
// tests/cases/popups/popupwindow_open_twice.slint
mod popups_popupwindow_open_twice {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button } from "std-widgets.slint";

component PopupContainer inherits Rectangle {
	width: 400px;
    height: 300px;

	in-out property <int> popup_click_count;

	callback first_reached;
	callback second_reached;

	property <length> popup_x;
	property <bool> first_sent: false;
	property <bool> second_sent: false;

	public function show(second: bool) {
		popup_x = !second ? 0px : 200px;
		popup.show();
	}

	public function close() {
		popup.close();
	}

    popup := PopupWindow {
        x: popup_x;
		y: 100px;
		width: 200px;
		height: 200px;
		close-policy: no-auto-close;

		Rectangle {
			background: red;
		}

		TouchArea {
			clicked => {
				popup_click_count += 1;

				if (popup_x == 0px) {
					if (!first_sent) {
						first_reached();
						first_sent = true;
					}
				} else {
					if (!second_sent	) {
						second_reached();
						second_sent = true;
					}
				}
			}
		}
    }
}

export component TestCase inherits Window {
	width: 400px;
	height: 400px;

	in-out property <int> popup_click_count;

	VerticalLayout {
		alignment: start;

		HorizontalLayout {
			Button {
				text: "Open";
				clicked => {
					cnt1.show(false);
				}
			}
		}
	}

	cnt1 := PopupContainer {
		x: 0px;
		y: 100px;
		popup_click_count <=> popup_click_count;

		first_reached => {
			cnt1.show(true);
		}

		second_reached => {
			cnt2.show(false);
		}
	}

	cnt2 := PopupContainer {
		x: 0px;
		y: 100px;
		popup_click_count <=> popup_click_count;

		first_reached => {
			cnt2.close();
		}
	}
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
#[allow(unused)]
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

// open on the left
slint_testing::send_mouse_click(&instance, 20., 10.);

// use left popup to open on the right
slint_testing::send_mouse_click(&instance, 10., 210.);
assert_eq!(instance.get_popup_click_count(), 1);

// no longer open on the left
slint_testing::send_mouse_click(&instance, 10., 210.);
assert_eq!(instance.get_popup_click_count(), 1);

// popup is now open on the right
// open a second popup on the left in the second container
slint_testing::send_mouse_click(&instance, 210., 210.);
assert_eq!(instance.get_popup_click_count(), 2);

// second popup is still open on the left
// close the second popup
slint_testing::send_mouse_click(&instance, 10., 210.);
assert_eq!(instance.get_popup_click_count(), 3);

// first popup is still open as multiple of the same "PopupWindow" across different component instances is fine
slint_testing::send_mouse_click(&instance, 210., 210.);
assert_eq!(instance.get_popup_click_count(), 4);

Ok(())
}
}
// tests/cases/popups/popupwindow_show_from_other_component.slint
mod popups_popupwindow_show_from_other_component {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Showing and closing a popup from a different component than the one that declares it (#12602):
// `open-it` is inlined into the conditional element,
// `close-it` into the popup's own item tree,
// and the child component's functions into the parent.
// The popup and its id must still be resolved in the declaring component.
// `Inner` is used twice so it stays a real sub-component;
// only i1's popup must open.

component Inner {
    out property <bool> open: p.is-open;

    p := PopupWindow {
        x: 0;
        y: 0;
        width: 40px;
        height: 40px;
        close-policy: PopupClosePolicy.no-auto-close;

        Rectangle { }
    }

    public function open-it() {
        p.show();
    }

    public function close-it() {
        p.close();
    }
}

export component TestCase inherits Window {
    width: 100px;
    height: 100px;

    out property <bool> popup-open: p.is-open;

    p := PopupWindow {
        x: 0;
        y: 0;
        width: 50px;
        height: 100px;
        close-policy: PopupClosePolicy.no-auto-close;

        TouchArea {
            clicked => {
                root.close-it();
            }
        }
    }

    function open-it() {
        p.show();
    }

    function close-it() {
        p.close();
    }

    i1 := Inner { }
    i2 := Inner { }

    out property <bool> open1: i1.open;
    out property <bool> open2: i2.open;

    public function open-first-inner() {
        i1.open-it();
    }

    public function close-first-inner() {
        i1.close-it();
    }

    if true: TouchArea {
        x: 50px;
        width: 50px;
        height: 100px;
        clicked => {
            root.open-it();
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_popup_open());
// The conditional touch area opens the popup through the inlined function.
slint_testing::send_mouse_click(&instance, 75., 50.);
assert!(instance.get_popup_open());
// The touch area inside the popup closes it.
slint_testing::send_mouse_click(&instance, 25., 50.);
assert!(!instance.get_popup_open());
// And it can be opened again.
slint_testing::send_mouse_click(&instance, 75., 50.);
assert!(instance.get_popup_open());
// The child component's functions inlined into the parent open and close its popup.
assert!(!instance.get_open1());
assert!(!instance.get_open2());
instance.invoke_open_first_inner();
assert!(instance.get_open1());
assert!(!instance.get_open2());
instance.invoke_close_first_inner();
assert!(!instance.get_open1());
assert!(!instance.get_open2());

Ok(())
}
}
// tests/cases/popups/popupwindow_size_layout.slint
mod popups_popupwindow_size_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore textsize
// Check that the layout sizes are correct and the popup window adapts to the layout size
// For the TextInput the textsize must be determining using the scale factor so it is handled differently
// than a normal rectangle

import { Button, VerticalBox, HorizontalBox } from "std-widgets.slint";

export global Properties {
    in-out property <bool> popup-initialized: false;
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;

    in-out property <bool> button-in-popup-pressed: false;
    in-out property <bool> button-top-visible: false;

    in-out property <length> button-width: -1px;
    in-out property <length> button-height: -1px;
    in-out property <length> text-width: -1px;
    in-out property <length> text-height: -1px;

}
export component TestCase {
    in-out property <bool> show-buttons;

    callback show_popup();
    show_popup => {
        popup.show();
    }

    width: 600px;
    height: 400px;

    popup := PopupWindow {

        changed width => {
            Properties.popup-width = self.width;
        }

        changed height => {
            Properties.popup-height = self.height;
        }

        close-policy: PopupClosePolicy.no-auto-close;

        init => {
            Properties.popup-initialized = true;
            Properties.popup-width = self.width;
            Properties.popup-height = self.height;
        }


        VerticalBox {
            padding: 9px;
            spacing: 6px;
            ti:= TextInput {
                width: 100px;
                text: "Hello";

                init => {
                    Properties.text-height = self.preferred-height;
                    Properties.text-width = self.width;
                }
            }
            if root.show-buttons : HorizontalBox {
                padding: 9px;
                spacing: 6px;
                Button {
                    text: "Button top";
                    init => {
                        Properties.button_top_visible = true;
                    }
                }

                Button {
                    text: "Button top";
                }

                Button {
                    text: "Button bottom";
                }
            }

            Button {
                text: root.show-buttons ? "Hide Buttons" : "Show buttons";

                init => {
                    Properties.button-height = max(self.preferred-height, self.min-height);
                    Properties.button-width = self.width;
                }

                clicked => {
                    Properties.button-in-popup-pressed = true;
                    root.show-buttons = true;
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
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), -1.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), false);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), false);

instance.invoke_show_popup();

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), false);

let padding = 9.;
let spacing = 6.;
let button_height = 32.;
let text_height = 17.;
assert_eq!(instance.global::<Properties<'_>>().get_text_height(), text_height);
assert_eq!(instance.global::<Properties<'_>>().get_button_height(), button_height);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), padding + text_height + spacing + button_height + padding);

let width = instance.global::<Properties<'_>>().get_button_width();
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), padding + width + padding);

let window = instance.window();
let pressed_position = LogicalPosition::new(50., 40.);
window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left });
window.dispatch_event(platform::WindowEvent::PointerReleased { position: pressed_position, button: platform::PointerEventButton::Left });

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_in_popup_pressed(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), true);

window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left }); // To trigger recalculation
slint_testing::mock_elapsed_time(500);

let horizontal_box_height = padding + button_height + padding;
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), padding + text_height + spacing + horizontal_box_height + spacing + button_height + padding);


Ok(())
}
}
// tests/cases/popups/tooltip_toucharea_hover_coexist.slint
mod popups_tooltip_toucharea_hover_coexist {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A `Tooltip` on a sibling element doesn't suppress pointer-event(move) on the
// `TouchArea`, and the tooltip still shows on hover. Both items are placed at
// non-trivial offsets so the routing has to translate cumulatively before the
// hit-test resolves.

export component TestCase {
    width: 300px;
    height: 200px;

    in-out property <int> init-count;
    in-out property <int> move-count;
    out property <bool> touch-hover <=> ta.has-hover;

    // TouchArea covers the upper-left portion of the window.
    ta := TouchArea {
        x: 10px;
        y: 20px;
        width: 200px;
        height: 140px;
        pointer-event(event) => {
            if (event.kind == PointerEventKind.move) {
                root.move-count += 1;
            }
        }
    }

    // Sibling Rectangle with the Tooltip overlaps only the bottom-right corner of
    // the TouchArea, leaving a TouchArea-only region (top strip and left strip) where
    // the pointer hits only the TouchArea path.
    Rectangle {
        x: 100px;
        y: 80px;
        width: 150px;
        height: 100px;
        Tooltip {
            Rectangle {
                init => { root.init-count += 1; }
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

// TouchArea spans (10,20)-(210,160). Sibling Rectangle (with Tooltip) spans
// (100,80)-(250,180). Overlap region: (100,80)-(210,160).

// Move into the overlap: pointer-event fires AND the observer is registered.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(150.0, 100.0),
});
assert!(instance.get_touch_hover());
assert_eq!(instance.get_move_count(), 1);
assert_eq!(instance.get_init_count(), 0);

// Another move in the overlap.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(170.0, 120.0),
});
assert_eq!(instance.get_move_count(), 2);

// After the delay, the tooltip popup is shown.
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_init_count(), 1);

// Move into a TouchArea-only region: the cursor is still inside TouchArea
// (so pointer-event fires) but outside the Rectangle/Tooltip — the observer
// drops out of the new state and Exit fires on the TooltipArea.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(50.0, 40.0),
});
assert!(instance.get_touch_hover());
assert_eq!(instance.get_move_count(), 3);

// Fully outside: TouchArea hover clears.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(280.0, 30.0),
});
assert!(!instance.get_touch_hover());

Ok(())
}
}
// tests/cases/text/caret_scrolls_into_view.slint
mod text_caret_scrolls_into_view {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Typing or moving the caret scrolls every Flickable around a TextInput so the caret stays visible (#11810).
// Each glyph of the fixed test font is 10px wide and 10px tall; the caret is 1px wide.

export component TestCase inherits Window {
    width: 200px;
    height: 200px;
    default-font-family: "FixedTestFont";
    default-font-size: 10px;

    // A single-line input four times as wide as its Flickable.
    wide-flick := Flickable {
        x: 0px;
        y: 0px;
        width: 100px;
        height: 10px;
        content-width: 400px;
        content-height: 30px;
        content-y: root.wide-y;

        wide := TextInput {
            y: 0px;
            width: 400px;
            height: 10px;
            single-line: true;
        }
    }

    // A multi-line input in a Flickable, like TextEdit, which sits in a page Flickable.
    page := Flickable {
        x: 0px;
        y: 20px;
        width: 100px;
        height: 50px;
        content-width: 100px;
        content-height: 500px;

        tall-flick := Flickable {
            y: 40px;
            width: 100px;
            height: 30px;
            content-width: 100px;
            content-height: max(30px, tall.preferred-height);

            tall := TextInput {
                width: 100px;
                height: parent.content-height;
                single-line: false;
            }
        }
    }

    public function focus-wide() {
        wide.focus();
    }

    public function focus-tall() {
        tall.focus();
    }

    // Moving the caret from code scrolls the same way.
    sel-flick := Flickable {
        x: 0px;
        y: 100px;
        width: 100px;
        height: 10px;
        content-width: 400px;

        sel := TextInput {
            width: 400px;
            height: 10px;
            text: "0123456789abcde";
        }
    }

    init => {
        sel.focus();
        sel.set-selection-offsets(15, 15);
    }

    out property <bool> test: sel-flick.content-x == -51px;

    out property <length> wide-scroll-x: wide-flick.content-x;
    out property <length> tall-scroll-y: tall-flick.content-y;
    in-out property <length> page-scroll-y <=> page.content-y;
    out property <length> wide-scroll-y: wide-flick.content-y;
    in property <length> wide-y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::SharedString;
use slint::platform::Key;

let key = |k: Key| SharedString::from(k);
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

instance.invoke_focus_wide();
// Typing where the caret is already visible leaves the Flickable's bindings alone.
slint_testing::send_keyboard_string_sequence(&instance, "01234");
assert_eq!(instance.get_wide_scroll_x(), 0.);
instance.set_wide_y(-20.);
assert_eq!(instance.get_wide_scroll_y(), -20.);
instance.set_wide_y(0.);

slint_testing::send_keyboard_string_sequence(&instance, "56789");
// The caret spans 100..101, the viewport 0..100.
assert_eq!(instance.get_wide_scroll_x(), -1.);
// Scrolling along x leaves the binding of y alone.
instance.set_wide_y(-20.);
assert_eq!(instance.get_wide_scroll_y(), -20.);
instance.set_wide_y(0.);
slint_testing::send_keyboard_string_sequence(&instance, "abcde");
assert_eq!(instance.get_wide_scroll_x(), -51.);
// Ctrl+arrow moves by word, or to the line end on Apple platforms, where Slint reports Cmd as control.
let ctrl_key = |k: Key| {
    slint_testing::send_keyboard_char(&instance, Key::Control.into(), true);
    slint_testing::send_keyboard_string_sequence(&instance, &key(k));
    slint_testing::send_keyboard_char(&instance, Key::Control.into(), false);
};
ctrl_key(Key::LeftArrow);
assert_eq!(instance.get_wide_scroll_x(), 0.);
ctrl_key(Key::RightArrow);
assert_eq!(instance.get_wide_scroll_x(), -51.);

instance.invoke_focus_tall();
// Revealing the focused input whole animates, so let it settle.
slint_testing::mock_elapsed_time(5000);
assert_eq!(instance.get_page_scroll_y(), -20.);
assert_eq!(instance.get_tall_scroll_y(), 0.);

// The page shows 45..95, which cuts off the top of the caret at 40..50.
instance.set_page_scroll_y(-45.);
slint_testing::send_keyboard_string_sequence(&instance, "a");
assert_eq!(instance.get_page_scroll_y(), -40.);

// The fifth line spans 40..50 in the input, below its 30px tall Flickable.
slint_testing::send_keyboard_string_sequence(&instance, "\nb\nc\nd\ne");
assert_eq!(instance.get_tall_scroll_y(), -20.);
assert_eq!(instance.get_page_scroll_y(), -40.);

// The inner Flickable shows the caret at 60..70 in the page, below the page's 0..50.
instance.set_page_scroll_y(0.);
slint_testing::send_keyboard_string_sequence(&instance, "f");
assert_eq!(instance.get_tall_scroll_y(), -20.);
assert_eq!(instance.get_page_scroll_y(), -20.);

for _ in 0..4 {
    slint_testing::send_keyboard_string_sequence(&instance, &key(Key::UpArrow));
}
assert_eq!(instance.get_tall_scroll_y(), 0.);
assert_eq!(instance.get_page_scroll_y(), -20.);

Ok(())
}
}
// tests/cases/input/touch_cancelled.slint
mod input_touch_cancelled {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A touch the system cancels, such as Android's back gesture, is not a click (#14876)

export component TestCase inherits Window {
    width: 200phx;
    height: 200phx;

    plain := TouchArea {
        y: 0;
        height: 100phx;
        clicked => {
            root.plain-clicks += 1;
        }
        double-clicked => {
            root.double-clicks += 1;
        }
    }

    Flickable {
        y: 100phx;
        height: 100phx;
        viewport-height: 1000phx;

        flicked := TouchArea {
            clicked => {
                root.flicked-clicks += 1;
            }
            double-clicked => {
                root.double-clicks += 1;
            }
        }
    }

    out property <int> plain-clicks;
    out property <bool> plain-pressed: plain.pressed;
    out property <int> flicked-clicks;
    out property <bool> flicked-pressed: flicked.pressed;
    out property <int> double-clicks;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::platform::WindowEvent;
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};
let instance = TestCase::new().unwrap();

let touch = |y: f32, phase: TouchPhase| {
    instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 0, position: LogicalPoint::new(50.0, y), phase, event_time: None, history: Default::default() }));
};

touch(50.0, TouchPhase::Started);
assert!(instance.get_plain_pressed());
touch(50.0, TouchPhase::Cancelled);
assert!(!instance.get_plain_pressed());
assert_eq!(instance.get_plain_clicks(), 0);

// The cancelled touch doesn't count towards a double click either
touch(50.0, TouchPhase::Started);
touch(50.0, TouchPhase::Ended);
assert_eq!(instance.get_plain_clicks(), 1);
assert_eq!(instance.get_double_clicks(), 0);

// Cancelled while the Flickable still holds back the press: the press isn't replayed later
touch(150.0, TouchPhase::Started);
touch(150.0, TouchPhase::Cancelled);
slint_testing::mock_elapsed_time(500);
assert!(!instance.get_flicked_pressed());
assert_eq!(instance.get_flicked_clicks(), 0);

// Cancelled after the Flickable forwarded the press
touch(150.0, TouchPhase::Started);
slint_testing::mock_elapsed_time(500);
assert!(instance.get_flicked_pressed());
touch(150.0, TouchPhase::Cancelled);
assert!(!instance.get_flicked_pressed());
assert_eq!(instance.get_flicked_clicks(), 0);

touch(150.0, TouchPhase::Started);
touch(150.0, TouchPhase::Ended);
assert_eq!(instance.get_flicked_clicks(), 1);
assert_eq!(instance.get_double_clicks(), 0);

Ok(())
}
}
