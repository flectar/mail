//! Builds the painter that draws messages with the GPU, on a thread of its
//! own. Its pipelines take the graphics driver from a few hundred
//! milliseconds to several seconds, at every start and every return from the
//! tray, so the window doesn't wait for them. The CPU paints the messages that
//! open meanwhile.

use crate::{
    gpu_start,
    renderer::{self, GpuEmailRenderer},
};
use std::{cell::RefCell, rc::Weak};

/// Build the painter for the device the window draws with, unless it is there
/// or being built. Call it once the window's first frame is presented.
pub(crate) fn begin(renderer: Weak<RefCell<GpuEmailRenderer>>) {
    let Some(build) = renderer
        .upgrade()
        .and_then(|renderer| renderer.borrow_mut().begin_gpu_build())
    else {
        return;
    };
    let device = build.device.clone();
    let (sender, built) = tokio::sync::oneshot::channel();
    #[cfg(desktop)]
    let building = gpu_start::building();
    let spawned = std::thread::Builder::new()
        .name("gpu-build".into())
        .spawn(move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                renderer::build_vello(&device)
            }))
            .unwrap_or_else(|_| Err("GPU initialization panicked".into()));
            // Nobody waits for it any more once the app has ended. This thread
            // is then the last to hold the device, and giving it back is a
            // call into the driver too.
            drop(sender.send(built));
            drop(device);
            #[cfg(desktop)]
            drop(building);
        });
    if let Err(error) = spawned {
        eprintln!("could not start the GPU build: {error}");
    }
    let _ = slint::spawn_local(async move {
        let built = built
            .await
            .unwrap_or_else(|_| Err("the GPU build did not start".into()));
        let Some(owner) = renderer.upgrade() else {
            return;
        };
        let info = build.device.adapter_info();
        let in_use = owner.borrow_mut().finish_gpu_build(build, built);
        // Compiling the shaders leaves freed memory between the app's own.
        crate::memory::release_free_heap_when_idle();
        if !in_use {
            // The window was hidden, and may be back with another device.
            begin(renderer);
            return;
        }
        let error = owner.borrow().gpu_error();
        if let Some(error) = &error {
            eprintln!(
                "FLECTAR_RENDERER {}",
                serde_json::json!({
                    "event": "email_gpu_init_fallback", "slint": "femtovg-wgpu",
                    "blitz": "vello-cpu", "error": error,
                })
            );
        }
        eprintln!(
            "FLECTAR_RENDERER {}",
            serde_json::json!({
                "event": "gpu_ready", "wgpu_version": 30,
                "backend": format!("{:?}", info.backend), "adapter": info.name,
                "device_type": format!("{:?}", info.device_type),
                "wgpu_initialized": true, "instance_owner": "slint",
                "shared_device": true,
                "slint": "femtovg-wgpu",
                "blitz": if error.is_some() { "vello-cpu" } else { "vello-gpu" },
            })
        );
    });
}
