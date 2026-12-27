//! Renderer selection must be available before Slint or the mail databases start.
use crate::{AppWindow, RendererSettings};
use slint::ComponentHandle;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RendererMode {
    #[default]
    Cpu,
    Gpu,
}

impl RendererMode {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "cpu" => Some(Self::Cpu),
            "gpu" => Some(Self::Gpu),
            _ => None,
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Preference {
    #[serde(default)]
    renderer: RendererMode,
}

pub(crate) const GPU_SUPPORTED: bool = cfg!(all(
    feature = "gpu-renderer",
    desktop
));

pub(crate) fn load(path: &Path) -> RendererMode {
    let result = (|| -> Result<Preference, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(4097)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err("renderer preference is too large".into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    })();
    match result {
        Ok(preference) => preference.renderer,
        Err(error) => {
            if path.exists() {
                tracing::warn!(%error, "renderer preference unavailable; defaulting to CPU");
            }
            RendererMode::Cpu
        }
    }
}

fn save(path: &Path, mode: RendererMode) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path
        .parent()
        .ok_or("renderer preference has no parent directory")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let mut bytes = serde_json::to_vec(&Preference { renderer: mode })?;
    bytes.push(b'\n');
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// A launch that finds the guard file of a GPU start that never finished
/// (`gpu_start`) puts the saved choice back to CPU, as the next start would
/// end the same way. Returns the choice to start with, and whether that
/// happened, for Settings to say so. GPU mode stays off until it is chosen
/// again.
#[cfg(desktop)]
pub(crate) fn recover(path: &Path, guard: &Path, preferred: RendererMode) -> (RendererMode, bool) {
    if !guard.exists() {
        return (preferred, false);
    }
    eprintln!("the last GPU start did not finish; going back to CPU / Low Memory mode");
    let saved = preferred == RendererMode::Cpu
        || save(path, RendererMode::Cpu)
            .inspect_err(|error| eprintln!("could not save renderer preference: {error}"))
            .is_ok();
    // An unsaved choice keeps its guard, so the next launch comes here again.
    if saved && let Err(error) = std::fs::remove_file(guard) {
        eprintln!("could not remove the GPU start guard: {error}");
    }
    (RendererMode::Cpu, true)
}

/// Set on the CPU process that replaces one whose GPU startup failed.
const GPU_FALLBACK: &str = "FLECTAR_GPU_FALLBACK";

pub(crate) fn gpu_startup_failed() -> bool {
    std::env::var_os(GPU_FALLBACK).is_some()
}

pub(crate) fn requested(preferred: RendererMode) -> RendererMode {
    if gpu_startup_failed() {
        return RendererMode::Cpu;
    }
    match std::env::var("FLECTAR_RENDERER") {
        Ok(value) => RendererMode::parse(&value).unwrap_or_else(|| {
            eprintln!("invalid FLECTAR_RENDERER; using saved preference");
            preferred
        }),
        Err(_) => preferred,
    }
}

pub(crate) fn register(
    app: &AppWindow,
    path: PathBuf,
    preferred: RendererMode,
    gpu: bool,
    supported: bool,
    gpu_failed: bool,
) {
    let settings = app.global::<RendererSettings>();
    settings.set_preferred(preferred.key().into());
    settings.set_active(if gpu { "gpu" } else { "cpu" }.into());
    settings.set_gpu_supported(supported);
    settings.set_gpu_failed(gpu_failed);
    settings.set_available(!cfg!(mobile));
    let weak = app.as_weak();
    settings.on_choose(move |value| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let Some(mode) = RendererMode::parse(&value) else {
            return;
        };
        if mode == RendererMode::Gpu && !supported {
            return;
        }
        let settings = app.global::<RendererSettings>();
        match save(&path, mode) {
            Ok(()) => {
                settings.set_preferred(mode.key().into());
                settings.set_error("".into());
                // The failed start has been answered with a choice.
                settings.set_gpu_failed(false);
            }
            Err(error) => {
                tracing::warn!(%error, "could not save renderer preference");
                settings.set_error("Could not save renderer preference. Please try again.".into());
            }
        }
    });
}

#[derive(Debug)]
pub(crate) struct GpuStartupError(pub String);
impl std::fmt::Display for GpuStartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for GpuStartupError {}

pub(crate) fn startup_error(
    error: impl std::fmt::Display,
    gpu: bool,
) -> Box<dyn std::error::Error> {
    if gpu {
        Box::new(GpuStartupError(error.to_string()))
    } else {
        error.to_string().into()
    }
}

pub(crate) fn initialize_step<T>(
    gpu: bool,
    step: impl FnOnce() -> Result<T, slint::PlatformError>,
) -> Result<T, Box<dyn std::error::Error>> {
    if !gpu {
        return step().map_err(|error| startup_error(error, false));
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(step))
        .map_err(|_| startup_error("GPU initialization panicked", true))?
        .map_err(|error| startup_error(error, true))
}

#[cfg(desktop)]
pub(crate) fn select_backend(
    mode: RendererMode,
    window_frame: crate::window_chrome::WindowFrame,
) -> Result<bool, Box<dyn std::error::Error>> {
    let winit = || {
        let selector = slint::BackendSelector::new().backend_name("winit".into());
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let selector = selector.with_winit_window_attributes_hook(
            crate::window_chrome::window_attributes(window_frame),
        );
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let _ = window_frame;
        selector
    };
    #[cfg(feature = "gpu-renderer")]
    if mode == RendererMode::Gpu {
        let mut settings = slint::wgpu_30::WGPUSettings::default();
        // Normal Vello uses compute/storage buffers, unavailable in WebGL2 limits.
        settings.device_required_limits = slint::wgpu_30::wgpu::Limits::default();
        settings.backends = gpu_backends(
            slint::wgpu_30::wgpu::Backends::from_env(),
            cfg!(target_os = "windows"),
        );
        initialize_step(true, || {
            winit()
                .renderer_name("femtovg-wgpu".into())
                .require_wgpu_30(slint::wgpu_30::WGPUConfiguration::Automatic(settings))
                .select()
        })?;
        return Ok(true);
    }
    if mode == RendererMode::Gpu {
        eprintln!("GPU renderer is unavailable in this build; using CPU");
    }
    // Explicit selection wins over SLINT_BACKEND, including in GPU-capable builds.
    winit().renderer_name("software".into()).select()?;
    Ok(false)
}

/// The graphics APIs the GPU renderer may use. wgpu takes the first adapter it
/// finds, looking for Vulkan before DX12. On Windows the window then takes
/// about two seconds to maximize, against no wait with DX12 (#608), so Windows
/// draws through DX12, its own API. DX12 relies on the dxcompiler.dll that
/// Windows packages ship (`scripts/stage-dxc.py`), as Windows' own shader
/// compiler holds the first window back for seconds. `WGPU_BACKEND` still
/// chooses for itself.
#[cfg(all(desktop, feature = "gpu-renderer"))]
fn gpu_backends(
    from_env: Option<slint::wgpu_30::wgpu::Backends>,
    windows: bool,
) -> slint::wgpu_30::wgpu::Backends {
    match from_env {
        Some(backends) => backends,
        None if windows => slint::wgpu_30::wgpu::Backends::DX12,
        None => slint::wgpu_30::wgpu::Backends::default(),
    }
}

#[cfg(desktop)]
pub(crate) fn restart_cpu(error: &dyn std::error::Error) -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("GPU rendering failed; restarting once in CPU / Low Memory mode: {error}");
    let executable = std::env::current_exe()?;
    // This process took the launcher's token out of the environment.
    let launch_token = crate::window_chrome::launch_activation_variable();
    start_with_links(crate::mailto_links::unopened(), |links| {
        let mut command = std::process::Command::new(&executable);
        command
            .args(restart_arguments(std::env::args_os().skip(1), links))
            .env(GPU_FALLBACK, "1");
        if let Some((variable, token)) = &launch_token {
            command.env(variable, token);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Err(command.exec())
        }
        #[cfg(not(unix))]
        {
            command.spawn().map(drop)
        }
    })?;
    Ok(())
}

/// The arguments of the process that takes over: this process's `own`, and
/// the mail `links` it hasn't opened in place of those it was started with.
///
/// The fallback reopens the window rather than the tray: GPU failures
/// surface while the window is being created or shown, and a hidden
/// restart could leave the user with neither. So it drops what starts the
/// app hidden: the argument of a sign-in launch or an upgrade, and a
/// notification click's, whose click went to this process.
///
/// What stands beside [`MAILTO_OPTION`](crate::mailto_links::MAILTO_OPTION)
/// may not come from the user, and is dropped with it.
#[cfg(desktop)]
fn restart_arguments(
    own: impl IntoIterator<Item = std::ffi::OsString>,
    links: &[String],
) -> Vec<std::ffi::OsString> {
    let own = own.into_iter().collect::<Vec<_>>();
    let own = if own
        .iter()
        .any(|argument| argument == crate::mailto_links::MAILTO_OPTION)
    {
        Vec::new()
    } else {
        own
    };
    own.into_iter()
        .filter(|argument| {
            argument != crate::autostart::BACKGROUND_ARGUMENT
                && argument != crate::autostart::TRAY_ARGUMENT
        })
        .filter(|argument| !crate::notifications::click_argument(argument))
        .filter(|argument| !crate::mailto_links::link_argument(argument))
        .chain(links.iter().map(Into::into))
        .collect()
}

/// Call `start` with `links`. Systems limit how long a command line can be,
/// and the app has to open in any case, so each failure takes out the longest
/// link before the next try.
#[cfg(desktop)]
fn start_with_links(
    mut links: Vec<String>,
    mut start: impl FnMut(&[String]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut left_out = 0;
    loop {
        let Err(error) = start(&links) else {
            return Ok(());
        };
        let longest = links.iter().enumerate().max_by_key(|(_, link)| link.len());
        let Some((longest, _)) = longest else {
            return Err(error);
        };
        links.remove(longest);
        left_out += 1;
        tracing::warn!(%error, left_out, "restarting without the longest email links");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[test]
    fn a_replacing_process_gets_only_the_links_that_wait() {
        let arguments = |own: &[&str], links: &[&str]| {
            let links = links
                .iter()
                .map(|link| link.to_string())
                .collect::<Vec<_>>();
            restart_arguments(own.iter().map(Into::into), &links)
        };
        let old = "mailto:old@example.com";
        let new = "mailto:new@example.com?subject=a b";
        let newer = "mailto:";
        for own in [
            &["--mailto", old][..],
            &["--mailto", old, "mcp"],
            &["MAILTO:old@example.com", old],
            &["--background"],
            &["--in-tray"],
            &[],
        ] {
            assert_eq!(arguments(own, &[]), [""; 0], "{own:?}");
            let restarted = arguments(own, &[new, newer]);
            assert_eq!(restarted, [new, newer], "{own:?}");
            assert_eq!(
                crate::mailto_links::launch_links(restarted),
                Some(vec![new.into(), newer.into()])
            );
        }
        // What the app was started with otherwise stays.
        assert_eq!(arguments(&["--other", old], &[new]), ["--other", new]);
    }

    #[cfg(desktop)]
    #[test]
    fn the_app_restarts_even_if_the_links_do_not_fit() {
        let links = || {
            vec![
                "mailto:a".to_owned(),
                "mailto:long".into(),
                "mailto:b".into(),
            ]
        };
        let mut tried = Vec::new();
        start_with_links(links(), |links| {
            tried.push(links.to_vec());
            if links.len() > 2 {
                return Err(std::io::ErrorKind::ArgumentListTooLong.into());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(tried, [links(), vec!["mailto:a".into(), "mailto:b".into()]]);

        // An app that can't start at all says so.
        let error = start_with_links(links(), |_| Err(std::io::ErrorKind::NotFound.into()));
        assert_eq!(error.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn preference_defaults_survives_restart_and_recovers_from_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renderer.json");
        assert_eq!(load(&path), RendererMode::Cpu);
        save(&path, RendererMode::Gpu).unwrap();
        assert_eq!(load(&path), RendererMode::Gpu);
        save(&path, RendererMode::Cpu).unwrap();
        assert_eq!(load(&path), RendererMode::Cpu);
        for bytes in ["{", "{\"renderer\":\"future\"}", &"x".repeat(4097)] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(load(&path), RendererMode::Cpu);
        }
    }

    #[cfg(desktop)]
    #[test]
    fn a_gpu_start_that_never_finished_puts_the_choice_back_to_cpu() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renderer.json");
        let guard = crate::gpu_start::guard_path(dir.path());
        save(&path, RendererMode::Gpu).unwrap();
        // No guard: the last start finished, or was refused with an error.
        assert_eq!(
            recover(&path, &guard, RendererMode::Gpu),
            (RendererMode::Gpu, false)
        );
        assert_eq!(load(&path), RendererMode::Gpu);

        std::fs::write(&guard, "").unwrap();
        assert_eq!(
            recover(&path, &guard, RendererMode::Gpu),
            (RendererMode::Cpu, true)
        );
        assert_eq!(load(&path), RendererMode::Cpu);
        assert!(!guard.exists(), "the next launch starts as chosen");
        assert_eq!(
            recover(&path, &guard, load(&path)),
            (RendererMode::Cpu, false)
        );

        // A choice that cannot be saved keeps its guard, and CPU mode with it.
        let unwritable = dir.path().join("missing").join("renderer.json");
        std::fs::write(dir.path().join("missing"), "").unwrap();
        std::fs::write(&guard, "").unwrap();
        assert_eq!(
            recover(&unwritable, &guard, RendererMode::Gpu),
            (RendererMode::Cpu, true)
        );
        assert!(guard.exists());
    }

    #[cfg(all(desktop, feature = "gpu-renderer"))]
    #[test]
    fn windows_draws_through_dx12_unless_wgpu_backend_names_another_api() {
        use slint::wgpu_30::wgpu::Backends;
        assert_eq!(gpu_backends(None, true), Backends::DX12);
        assert_eq!(gpu_backends(Some(Backends::VULKAN), true), Backends::VULKAN);
        assert_eq!(gpu_backends(None, false), Backends::all());
        assert_eq!(gpu_backends(Some(Backends::GL), false), Backends::GL);
    }
}
