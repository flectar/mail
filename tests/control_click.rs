//! A Control-click is a right click on a Mac (patches/slint-winit, 0020).

use i_slint_core::items::PointerEventButton::{Left, Right};

#[path = "../crates/i-slint-backend-winit/macos_click.rs"]
mod macos_click;

#[test]
fn a_control_click_is_a_right_click_until_the_button_is_up() {
    let clicks = macos_click::ControlClick::default();
    let button = |down, control| {
        clicks.set_control(control);
        clicks.left_button(down)
    };

    assert_eq!([button(true, false), button(false, false)], [Left, Left]);
    assert_eq!([button(true, true), button(false, true)], [Right, Right]);
    // Control goes down or up while the button is held.
    assert_eq!([button(true, true), button(false, false)], [Right, Right]);
    assert_eq!([button(true, false), button(false, true)], [Left, Left]);
}
