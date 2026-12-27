"""instrument.py MAIL : says how long each frame takes and what a rest leaves, and adds two other ways to rest."""
import sys
from pathlib import Path

root = Path(sys.argv[1]) / "crates/i-slint-backend-winit/renderer"


def edit(path, changes):
    text = path.read_text()
    for old, new in changes:
        assert text.count(old) == 1, (path.name, old, text.count(old))
        text = text.replace(old, new)
    path.write_text(text)


edit(root / "sw.rs", [(
    "        if let Some(outcome) = self.render_to_layer(width, height)? {\n            return Ok(outcome);\n        }\n",
    """        {
            let from = std::time::Instant::now();
            let outcome = self.render_to_layer(width, height)?;
            if let Some(outcome) = outcome {
                let skipped = matches!(outcome, DrawOutcome::Skipped);
                eprintln!("FRAME us={} skipped={skipped}", from.elapsed().as_micros());
                return Ok(outcome);
            }
        }
""")])
HIDDEN = "                    core::time::Duration::from_secs(1),\n                    move || {\n                        if let Some(adapter)"
if HIDDEN in (root.parent / "winitwindowadapter.rs").read_text():
    edit(root.parent / "winitwindowadapter.rs", [
        ("                let adapter = self.self_weak.clone();\n                self.after_hiding.start(\n",
         """                if std::env::var_os("PROBE_AT_ONCE").is_some() {
                    self.renderer.hidden();
                    return Ok(());
                }
                let adapter = self.self_weak.clone();
                self.after_hiding.start(
""")])
if (root / "sw/kept_surfaces.rs").exists():
    edit(root / "sw.rs", [
        ("            for spare in self.surfaces.spare() {\n", """            if std::env::var_os("PROBE_DROP").is_some() {
                self.surfaces.probe_drop();
                return !self.surfaces.is_empty();
            }
            for spare in self.surfaces.spare() {
                eprintln!("SPARE in_use={}", spare.surface.surface.is_in_use());
"""),
        ("                let volatile = IOSurfacePurgeabilityState::PurgeableVolatile.0;\n", """                let volatile = if std::env::var_os("PROBE_EMPTY").is_some() {
                    IOSurfacePurgeabilityState::PurgeableEmpty.0
                } else {
                    IOSurfacePurgeabilityState::PurgeableVolatile.0
                };
"""),
        ("            self.volatile = false;\n", "            self.volatile = false;\n            eprintln!(\"TAKEN before={before}\");\n"),
    ])
    edit(root / "sw/kept_surfaces.rs", [(
        "    /// The surfaces that aren't on screen.\n",
        "    pub fn probe_drop(&mut self) {\n        let spare = self.0.len().saturating_sub(1);\n        self.0.drain(..spare);\n    }\n\n    /// The surfaces that aren't on screen.\n")])

WINDOWS = "        if self.render_to_swap_chain(width, height)? {\n            return Ok(DrawOutcome::Success);\n        }\n"
edit(root / "sw.rs", [(WINDOWS, """        {
            let from = std::time::Instant::now();
            if self.render_to_swap_chain(width, height)? {
                eprintln!("FRAME us={} skipped=false", from.elapsed().as_micros());
                return Ok(DrawOutcome::Success);
            }
        }
""")])
FLUSH = "                unsafe { self.device.context.Flush() };\n"
if FLUSH in (root / "sw.rs").read_text():
    edit(root / "sw.rs", [(FLUSH, FLUSH + """                eprintln!("FREED");
""")])
    edit(root / "sw.rs", [("            presenter.release_staging();\n", """            let from = std::time::Instant::now();
            presenter.release_staging();
            eprintln!("RELEASED us={}", from.elapsed().as_micros());
""")])
    # Another way: every page of a new texture is touched once its first frame is presented.
    edit(root / "sw.rs", [
        ("                    let staging = self.create_staging()?;\n", "                    let staging = self.create_staging()?;\n                    MADE.set(true);\n"),
        ("    thread_local! {\n        static DEVICE:", "    thread_local! {\n        static MADE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };\n        static DEVICE:"),
        ("            if !self.presented {\n                self.presented = true;\n", """            if MADE.replace(false) && std::env::var_os("PROBE_TOUCH").is_some() {
                let from = std::time::Instant::now();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                unsafe {
                    self.device.context.Map(&staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))?;
                    let bytes = mapped.pData.cast::<u8>();
                    for at in (0..mapped.DepthPitch as usize).step_by(4096) {
                        let byte = bytes.add(at);
                        byte.write_volatile(byte.read_volatile());
                    }
                    self.device.context.Unmap(&staging, 0);
                }
                eprintln!("TOUCHED us={}", from.elapsed().as_micros());
            }
            if !self.presented {
                self.presented = true;
"""),
    ])
