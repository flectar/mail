//! KDE's settings as its portal hands them out (patches/slint-winit, 0025
//! and 0026).

use std::time::Duration;

#[path = "../crates/i-slint-backend-winit/kde_settings.rs"]
mod kde_settings;

#[test]
fn the_text_cursor_blinks_as_set_in_kde() {
    let blink = kde_settings::cursor_blink_time;

    assert_eq!(blink("0"), Some(Duration::ZERO));
    assert_eq!(blink("-1"), Some(Duration::ZERO));
    assert_eq!(blink("1000"), Some(Duration::from_millis(1000)));
    // KDE keeps the time between these two.
    assert_eq!(blink("50"), Some(Duration::from_millis(200)));
    assert_eq!(blink("9000"), Some(Duration::from_millis(2000)));
    // Not a number, so the cursor keeps its default.
    assert_eq!(blink("fast"), None);
}

#[test]
fn the_wheel_scrolls_as_many_lines_as_set_in_kde() {
    assert_eq!(kde_settings::wheel_lines("5"), Some(5));
    assert_eq!(kde_settings::wheel_lines("many"), None);
    assert_eq!(kde_settings::wheel_lines("-1"), None);
}
