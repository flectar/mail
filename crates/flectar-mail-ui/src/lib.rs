//! The interface as Rust: the code Slint generates from `ui/`, which build.rs
//! compiles. It is a crate of its own so that a change to the app's code doesn't
//! compile it again, and so that it can be built for size.

pub mod languages;

include!(concat!(env!("OUT_DIR"), "/app.rs"));

pub mod tray_ui {
    include!(concat!(env!("OUT_DIR"), "/tray.rs"));
}

#[cfg(target_os = "macos")]
pub mod menu_bar_ui {
    include!(concat!(env!("OUT_DIR"), "/menu_bar.rs"));
}
