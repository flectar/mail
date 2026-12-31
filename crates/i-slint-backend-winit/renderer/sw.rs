// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Delegate the rendering to the [`i_slint_renderer_software::SoftwareRenderer`]

use core::num::NonZeroU32;
use i_slint_core::graphics::Rgb8Pixel;
use i_slint_core::lengths::{LogicalRect, logical_size_from_api};
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::{DrawOutcome, RendererSealed};
pub use i_slint_renderer_software::SoftwareRenderer;
use i_slint_renderer_software::{PremultipliedRgbaColor, RepaintBufferType, TargetPixel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use winit::event_loop::ActiveEventLoop;

use super::WinitCompatibleRenderer;

mod coverage_blend;
mod kept_picture;
#[cfg(target_os = "macos")]
mod kept_surfaces;
mod opaque_blend;
mod opaque_copy;

pub struct WinitSoftwareRenderer {
    renderer: SoftwareRenderer,
    _context: RefCell<Option<softbuffer::Context<Arc<winit::window::Window>>>>,
    surface: RefCell<
        Option<softbuffer::Surface<Arc<winit::window::Window>, Arc<winit::window::Window>>>,
    >,
    kept: RefCell<kept_picture::KeptPicture>,
    /// What the last frame presented through softbuffer changed, each as x, y, width and height.
    changed: RefCell<Vec<[usize; 4]>>,
    /// Presents instead of softbuffer, whose GDI blits can tear.
    #[cfg(target_os = "windows")]
    swap_chain: RefCell<Option<dxgi::SwapChainPresenter>>,
    /// Whether the swap chain presents frames with their alpha, which it does for as long as
    /// the window lives. The window's erase handler reads it, which Windows may call while a
    /// frame is being presented.
    #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
    presents_alpha: core::cell::Cell<bool>,
    /// Presents instead of softbuffer, which draws and uploads the whole window every frame.
    #[cfg(target_os = "macos")]
    layer: RefCell<Option<iosurface::LayerPresenter>>,
}

#[repr(transparent)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct SoftBufferPixel(pub u32);

impl From<SoftBufferPixel> for PremultipliedRgbaColor {
    #[inline]
    fn from(pixel: SoftBufferPixel) -> Self {
        let v = pixel.0;
        PremultipliedRgbaColor {
            red: (v >> 16) as u8,
            green: (v >> 8) as u8,
            blue: v as u8,
            alpha: (v >> 24) as u8,
        }
    }
}

impl From<PremultipliedRgbaColor> for SoftBufferPixel {
    #[inline]
    fn from(pixel: PremultipliedRgbaColor) -> Self {
        Self(
            (pixel.alpha as u32) << 24
                | ((pixel.red as u32) << 16)
                | ((pixel.green as u32) << 8)
                | (pixel.blue as u32),
        )
    }
}

impl TargetPixel for SoftBufferPixel {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut x = PremultipliedRgbaColor::from(*self);
        x.blend(color);
        *self = x.into();
    }

    fn blend_slice(slice: &mut [Self], color: PremultipliedRgbaColor) {
        const OPAQUE: u32 = 0xff << 24;
        if color.alpha == u8::MAX {
            slice.fill(Self::from_rgb(color.red, color.green, color.blue));
        } else if slice.iter().fold(OPAQUE, |all, pixel| all & pixel.0) == OPAQUE {
            opaque_blend::blend_over_opaque(
                bytemuck::cast_slice_mut(slice),
                Self::from(color).0.to_ne_bytes(),
                color.alpha,
            );
        } else {
            for pixel in slice {
                pixel.blend(color);
            }
        }
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0xff000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    fn copy_rgb(slice: &mut [Self], rgb: &[[u8; 3]]) {
        opaque_copy::copy_rgb(bytemuck::cast_slice_mut(slice), rgb);
    }

    #[inline]
    fn blend_coverage_slice(
        slice: &mut [Self],
        coverage: &[u8],
        color: i_slint_core::Color,
        alpha: u8,
        _: i_slint_core::InternalToken,
    ) {
        coverage_blend::blend_coverage(
            bytemuck::cast_slice_mut(slice),
            coverage,
            [color.red(), color.green(), color.blue()],
            alpha,
        );
    }

    fn background() -> Self {
        Self(0)
    }
}

impl WinitSoftwareRenderer {
    pub fn new_suspended(
        shared_backend_data: &Rc<crate::SharedBackendData>,
    ) -> Result<Box<dyn WinitCompatibleRenderer>, PlatformError> {
        if shared_backend_data.requested_graphics_api.is_some() {
            return Err("The software renderer doesn't support a graphics API selection".into());
        }
        Ok(Box::new(Self {
            renderer: SoftwareRenderer::new(),
            _context: RefCell::new(None),
            surface: RefCell::new(None),
            kept: RefCell::new(kept_picture::KeptPicture::new()),
            changed: RefCell::default(),
            #[cfg(target_os = "windows")]
            swap_chain: RefCell::new(None),
            #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
            presents_alpha: core::cell::Cell::new(false),
            #[cfg(target_os = "macos")]
            layer: RefCell::new(None),
        }))
    }

    fn create_surface(
        &self,
        winit_window: Arc<winit::window::Window>,
    ) -> Result<(), PlatformError> {
        let context = softbuffer::Context::new(winit_window.clone())
            .map_err(|e| format!("Error creating softbuffer context: {e}"))?;

        let surface =
            softbuffer::Surface::new(&context, winit_window).map_err(|softbuffer_error| {
                format!("Error creating softbuffer surface: {softbuffer_error}")
            })?;

        *self._context.borrow_mut() = Some(context);
        *self.surface.borrow_mut() = Some(surface);
        *self.kept.borrow_mut() = kept_picture::KeptPicture::new();
        Ok(())
    }

    /// Renders and presents through the swap chain, if there is one. After a failed present,
    /// for example when the device was removed, a new swap chain takes over. GDI no longer
    /// draws into a window that a flip model swap chain presented to, so softbuffer only takes
    /// over when no frame was presented yet.
    #[cfg(target_os = "windows")]
    fn render_to_swap_chain(
        &self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<bool, PlatformError> {
        let mut swap_chain = self.swap_chain.borrow_mut();
        let Some(presenter) = swap_chain.as_mut() else { return Ok(false) };
        let Err(error) = presenter.render(&self.renderer, width, height) else {
            return Ok(true);
        };
        let winit_window = presenter.window().clone();
        let presented = presenter.presented();
        #[cfg(feature = "renderer-software-transparency")]
        let composed = presenter.composed();
        // A window takes one flip model swap chain at a time.
        *swap_chain = None;
        // One composition target too, which went with the presenter. The window counts on its
        // frames' alpha, which only another presenter of its kind keeps.
        #[cfg(feature = "renderer-software-transparency")]
        if composed {
            i_slint_core::debug_log!(
                "Slint: Presenting through DirectComposition failed, making a new swap chain: {error}"
            );
            let mut presenter = dxgi::SwapChainPresenter::new_composed(winit_window)
                .map_err(|e| format!("Error making a new DirectComposition swap chain: {e}"))?;
            presenter.render(&self.renderer, width, height).map_err(|e| {
                format!("Error presenting through a new DirectComposition swap chain: {e}")
            })?;
            *swap_chain = Some(presenter);
            return Ok(true);
        }
        if presented {
            i_slint_core::debug_log!(
                "Slint: Presenting through DXGI failed, making a new swap chain: {error}"
            );
            let mut presenter = dxgi::SwapChainPresenter::new(winit_window)
                .map_err(|e| format!("Error making a new DXGI swap chain: {e}"))?;
            presenter
                .render(&self.renderer, width, height)
                .map_err(|e| format!("Error presenting through a new DXGI swap chain: {e}"))?;
            *swap_chain = Some(presenter);
            return Ok(true);
        }
        i_slint_core::debug_log!(
            "Slint: Presenting through DXGI failed, drawing with GDI: {error}"
        );
        drop(swap_chain);
        self.create_surface(winit_window)?;
        self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        Ok(false)
    }

    /// Renders and presents through IOSurfaces, if they are in use. After an error softbuffer
    /// takes over.
    #[cfg(target_os = "macos")]
    fn render_to_layer(
        &self,
        window: &i_slint_core::api::Window,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<Option<DrawOutcome>, PlatformError> {
        let mut layer = self.layer.borrow_mut();
        let Some(presenter) = layer.as_mut() else { return Ok(None) };
        let keeps_alpha = || {
            i_slint_core::window::WindowInner::from_pub(window).window_item().is_some_and(|item| {
                crate::winitwindowadapter::WinitWindowAdapter::wants_transparent(item.as_pin_ref())
            })
        };
        let error = match presenter.render(&self.renderer, width, height, keeps_alpha) {
            Ok(true) => return Ok(Some(DrawOutcome::Success)),
            // The window server holds every surface, so the frame waits for the next redraw.
            Ok(false) => return Ok(Some(DrawOutcome::Skipped)),
            Err(error) => error,
        };
        i_slint_core::debug_log!(
            "Slint: Presenting through IOSurface failed, using softbuffer: {error}"
        );
        let winit_window = presenter.window().clone();
        *layer = None;
        drop(layer);
        self.create_surface(winit_window)?;
        self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        Ok(None)
    }
}

impl super::WinitCompatibleRenderer for WinitSoftwareRenderer {
    fn render(&self, window: &i_slint_core::api::Window) -> Result<DrawOutcome, PlatformError> {
        let size = window.size();

        let Some((width, height)) = size.width.try_into().ok().zip(size.height.try_into().ok())
        else {
            // Nothing to render
            return Ok(DrawOutcome::Success);
        };

        #[cfg(target_os = "windows")]
        if self.render_to_swap_chain(width, height)? {
            return Ok(DrawOutcome::Success);
        }

        #[cfg(target_os = "macos")]
        if let Some(outcome) = self.render_to_layer(window, width, height)? {
            return Ok(outcome);
        }

        let mut borrowed_surface = self.surface.borrow_mut();
        let Some(surface) = borrowed_surface.as_mut() else {
            // Nothing to render
            return Ok(DrawOutcome::Success);
        };

        let winit_window = surface.window().clone();

        surface
            .resize(width, height)
            .map_err(|e| format!("Error resizing softbuffer surface: {e}"))?;

        let mut target_buffer = surface
            .buffer_mut()
            .map_err(|e| format!("Error retrieving softbuffer rendering buffer: {e}"))?;

        let age = target_buffer.age();
        let kept = self.kept.borrow();
        let unseen = kept.begins_unseen();
        let draws_all = kept.draws_all(age);
        if draws_all {
            let all = logical_size_from_api(size.to_logical(window.scale_factor()));
            self.renderer.mark_dirty_region(LogicalRect::from_size(all).into());
        }
        self.renderer.set_repaint_buffer_type(match age {
            1 => RepaintBufferType::ReusedBuffer,
            2 => RepaintBufferType::SwappedBuffers,
            // Slint forgets what a frame into a new buffer drew, and draws the next one whole
            // too. The next one of a window that shows for the first time only presents this one.
            _ if draws_all => RepaintBufferType::ReusedBuffer,
            _ => RepaintBufferType::NewBuffer,
        });

        let region = if std::env::var_os("SLINT_LINE_BY_LINE").is_none() {
            let width = width.get() as usize;
            let (buffer, last_frame) = target_buffer.pixels_and_last_frame();
            let buffer: &mut [SoftBufferPixel] = bytemuck::cast_slice_mut(buffer);
            if let Some(last_frame) = last_frame {
                self.renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                self.renderer.render_after(
                    (bytemuck::cast_slice(last_frame), width),
                    &self.changed.borrow(),
                    buffer,
                    width,
                )
            } else {
                self.renderer.render(buffer, width)
            }
        } else {
            // SLINT_LINE_BY_LINE is set and this is a debug mode where we also render in a Rgb565Pixel
            struct FrameBuffer<'a> {
                buffer: &'a mut [u32],
                line: Vec<i_slint_renderer_software::Rgb565Pixel>,
            }
            impl i_slint_renderer_software::LineBufferProvider for FrameBuffer<'_> {
                type TargetPixel = i_slint_renderer_software::Rgb565Pixel;
                fn process_line(
                    &mut self,
                    line: usize,
                    range: core::ops::Range<usize>,
                    render_fn: impl FnOnce(&mut [Self::TargetPixel]),
                ) {
                    let line_begin = line * self.line.len();
                    let sub = &mut self.line[..range.len()];
                    render_fn(sub);
                    for (dst, src) in self.buffer[line_begin..][range].iter_mut().zip(sub) {
                        let p = Rgb8Pixel::from(*src);
                        *dst =
                            0xff000000 | ((p.r as u32) << 16) | ((p.g as u32) << 8) | (p.b as u32);
                    }
                }
            }
            self.renderer.render_by_line(FrameBuffer {
                buffer: &mut target_buffer,
                line: vec![Default::default(); width.get() as usize],
            })
        };

        let everything = region.iter().any(|(pos, size)| {
            (pos.x, pos.y) == (0, 0) && (size.width, size.height) == (width.get(), height.get())
        });
        let damage = if unseen {
            kept.drawn_unseen(everything);
            Vec::new()
        } else if kept.drawn(everything) {
            vec![softbuffer::Rect { x: 0, y: 0, width, height }]
        } else {
            region
                .iter()
                .filter_map(|(pos, size)| {
                    Some(softbuffer::Rect {
                        x: pos.x as u32,
                        y: pos.y as u32,
                        width: NonZeroU32::new(size.width)?,
                        height: NonZeroU32::new(size.height)?,
                    })
                })
                .collect::<Vec<_>>()
        };
        // Presenting nothing of a frame nobody sees still keeps the buffer for the next one.
        if unseen || !damage.is_empty() {
            *self.changed.borrow_mut() = region
                .iter()
                .map(|(pos, size)| [pos.x, pos.y, size.width as i32, size.height as i32])
                .map(|rect| rect.map(|value| value as usize))
                .collect();
            winit_window.pre_present_notify();
            target_buffer
                .present_with_damage(&damage)
                .map_err(|e| format!("Error presenting softbuffer buffer: {e}"))?;
        }
        Ok(DrawOutcome::Success)
    }

    fn as_core_renderer(&self) -> &dyn i_slint_core::renderer::Renderer {
        &self.renderer
    }

    #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
    fn presentation_may_use_transparency(&self) -> bool {
        self.presents_alpha.get()
    }

    // Softbuffer ignores the alpha.
    #[cfg(all(target_os = "macos", feature = "renderer-software-transparency"))]
    fn presentation_may_use_transparency(&self) -> bool {
        self.layer.borrow().is_some()
    }

    #[cfg(all(target_os = "macos", feature = "renderer-software-transparency"))]
    fn set_transparent(&self, transparent: bool) -> Result<(), PlatformError> {
        if let Some(presenter) = self.layer.borrow_mut().as_mut() {
            presenter.set_alpha(transparent);
        }
        Ok(())
    }

    fn occluded(&self, occluded: bool) {
        // On X11 and Windows, what the window shows is completely cleared when the window is
        // hidden and the buffer age doesn't respect that, so present all of the buffer again, or
        // clean the partial rendering cache without softbuffer
        if !self.present_again() {
            self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        }
        // A minimized or covered window doesn't need its window-sized buffers. The next frame
        // makes them again.
        #[cfg(target_os = "macos")]
        if occluded && let Some(presenter) = self.layer.borrow_mut().as_mut() {
            presenter.release_buffers();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = occluded;
    }

    fn present_again(&self) -> bool {
        self.kept.borrow().discard();
        self.surface.borrow().is_some()
    }

    #[cfg(all(unix, not(target_vendor = "apple"), feature = "x11"))]
    fn draw_unseen(&self) -> bool {
        self.kept.borrow().draw_unseen();
        true
    }

    #[cfg(target_os = "macos")]
    fn hidden(&self) {
        if let Some(presenter) = self.layer.borrow_mut().as_mut() {
            presenter.release_picture();
        }
    }

    fn resume(
        &self,
        active_event_loop: &ActiveEventLoop,
        window_attributes: winit::window::WindowAttributes,
        _window_adapter_weak: std::rc::Weak<crate::winitwindowadapter::WinitWindowAdapter>,
    ) -> Result<Arc<winit::window::Window>, PlatformError> {
        // The window's attributes can't say whether it stands on what is behind it: every Slint
        // window on Windows is made a transparent one, unless it has a native menu bar. Its
        // background can.
        #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
        let translucent = window_attributes.transparent
            && _window_adapter_weak.upgrade().is_some_and(|adapter| {
                use i_slint_core::window::WindowAdapter as _;
                i_slint_core::window::WindowInner::from_pub(adapter.window())
                    .window_item()
                    .is_some_and(|item| !item.as_pin_ref().background().is_opaque())
            });
        #[cfg(all(target_os = "macos", feature = "renderer-software-transparency"))]
        let translucent = window_attributes.transparent;
        #[cfg(target_os = "windows")]
        prepare();
        let winit_window =
            active_event_loop.create_window(window_attributes).map_err(|winit_os_error| {
                PlatformError::from(format!(
                    "Error creating native window for software rendering: {winit_os_error}"
                ))
            })?;
        let winit_window = Arc::new(winit_window);

        // A window whose background isn't opaque presents with its alpha, as the GPU renderers'
        // surfaces do: what is behind the window shows through the pixels that aren't opaque.
        // The choice is made with the window and holds for as long as it lives, so a window
        // that is to stand on what is behind it has its background clear by now. Every other
        // window, and this one where composing doesn't work, presents opaque frames through
        // its own swap chain below.
        #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
        if translucent && std::env::var_os("SLINT_SOFTWARE_GDI").is_none() {
            match dxgi::SwapChainPresenter::new_composed(winit_window.clone()) {
                Ok(presenter) => {
                    *self.swap_chain.borrow_mut() = Some(presenter);
                    self.presents_alpha.set(true);
                    return Ok(winit_window);
                }
                Err(error) => {
                    i_slint_core::debug_log!(
                        "Slint: Presenting through DirectComposition is unavailable: {error}"
                    )
                }
            }
        }

        // Like Firefox's software WebRender, present through Direct3D 11 where it works and
        // fall back to GDI, which SLINT_SOFTWARE_GDI also selects.
        #[cfg(target_os = "windows")]
        if std::env::var_os("SLINT_SOFTWARE_GDI").is_none() {
            match dxgi::SwapChainPresenter::new(winit_window.clone()) {
                Ok(presenter) => {
                    *self.swap_chain.borrow_mut() = Some(presenter);
                    return Ok(winit_window);
                }
                Err(error) => {
                    i_slint_core::debug_log!(
                        "Slint: Presenting through DXGI is unavailable: {error}"
                    )
                }
            }
        }

        // SLINT_SOFTWARE_CGIMAGE presents through softbuffer, as before.
        #[cfg(target_os = "macos")]
        if std::env::var_os("SLINT_SOFTWARE_CGIMAGE").is_none() {
            match iosurface::LayerPresenter::new(winit_window.clone()) {
                #[allow(unused_mut)]
                Ok(mut presenter) => {
                    #[cfg(feature = "renderer-software-transparency")]
                    presenter.set_alpha(translucent);
                    *self.layer.borrow_mut() = Some(presenter);
                    return Ok(winit_window);
                }
                Err(error) => {
                    i_slint_core::debug_log!(
                        "Slint: Presenting through IOSurface is unavailable: {error}"
                    )
                }
            }
        }

        self.create_surface(winit_window.clone())?;

        Ok(winit_window)
    }

    fn release_spare_frames(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Ok(mut layer) = self.layer.try_borrow_mut()
            && let Some(presenter) = layer.as_mut()
        {
            return presenter.release_spare_surfaces();
        }
        #[cfg(target_os = "windows")]
        if let Ok(mut swap_chain) = self.swap_chain.try_borrow_mut()
            && let Some(presenter) = swap_chain.as_mut()
        {
            presenter.release_staging();
            return true;
        }
        self.kept.borrow().give_back();
        self.surface
            .try_borrow_mut()
            .is_ok_and(|mut surface| surface.as_mut().is_some_and(|s| s.release_spare_memory()))
    }

    fn suspend(&self) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        drop(self.swap_chain.borrow_mut().take());
        #[cfg(all(target_os = "windows", feature = "renderer-software-transparency"))]
        self.presents_alpha.set(false);
        #[cfg(target_os = "macos")]
        drop(self.layer.borrow_mut().take());
        drop(self.surface.borrow_mut().take());
        drop(self._context.borrow_mut().take());
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod iosurface {
    //! Presents software rendered frames through IOSurfaces on a Core Animation layer.
    //!
    //! Softbuffer copies each frame into a new CGImage, which the window server uploads whole,
    //! and reports no buffer age, so Slint draws the whole window for every frame. Here Slint
    //! draws straight into an IOSurface that the window server reads without a copy, as
    //! Chromium's software output on macOS does. Only the damage is drawn: what else the
    //! surface lacks is copied from the one on screen first.

    use core::num::NonZeroU32;
    use i_slint_renderer_software::{RepaintBufferType, SoftwareRenderer};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint};
    use objc2_core_graphics::kCGColorSpaceSRGB;
    use objc2_io_surface::{
        IOSurfaceLockOptions, IOSurfacePurgeabilityState, IOSurfaceRef, kIOSurfaceBytesPerElement,
        kIOSurfaceColorSpace, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
    };
    use objc2_quartz_core::{CALayer, CATransaction, kCAGravityTopLeft};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::sync::Arc;

    use super::SoftBufferPixel;
    use super::kept_surfaces::{KeptSurfaces, Rect, damage, set_bits};

    pub struct LayerPresenter {
        window: Arc<winit::window::Window>,
        root_layer: Retained<CALayer>,
        layer: Retained<CALayer>,
        size: (usize, usize),
        surfaces: KeptSurfaces<Surface>,
        /// Set in every pixel drawn: the alpha of a frame whose own is ignored, or nothing.
        opaque: u32,
    }

    struct Surface {
        surface: CFRetained<IOSurfaceRef>,
        /// The system may take its memory while the window rests.
        volatile: bool,
    }

    impl LayerPresenter {
        pub fn new(window: Arc<winit::window::Window>) -> Result<Self, String> {
            let handle = window.window_handle().map_err(|e| e.to_string())?;
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                return Err("not an AppKit window".into());
            };
            // SAFETY: the handle holds a valid `NSView`, which is used on the main thread.
            let view: &AnyObject = unsafe { handle.ns_view.cast().as_ref() };
            let _: () = unsafe { msg_send![view, setWantsLayer: Bool::YES] };
            let root_layer: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
            let root_layer = root_layer.ok_or("the view has no layer")?;

            // A sublayer set up as softbuffer's, so that frames are placed the same way.
            let layer = CALayer::new();
            layer.setAnchorPoint(CGPoint::new(0.0, 0.0));
            layer.setGeometryFlipped(true);
            layer.setContentsGravity(unsafe { kCAGravityTopLeft });
            root_layer.addSublayer(&layer);
            Ok(Self {
                window,
                root_layer,
                layer,
                size: (0, 0),
                surfaces: KeptSurfaces::new(),
                opaque: 0xff00_0000,
            })
        }

        /// Whether frames keep their alpha, so that the window shows through the pixels that
        /// aren't opaque.
        pub fn set_alpha(&mut self, alpha: bool) {
            let opaque = if alpha { 0 } else { 0xff00_0000 };
            if core::mem::replace(&mut self.opaque, opaque) != opaque {
                // The surfaces no longer hold the alpha that was drawn.
                self.surfaces.clear();
            }
        }

        pub fn window(&self) -> &Arc<winit::window::Window> {
            &self.window
        }

        /// Frees the surfaces, except the one the layer shows.
        pub fn release_buffers(&mut self) {
            self.surfaces.clear();
        }

        /// Frees the one the layer shows as well. The next frame is drawn whole.
        pub fn release_picture(&mut self) {
            self.surfaces.clear();
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            // SAFETY: a layer may have no contents.
            unsafe { self.layer.setContents(None) };
            CATransaction::commit();
        }

        /// Lets the system take the memory of the surfaces that aren't on screen, which the next
        /// frames only save time with. One that the window server still holds stays. Returns
        /// whether the next frame takes such a surface again, which it does once there is any.
        pub fn release_spare_surfaces(&mut self) -> bool {
            for spare in self.surfaces.spare() {
                if !spare.surface.surface.is_in_use() {
                    spare.surface.make_volatile();
                }
            }
            !self.surfaces.is_empty()
        }

        /// Returns false when the frame waits for the next redraw, because the window server
        /// holds every surface.
        ///
        /// Asks `keeps_alpha` once the frame is drawn, because the parts of the window that a
        /// frame creates can change the window's background.
        pub fn render(
            &mut self,
            renderer: &SoftwareRenderer,
            width: NonZeroU32,
            height: NonZeroU32,
            keeps_alpha: impl FnOnce() -> bool,
        ) -> Result<bool, String> {
            let size = (width.get() as usize, height.get() as usize);
            if size != self.size {
                self.size = size;
                self.surfaces.clear();
            }
            let mut whole = self.surfaces.is_empty();
            // Nothing is drawn without a surface, so Slint keeps what changed.
            let Some(mut next) =
                self.surfaces.take(size, |s| s.surface.is_in_use(), || Surface::new(size))?
            else {
                return Ok(false);
            };
            if next.surface.take_back(size)? {
                next.stale = vec![[0, 0, size.0, size.1]];
            }

            let mut target =
                Locked::new(&next.surface.surface, IOSurfaceLockOptions::empty(), size)?;
            if whole {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            } else {
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            }
            let stride = target.stride;
            let pixels = bytemuck::cast_slice_mut::<u32, SoftBufferPixel>(target.pixels_mut());
            let mut region = if whole || next.stale.is_empty() {
                renderer.render(pixels, stride)
            } else {
                let shown = self.surfaces.shown().ok_or("no surface is on screen")?;
                // The window server reads it at the same time.
                let shown = Locked::new(&shown.surface, IOSurfaceLockOptions::ReadOnly, size)?;
                let last_frame = (bytemuck::cast_slice(shown.pixels()), shown.stride);
                renderer.render_after(last_frame, &next.stale, pixels, stride)
            };
            if cfg!(feature = "renderer-software-transparency") {
                let opaque = self.opaque;
                self.set_alpha(keeps_alpha());
                if self.opaque != opaque && !whole {
                    // What was copied from the surface on screen lacks the alpha it was drawn with.
                    renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                    region = renderer.render(
                        bytemuck::cast_slice_mut::<u32, SoftBufferPixel>(target.pixels_mut()),
                        stride,
                    );
                    whole = true;
                }
            }
            let mut damage: Vec<Rect> =
                damage(region.iter().map(|(at, size)| (at.x, at.y, size.width, size.height)), size);
            if damage.is_empty() {
                drop(target);
                // A new surface with nothing in it isn't kept.
                if !whole {
                    self.surfaces.put_back(next);
                }
                return Ok(true);
            }
            if whole {
                damage = vec![[0, 0, size.0, size.1]];
            }
            set_bits(target.pixels_mut(), stride, &damage, self.opaque);
            drop(target);

            self.window.pre_present_notify();
            // A change of the layer's contents or geometry fades in a quarter second by default.
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.layer.setFrame(self.root_layer.bounds());
            self.layer.setContentsScale(self.root_layer.contentsScale());
            let contents: &AnyObject = AsRef::<CFType>::as_ref(&*next.surface.surface).as_ref();
            // SAFETY: an IOSurface is valid layer contents.
            unsafe { self.layer.setContents(Some(contents)) };
            CATransaction::commit();
            self.surfaces.presented(next, &damage);
            Ok(true)
        }
    }

    impl Drop for LayerPresenter {
        fn drop(&mut self) {
            self.layer.removeFromSuperlayer();
        }
    }

    impl Surface {
        fn new((width, height): (usize, usize)) -> Result<Self, String> {
            let number = |value: usize| CFNumber::new_isize(value as isize);
            // SAFETY: the keys are constants of IOSurface.framework.
            let keys: [&CFString; 4] = unsafe {
                [
                    kIOSurfaceWidth,
                    kIOSurfaceHeight,
                    kIOSurfaceBytesPerElement,
                    kIOSurfacePixelFormat,
                ]
            };
            // 'BGRA': the bytes of softbuffer's 0xAARRGGBB pixels in memory.
            let values = [number(width), number(height), number(4), number(0x4247_5241)];
            let values: Vec<&CFNumber> = values.iter().map(|v| &**v).collect();
            let properties = CFDictionary::from_slices(&keys, &values);
            // SAFETY: the properties are those of a single plane surface.
            let surface = unsafe { IOSurfaceRef::new(properties.as_opaque()) }
                .ok_or("Error creating an IOSurface")?;
            // Slint's colours are sRGB, and softbuffer's DeviceRGB images are shown as sRGB.
            // An untagged surface reaches a wide gamut screen unconverted, which makes its
            // colours more saturated there.
            // SAFETY: the key and the colour space name are constants of IOSurface and
            // Core Graphics.
            unsafe { surface.set_value(kIOSurfaceColorSpace, kCGColorSpaceSRGB) };
            Ok(Self { surface, volatile: false })
        }

        fn make_volatile(&mut self) {
            if !self.volatile {
                let volatile = IOSurfacePurgeabilityState::PurgeableVolatile.0;
                // SAFETY: no old state is asked for.
                self.volatile =
                    unsafe { self.surface.set_purgeable(volatile, core::ptr::null_mut()) } == 0;
            }
        }

        /// Makes sure the system leaves its memory alone, before it is drawn into. Returns whether
        /// the picture in it is gone.
        fn take_back(&mut self, size: (usize, usize)) -> Result<bool, String> {
            if !self.volatile {
                return Ok(false);
            }
            let mut before = 0;
            let kept = IOSurfacePurgeabilityState::PurgeableNonVolatile.0;
            // SAFETY: `before` is valid for the call.
            if unsafe { self.surface.set_purgeable(kept, &mut before) } != 0 {
                *self = Self::new(size)?;
                return Ok(true);
            }
            self.volatile = false;
            Ok(before == IOSurfacePurgeabilityState::PurgeableEmpty.0)
        }
    }

    /// A surface's pixels, for as long as it is locked.
    struct Locked<'a> {
        surface: &'a IOSurfaceRef,
        options: IOSurfaceLockOptions,
        /// Pixels in a row.
        stride: usize,
        length: usize,
    }

    impl<'a> Locked<'a> {
        fn new(
            surface: &'a IOSurfaceRef,
            options: IOSurfaceLockOptions,
            (width, height): (usize, usize),
        ) -> Result<Self, String> {
            let stride = surface.bytes_per_row() / core::mem::size_of::<SoftBufferPixel>();
            let length = stride * height;
            if surface.width() != width
                || surface.height() != height
                || stride < width
                || surface.alloc_size() < length * core::mem::size_of::<SoftBufferPixel>()
            {
                return Err("The IOSurface doesn't fit the frame".into());
            }
            // SAFETY: no seed is asked for.
            if unsafe { surface.lock(options, core::ptr::null_mut()) } != 0 {
                return Err("Error locking an IOSurface".into());
            }
            Ok(Self { surface, options, stride, length })
        }

        fn pixels(&self) -> &[u32] {
            // SAFETY: the locked surface holds `length` pixels at its base address.
            unsafe {
                core::slice::from_raw_parts(
                    self.surface.base_address().as_ptr().cast::<u32>(),
                    self.length,
                )
            }
        }

        fn pixels_mut(&mut self) -> &mut [u32] {
            debug_assert!(!self.options.contains(IOSurfaceLockOptions::ReadOnly));
            // SAFETY: as above, and only this one draws into a surface that nobody reads.
            unsafe {
                core::slice::from_raw_parts_mut(
                    self.surface.base_address().as_ptr().cast::<u32>(),
                    self.length,
                )
            }
        }
    }

    impl Drop for Locked<'_> {
        fn drop(&mut self) {
            // SAFETY: locked in `new` with the same options.
            unsafe { self.surface.unlock(self.options, core::ptr::null_mut()) };
        }
    }
}

/// Starts to make what the windows present with, unless it is there or being made already.
#[cfg(target_os = "windows")]
pub(crate) fn prepare() {
    if std::env::var_os("SLINT_SOFTWARE_GDI").is_none() {
        dxgi::prepare_device();
    }
}

#[cfg(target_os = "windows")]
mod dxgi {
    //! Presents software rendered frames through a DXGI flip model swap chain.
    //!
    //! GDI blits into the surface that DWM composes from, with nothing that marks the end of a
    //! frame, so a composition can show the top of a new frame over the bottom of the previous
    //! one. A flip model present hands DWM whole frames instead. As Chromium's software output
    //! does, the frame is drawn into a CPU readable staging texture of a WARP device, which
    //! needs no graphics driver, and the damage is copied into the swap chain.

    use core::num::NonZeroU32;
    use i_slint_core::api::{PhysicalPosition, PhysicalSize};
    use i_slint_renderer_software::{RepaintBufferType, SoftwareRenderer};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HMODULE, HWND, RECT};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_MAP_READ_WRITE, D3D11_MAPPED_SUBRESOURCE,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice,
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    #[cfg(feature = "renderer-software-transparency")]
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
    };
    #[cfg(feature = "renderer-software-transparency")]
    use windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_PREMULTIPLIED;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    #[cfg(feature = "renderer-software-transparency")]
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT,
        DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter,
        IDXGIDevice3, IDXGIFactory2, IDXGIOutput, IDXGISwapChain1,
    };
    use windows::core::{Error, Interface, Result};

    use super::SoftBufferPixel;

    /// The WARP device and DXGI factory, which all windows share, as in Chromium's software
    /// output.
    struct Device {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        factory: IDXGIFactory2,
    }

    thread_local! {
        static DEVICE: RefCell<Weak<Device>> = const { RefCell::new(Weak::new()) };
        static PREPARED: RefCell<Option<JoinHandle<Option<Device>>>> = const { RefCell::new(None) };
    }

    /// Starts to make the device that the first window needs, on a thread of its
    /// own, as both take several milliseconds. [`Device::shared`] waits for it. Without the
    /// thread, or if it fails, the device is made there.
    pub fn prepare_device() {
        if DEVICE.with_borrow(|shared| shared.strong_count() > 0) {
            return;
        }
        PREPARED.with_borrow_mut(|prepared| {
            if prepared.is_none() {
                *prepared = std::thread::Builder::new()
                    .name("slint-d3d11-device".into())
                    .spawn(|| Device::new().ok())
                    .ok();
            }
        });
    }

    impl Device {
        /// The shared device, made again when there is none or it was removed.
        fn shared() -> Result<Rc<Self>> {
            let prepared = PREPARED.take().and_then(|thread| thread.join().ok().flatten());
            DEVICE.with_borrow_mut(|shared| {
                if let Some(device) = shared.upgrade()
                    && device.works()
                {
                    return Ok(device);
                }
                let device = match prepared.filter(Self::works) {
                    Some(device) => device,
                    None => Self::new()?,
                };
                let device = Rc::new(device);
                *shared = Rc::downgrade(&device);
                Ok(device)
            })
        }

        fn works(&self) -> bool {
            unsafe { self.device.GetDeviceRemovedReason() }.is_ok()
        }

        /// A device for one thread at a time, which need not be the one that made it.
        fn new() -> Result<Self> {
            let mut device = None;
            let mut context = None;
            unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_SINGLETHREADED | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }
            let (Some(device), Some(context)) = (device, context) else {
                return Err(Error::empty());
            };
            let factory = unsafe { CreateDXGIFactory1()? };
            Ok(Self { device, context, factory })
        }
    }

    pub struct SwapChainPresenter {
        window: Arc<winit::window::Window>,
        device: Rc<Device>,
        swap_chain: IDXGISwapChain1,
        size: (u32, u32),
        /// Frames are drawn into it, and the damage is copied from it. None while the window
        /// rests.
        staging: Option<ID3D11Texture2D>,
        /// It holds the whole last frame, not only what was drawn since it was made.
        staging_is_whole: bool,
        /// The swap chain's buffers are new, so the next present covers the whole frame.
        present_whole_frame: bool,
        presented: bool,
        /// Shows the swap chain over the window with its alpha, where the window's own swap
        /// chain presents opaque frames.
        #[cfg(feature = "renderer-software-transparency")]
        composition: Option<Composition>,
    }

    /// The visual tree that shows a swap chain over a window. DirectComposition shows it for
    /// as long as these live.
    #[cfg(feature = "renderer-software-transparency")]
    struct Composition {
        _device: IDCompositionDevice,
        _target: IDCompositionTarget,
        _visual: IDCompositionVisual,
    }

    impl SwapChainPresenter {
        pub fn new(window: Arc<winit::window::Window>) -> Result<Self> {
            let hwnd = match window.window_handle().map(|handle| handle.as_raw()) {
                Ok(RawWindowHandle::Win32(handle)) => {
                    HWND(handle.hwnd.get() as *mut core::ffi::c_void)
                }
                _ => return Err(Error::empty()),
            };
            let device = Device::shared()?;
            let size = window.inner_size();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.width.max(1),
                Height: size.height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap_chain = unsafe {
                device.factory.CreateSwapChainForHwnd(
                    &device.device,
                    hwnd,
                    &desc,
                    None,
                    None::<&IDXGIOutput>,
                )?
            };
            // As wgpu does, keep DXGI from handling Alt+Enter and the window's messages.
            unsafe {
                device.factory.MakeWindowAssociation(
                    hwnd,
                    DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER,
                )?
            };
            Ok(Self {
                window,
                device,
                swap_chain,
                size: (desc.Width, desc.Height),
                staging: None,
                staging_is_whole: false,
                present_whole_frame: true,
                presented: false,
                #[cfg(feature = "renderer-software-transparency")]
                composition: None,
            })
        }

        /// A presenter whose frames keep their alpha, so that what is behind the window shows
        /// through the pixels that aren't opaque. A window's own swap chain has no alpha, so
        /// this one is made for composition and DirectComposition shows it over the window, as
        /// in Qt's Direct3D backend, in Chromium's software output and in wgpu, which presents
        /// the GPU renderers' frames this way. Under it lies the window's own surface, which
        /// the window adapter keeps transparent.
        #[cfg(feature = "renderer-software-transparency")]
        pub fn new_composed(window: Arc<winit::window::Window>) -> Result<Self> {
            let hwnd = match window.window_handle().map(|handle| handle.as_raw()) {
                Ok(RawWindowHandle::Win32(handle)) => {
                    HWND(handle.hwnd.get() as *mut core::ffi::c_void)
                }
                _ => return Err(Error::empty()),
            };
            let device = Device::shared()?;
            let size = window.inner_size();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.width.max(1),
                Height: size.height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                // The only scaling a swap chain for composition takes. DirectComposition shows
                // its pixels as they are.
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                // The software renderer's pixels are premultiplied.
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap_chain = unsafe {
                device.factory.CreateSwapChainForComposition(
                    &device.device,
                    &desc,
                    None::<&IDXGIOutput>,
                )?
            };
            // The visual tree holds nothing that DirectComposition draws itself, so it needs
            // no device to draw with.
            let composition: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(None::<&IDXGIDevice>)? };
            let target = unsafe { composition.CreateTargetForHwnd(hwnd, true)? };
            let visual = unsafe { composition.CreateVisual()? };
            unsafe {
                visual.SetContent(&swap_chain)?;
                target.SetRoot(&visual)?;
                composition.Commit()?;
            }
            let mut presenter = Self {
                window,
                device,
                swap_chain,
                size: (desc.Width, desc.Height),
                staging: None,
                staging_is_whole: false,
                present_whole_frame: true,
                presented: false,
                composition: Some(Composition {
                    _device: composition,
                    _target: target,
                    _visual: visual,
                }),
            };
            presenter.present_clear()?;
            Ok(presenter)
        }

        /// Presents a first frame that is clear all over, through which the window shows what
        /// is behind it until it has drawn. A window counts on its frames' alpha from here
        /// on, so a swap chain that can't present is found out now, while the window's own
        /// swap chain can still take its place.
        #[cfg(feature = "renderer-software-transparency")]
        fn present_clear(&mut self) -> Result<()> {
            let staging = self.create_staging()?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.device.context.Map(&staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))?
            };
            // SAFETY: the mapping holds `DepthPitch` bytes and stays valid until the `Unmap`
            // below.
            unsafe { mapped.pData.cast::<u8>().write_bytes(0, mapped.DepthPitch as usize) };
            unsafe { self.device.context.Unmap(&staging, 0) };
            let back_buffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
            unsafe { self.device.context.CopyResource(&back_buffer, &staging) };
            drop(back_buffer);
            let parameters = DXGI_PRESENT_PARAMETERS::default();
            unsafe { self.swap_chain.Present1(0, DXGI_PRESENT(0), &parameters) }.ok()?;
            self.presented = true;
            i_slint_core::debug_log!("Slint: Presenting software frames through DXGI");
            i_slint_core::debug_log!(
                "Slint: The frames keep their alpha through DirectComposition"
            );
            Ok(())
        }

        /// Whether the frames keep their alpha.
        #[cfg(feature = "renderer-software-transparency")]
        pub fn composed(&self) -> bool {
            self.composition.is_some()
        }

        pub fn window(&self) -> &Arc<winit::window::Window> {
            &self.window
        }

        /// Frees the staging texture, which only frames that are drawn need: the swap chain holds
        /// what is shown.
        pub fn release_staging(&mut self) {
            if self.staging.take().is_some() {
                self.staging_is_whole = false;
                // Direct3D lets go of it with the context's next work, which is far away now, and
                // WARP then keeps its memory for another texture until it is told not to.
                unsafe { self.device.context.Flush() };
                if let Ok(device) = self.device.device.cast::<IDXGIDevice3>() {
                    unsafe { device.Trim() };
                }
            }
        }

        /// Whether a frame was presented, after which GDI no longer draws into the window.
        pub fn presented(&self) -> bool {
            self.presented
        }

        pub fn render(
            &mut self,
            renderer: &SoftwareRenderer,
            width: NonZeroU32,
            height: NonZeroU32,
        ) -> Result<()> {
            let size = (width.get(), height.get());
            if size != self.size {
                self.staging = None;
                self.staging_is_whole = false;
                unsafe {
                    self.swap_chain.ResizeBuffers(
                        0,
                        size.0,
                        size.1,
                        DXGI_FORMAT_UNKNOWN,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?
                };
                self.size = size;
                self.present_whole_frame = true;
            }
            let staging = match &self.staging {
                Some(staging) => staging.clone(),
                None => {
                    let staging = self.create_staging()?;
                    self.staging = Some(staging.clone());
                    staging
                }
            };
            // Slint covers what it draws over, so the damage of a frame can be drawn into a
            // staging texture that holds nothing else. Presenting the whole frame takes all of it.
            let draw_whole_frame = self.present_whole_frame && !self.staging_is_whole;
            renderer.set_repaint_buffer_type(if draw_whole_frame {
                RepaintBufferType::NewBuffer
            } else {
                RepaintBufferType::ReusedBuffer
            });

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.device.context.Map(&staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))?
            };
            let stride = mapped.RowPitch as usize / core::mem::size_of::<SoftBufferPixel>();
            let length = stride * size.1 as usize;
            // A 2D texture's depth pitch spans all of its rows.
            if (mapped.DepthPitch as usize) < length * core::mem::size_of::<SoftBufferPixel>()
                || stride < size.0 as usize
            {
                unsafe { self.device.context.Unmap(&staging, 0) };
                return Err(Error::empty());
            }
            // SAFETY: the mapping holds `DepthPitch` bytes, at least `length` pixels, and stays
            // valid until the `Unmap` below.
            let pixels = unsafe {
                core::slice::from_raw_parts_mut(mapped.pData.cast::<SoftBufferPixel>(), length)
            };
            let region = renderer.render(pixels, stride);
            unsafe { self.device.context.Unmap(&staging, 0) };
            self.staging_is_whole |= draw_whole_frame;

            let mut dirty = damage(region.iter(), size);
            if dirty.is_empty() && !self.present_whole_frame {
                return Ok(());
            }
            if self.present_whole_frame {
                dirty = vec![RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 }];
            }
            let back_buffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
            for rect in &dirty {
                let source = D3D11_BOX {
                    left: rect.left as u32,
                    top: rect.top as u32,
                    front: 0,
                    right: rect.right as u32,
                    bottom: rect.bottom as u32,
                    back: 1,
                };
                unsafe {
                    self.device.context.CopySubresourceRegion(
                        &back_buffer,
                        0,
                        source.left,
                        source.top,
                        0,
                        &staging,
                        0,
                        Some(&source),
                    )
                };
            }
            drop(back_buffer);

            // With two flip model buffers, DXGI copies the previous frame's dirty rectangles into
            // this buffer, so the parts outside the current ones are up to date. A whole frame is
            // presented without rectangles.
            let parameters = DXGI_PRESENT_PARAMETERS {
                DirtyRectsCount: if self.present_whole_frame { 0 } else { dirty.len() as u32 },
                pDirtyRects: if self.present_whole_frame {
                    core::ptr::null_mut()
                } else {
                    dirty.as_mut_ptr()
                },
                pScrollRect: core::ptr::null_mut(),
                pScrollOffset: core::ptr::null_mut(),
            };
            let result = unsafe { self.swap_chain.Present1(0, DXGI_PRESENT(0), &parameters) };
            result.ok()?;
            // A hidden window's present isn't shown, so the first one after it covers the
            // whole frame.
            self.present_whole_frame = result == DXGI_STATUS_OCCLUDED;
            if !self.presented {
                self.presented = true;
                i_slint_core::debug_log!("Slint: Presenting software frames through DXGI");
            }
            Ok(())
        }

        fn create_staging(&self) -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.size.0,
                Height: self.size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            unsafe { self.device.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
            staging.ok_or_else(Error::empty)
        }
    }

    /// The rendered region as rectangles in the swap chain's pixels, cut to its size because
    /// Direct3D skips a copy that reaches past it.
    fn damage(
        region: impl Iterator<Item = (PhysicalPosition, PhysicalSize)>,
        (width, height): (u32, u32),
    ) -> Vec<RECT> {
        region
            .map(|(origin, size)| RECT {
                left: origin.x.clamp(0, width as i32),
                top: origin.y.clamp(0, height as i32),
                right: (origin.x + size.width as i32).clamp(0, width as i32),
                bottom: (origin.y + size.height as i32).clamp(0, height as i32),
            })
            .filter(|rect| rect.left < rect.right && rect.top < rect.bottom)
            .collect()
    }
}
