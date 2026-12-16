//! The materials Windows draws behind a window that stays open: Mica, and
//! Mica Alt for a window with tabs in its title bar. Windows has them from
//! Windows 11's 2022 update (build 22621) on.
//!
//! Windows draws the material where the window's own pixels are clear, with
//! the desktop's picture in it while the window is the active one. It shows
//! a plain color in its place in a window that isn't, on a device that saves
//! energy and where the user turned transparency off, so the app needs no
//! setting of its own for any of that.
//!
//! The material is light or dark as the window's dark mode says, which is
//! the system's until the app sets its own.
//!
//! In a contrast theme Windows draws one dark color in the material's place,
//! whatever the window's dark mode is. An app that may be light can't stand
//! on that, so it asks here first.

use std::sync::OnceLock;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_AUTO, DWMSBT_MAINWINDOW, DWMSBT_TABBEDWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};
use windows_sys::core::BOOL;

/// Windows 11's 2022 update, the first Windows with the materials.
const FIRST_BUILD: u32 = 22621;

/// A material Windows draws behind a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    /// The base of a window.
    Mica,
    /// The base of a window with tabs in its title bar.
    MicaAlt,
}

/// Whether this Windows has the materials. A window that is to stand on one
/// is made for it, before there is a window to ask Windows with.
pub(crate) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // SAFETY: OSVERSIONINFOW is plain data, so all zeroes is valid.
        let mut version: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        version.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        // RtlGetVersion reports the real version whatever the application
        // manifest declares.
        // SAFETY: `version` is a live OSVERSIONINFOW with its size set.
        let status = unsafe { RtlGetVersion(&mut version) };
        status == 0 && (version.dwMajorVersion, version.dwBuildNumber) >= (10, FIRST_BUILD)
    })
}

/// Whether Windows shows a contrast theme.
pub(crate) fn contrast_theme() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    // SAFETY: the action fills a HIGHCONTRASTW, which `contrast` is, of the
    // size given.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        )
    };
    read != 0 && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// Ask Windows to draw `material` behind `window`. False on a Windows
/// without the materials, which refuses the request.
pub(crate) fn request(window: HWND, material: Material) -> bool {
    set_backdrop(
        window,
        match material {
            Material::Mica => DWMSBT_MAINWINDOW,
            Material::MicaAlt => DWMSBT_TABBEDWINDOW,
        },
    )
}

/// Take a request back, so that Windows draws behind `window` what it does
/// for a window that never asked.
pub(crate) fn withdraw(window: HWND) {
    set_backdrop(window, DWMSBT_AUTO);
}

fn set_backdrop(window: HWND, backdrop: DWM_SYSTEMBACKDROP_TYPE) -> bool {
    // SAFETY: the attribute takes a DWM_SYSTEMBACKDROP_TYPE, which `backdrop`
    // is, of the size given.
    let result = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&raw const backdrop).cast(),
            size_of_val(&backdrop) as u32,
        )
    };
    result >= 0
}

/// Have Windows draw `window`'s material, and its frame, dark or light.
pub(crate) fn set_dark(window: HWND, dark: bool) {
    let dark = BOOL::from(dark);
    // SAFETY: the attribute takes a BOOL, which `dark` is, of the size given.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            size_of_val(&dark) as u32,
        );
    }
}
