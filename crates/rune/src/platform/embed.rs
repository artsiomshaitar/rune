//! Embedded GPU surface host for native views that own their own window and frame loop:
//! `CAMetalLayer` on Apple (UIKit / SwiftUI / AppKit driven by `CADisplayLink`) and
//! `ANativeWindow` on Android (`SurfaceView` driven by `Choreographer`).

#![allow(unsafe_code)]

use std::ffi::c_void;
#[cfg(target_os = "android")]
use std::ptr::NonNull;
#[cfg(target_vendor = "apple")]
use std::sync::OnceLock;
#[cfg(target_os = "android")]
use std::sync::Mutex;
use std::sync::Arc;

use crate::compose::Compositor;
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire};
use crate::platform::embed_frame::{self, EmbedSurface, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary};
use crate::remote::{self, Feed};
use crate::system_material::NativeHost;
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Env, Runtime, RuntimeCore, Waker};
use crate::time::Instant;
use crate::tooling::AppSpec;
#[cfg(target_vendor = "apple")]
use crate::tooling::runtime_for;
#[cfg(target_os = "android")]
use crate::tooling::runtime_for_configured;
use crate::window::Missed;

#[cfg(target_vendor = "apple")]
static SHARED_GPU: OnceLock<Result<Arc<Gpu>, String>> = OnceLock::new();

#[cfg(target_vendor = "apple")]
fn shared_gpu() -> Result<Arc<Gpu>, String> {
    SHARED_GPU
        .get_or_init(|| Gpu::try_for_display(Gpu::instance(), wgpu::Features::empty()).map(Arc::new))
        .clone()
}

#[cfg(target_os = "android")]
static ANDROID_SHARED_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

#[cfg(target_os = "android")]
pub(crate) unsafe fn create_android_surface(
    instance: &wgpu::Instance,
    native_window: *mut c_void,
) -> Result<wgpu::Surface<'static>, String> {
    use winit::raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    let window = NonNull::new(native_window)
        .ok_or_else(|| "null ANativeWindow pointer".to_owned())?;
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
        raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window)),
    };
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` that outlives
    // the returned surface until `LayerHost::detach_surface` or `LayerHost` drop.
    unsafe {
        instance
            .create_surface_unsafe(target)
            .map_err(|e| format!("create_surface_unsafe(AndroidNdk): {e}"))
    }
}

#[cfg(target_os = "android")]
pub(crate) unsafe fn android_gpu_and_surface(
    native_window: *mut c_void,
) -> Result<(Arc<Gpu>, wgpu::Surface<'static>), String> {
    let mut slot = ANDROID_SHARED_GPU
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(gpu) = slot.as_ref() {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        let surface = unsafe { create_android_surface(&gpu.instance, native_window) }?;
        return Ok((Arc::clone(gpu), surface));
    }
    let instance = Gpu::instance();
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
    let surface = unsafe { create_android_surface(&instance, native_window) }?;
    let gpu = Arc::new(Gpu::try_with_features(
        instance,
        Some(&surface),
        wgpu::Features::empty(),
    )?);
    *slot = Some(Arc::clone(&gpu));
    Ok((gpu, surface))
}

/// Warms the shared Metal device and compiles the default `Bgra8Unorm` uber pipeline on a
/// background thread so the first embedded `LayerHost` opens without shader-compile latency.
#[cfg(target_vendor = "apple")]
pub fn prewarm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new().name("rune-embed-prewarm".into()).spawn(|| {
            if let Ok(gpu) = shared_gpu() {
                Renderer::try_new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm).ok();
            }
        }).ok();
    });
}

/// Outcome of one [`LayerHost::frame`] pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedFrame {
    /// Whether a drawable was acquired and presented.
    pub drew: bool,
    /// True while springs, reveals, pending input or live bindings need another display-link tick.
    pub animating: bool,
    /// Seconds until the next scheduled timer wake (`None` when none is pending).
    pub wake_after_secs: Option<f64>,
    /// CPU time spent stepping layout/motion and encoding GPU work, in microseconds.
    pub cpu_us: u64,
    /// The frame drew nothing over its clear colour: no element and no compositor. On a
    /// transparent host ([`LayerHost::set_transparent`]) that is a wholly clear layer.
    pub blank: bool,
}

const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<EmbedFrame>();
};

impl From<FrameSummary> for EmbedFrame {
    fn from(s: FrameSummary) -> Self {
        Self {
            drew: s.drew,
            animating: s.animating,
            wake_after_secs: s.wake_after_secs,
            cpu_us: s.cpu_us,
            blank: false,
        }
    }
}

pub(crate) struct PreparedEmbedFrame {
    frame: wgpu::SurfaceTexture,
    target: wgpu::TextureView,
    encoder: wgpu::CommandEncoder,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

struct AttachedSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

struct LayerHostCore {
    gpu: Arc<Gpu>,
    surface: Option<AttachedSurface>,
    renderer: Renderer,
    clock: FrameClock,
    suspended: bool,
    surface_health: EmbedSurfaceHealth,
}

impl LayerHostCore {
    fn from_gpu_and_surface(
        gpu: Arc<Gpu>,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        let scale = scale.max(1.0);
        let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        // Rune's default blend; `configure_runtime` follows a runtime that asked for linear.
        let srgb_blend = true;
        let (config, _) = crate::window::surface_config(&surface, &gpu.adapter, (px_w, px_h), srgb_blend, false)
            .ok_or_else(|| "embedded native surface has no supported wgpu surface configuration".to_owned())?;
        crate::window::configure(&surface, &gpu, &config)?;
        let mut renderer = Renderer::try_new(&gpu.device, crate::window::blend_target(config.format, srgb_blend))?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(srgb_blend);
        let size = (px_w as f32 / scale, px_h as f32 / scale);
        let now = crate::time::now();
        let core = Self {
            gpu,
            surface: Some(AttachedSurface { surface, config }),
            renderer,
            clock: FrameClock::new(now),
            suspended: viewport.0 <= 0.0 || viewport.1 <= 0.0,
            surface_health: EmbedSurfaceHealth::default(),
        };
        Ok((core, size, scale, now))
    }

    #[cfg(target_vendor = "apple")]
    unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        let gpu = shared_gpu()?;
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface on an allowed thread.
        let surface = unsafe {
            gpu.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
                .map_err(|e| format!("create_surface_unsafe: {e}"))?
        };
        Self::from_gpu_and_surface(gpu, surface, viewport, scale)
    }

    #[cfg(target_os = "android")]
    unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let (gpu, surface) = unsafe { android_gpu_and_surface(native_window) }?;
        Self::from_gpu_and_surface(gpu, surface, viewport, scale)

    }

    /// Readies `rt` for this host. Its blend mode is the runtime's own (sRGB unless the app asked
    /// for `App::srgb_blend(false)`): a surface made for sRGB blending is reconfigured for linear
    /// here, before the first frame, rather than the runtime being switched to match it.
    fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.wall_start = Some(now);
        rt.frame.set_record_events(false);
        // `draw_default` clears to `clear_color`, so the root's own fill needn't paint again.
        rt.set_root_cleared(true);
        let Some(attached) = &self.surface else { return };
        if rt.srgb_blend() == self.renderer.srgb_blend() {
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        } else if !self.reblend(rt) {
            eprintln!("rune: embedded layer surface could not follow the runtime's blend mode");
        }
    }

    fn detach_surface(&mut self) {
        self.surface = None;
        self.suspended = true;
    }

    #[cfg(target_os = "android")]
    unsafe fn attach_native_window(
        &mut self,
        rt: &mut RuntimeCore,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // Drop any previous swapchain before creating a new surface.
        self.surface = None;
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let surface = unsafe { create_android_surface(&self.gpu.instance, native_window) }?;
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let srgb_blend = rt.srgb_blend();
        let (config, _) = crate::window::surface_config(&surface, &self.gpu.adapter, (px_w, px_h), srgb_blend, false)
            .ok_or_else(|| "Android ANativeWindow has no supported wgpu surface configuration".to_owned())?;
        crate::window::configure(&surface, &self.gpu, &config)?;
        let target_format = crate::window::blend_target(config.format, srgb_blend);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        self.surface = Some(AttachedSurface { surface, config });
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = viewport.0 <= 0.0 || viewport.1 <= 0.0;
        rt.set_viewport((px_w as f32 / scale, px_h as f32 / scale), scale);
        Ok(())
    }

    fn resize(&mut self, rt: &mut RuntimeCore, viewport: (f32, f32), scale: f32) {
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            self.suspended = true;
            return;
        }
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0 * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1 * scale).round() as u32).clamp(1, max_dim);
        if let Some(attached) = &mut self.surface {
            self.suspended = false;
            self.surface_health.step(EmbedSurfaceEvent::Resized);
            if attached.config.width != px_w || attached.config.height != px_h {
                attached.config.width = px_w;
                attached.config.height = px_h;
                if let Err(error) = crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
                    eprintln!("rune: embedded layer surface refused its new size: {error}");
                }
            }
        }
        rt.set_viewport((px_w as f32 / scale, px_h as f32 / scale), scale);
    }

    /// Acquires the next drawable, reconfiguring and retrying once on `Outdated`/`Lost`.
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        let Some(attached) = &self.surface else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        if attached.config.width == 0 || attached.config.height == 0 {
            return Acquire::Missed(Missed::Occluded);
        }
        let mut retries = 1u8;
        loop {
            match attached.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => return Acquire::Ready(f),
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    if let Err(error) = crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
                        eprintln!("rune: embedded layer surface refused reconfiguration: {error}");
                        return Acquire::Missed(Missed::Unconfigured);
                    }
                    if retries == 0 { return Acquire::Missed(Missed::Outdated); }
                    retries -= 1;
                }
                _ => return Acquire::Missed(Missed::Timeout),
            }
        }
    }

    /// See [`LayerHost::set_transparent`].
    fn set_transparent(&mut self, rt: &mut RuntimeCore, on: bool) -> bool {
        let Some(attached) = &mut self.surface else { return !on };
        let translucent = crate::render::translucency::mode(&attached.surface, &self.gpu.adapter);
        let mode = translucent.filter(|_| on).unwrap_or(wgpu::CompositeAlphaMode::Opaque);
        if attached.config.alpha_mode != mode {
            attached.config.alpha_mode = mode;
            if let Err(error) = crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
                eprintln!("rune: embedded layer surface refused its alpha mode: {error}");
            }
        }
        rt.transparent = mode != wgpu::CompositeAlphaMode::Opaque;
        rt.invalidate();
        !on || translucent.is_some()
    }

    fn reblend(&mut self, rt: &mut RuntimeCore) -> bool {
        let Some(attached) = &mut self.surface else {
            return false;
        };
        let mut alpha = None;
        crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, &mut self.renderer, &mut alpha, rt)
    }

    fn prepare_draw(&mut self, rt: &mut RuntimeCore, frame: wgpu::SurfaceTexture) -> PreparedEmbedFrame {
        let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
        let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: (target_format != attached.config.format).then_some(target_format),
            ..Default::default()
        });
        let size = (attached.config.width, attached.config.height);
        host_step::prepare_gpu_resources(&mut self.renderer, &self.gpu, rt, size, true);
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        PreparedEmbedFrame { frame, target, encoder, size, format: target_format }
    }

    fn draw_default(&mut self, rt: &mut RuntimeCore, prepared: &mut PreparedEmbedFrame) {
        let clear = rt.clear_color();
        host_step::draw_ui(&mut self.renderer, &self.gpu, &mut prepared.encoder, &prepared.target, rt, prepared.size, clear);
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.renderer.submit(&self.gpu.queue, prepared.encoder);
        self.gpu.queue.present(prepared.frame);
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.renderer.warm_effects(&self.gpu.device);
        }
        crate::time::now()
    }
}

/// Drives one Rune [`Runtime`] and [`Renderer`] directly onto an embedded native surface
/// (`CAMetalLayer` on Apple, `ANativeWindow` on Android).
///
/// Pause frame ticks while the host app is backgrounded or after [`Self::detach_surface`]:
/// Metal forbids drawable acquisition after `didEnterBackground`, and Android destroys the
/// underlying `ANativeWindow` across `surfaceDestroyed` / `surfaceCreated`.
pub struct LayerHost<S: 'static> {
    core: LayerHostCore,
    compositor: Option<Box<dyn Compositor<S>>>,
    rt: Runtime<S>,
    remote: Feed<S>,
    start: Instant,
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and Metal surface to `layer` (`CAMetalLayer *`), blending in
    /// sRGB space (`srgb_blend = true`, matching Apple's native text compositing).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    #[cfg(target_vendor = "apple")]
    pub unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_core_animation_layer`'s safety contract.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_core_animation_layer(layer, viewport, scale) }?;
        #[cfg(target_os = "ios")]
        let text_scale_wake = wake.clone();
        let mut rt = runtime_for(spec, state, size, Env::new(dark, scale), wake);
        #[cfg(target_os = "ios")]
        {
            rt.set_touch_controls(true);
            rt.set_system_text_scale(crate::platform::text_scale::current());
            crate::platform::text_scale::follow_waker(text_scale_wake);
        }
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, rt, remote: Feed::default(), start: now })
    }

    /// Attaches a new Rune runtime and GPU surface to an Android `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    #[cfg(target_os = "android")]
    pub unsafe fn from_native_window(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_native_window`'s safety contract.
        unsafe { Self::from_native_window_configured(native_window, spec, state, viewport, scale, dark, wake, None) }
    }

    #[cfg(target_os = "android")]
    pub(crate) unsafe fn from_native_window_configured(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` until detached.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_native_window(native_window, viewport, scale) }?;
        let mut rt = runtime_for_configured(spec, state, size, Env::new(dark, scale), wake, config);
        rt.set_touch_controls(true);
        rt.core_mut().host.open_urls_natively = true;
        rt.core_mut().host.text_menus = true;
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, rt, remote: Feed::default(), start: now })
    }

    /// Detaches and drops the active GPU swapchain surface while keeping the Rune [`Runtime`],
    /// app state, GPU device, and renderer alive. Call this before the host destroys its native
    /// surface (for example, inside Android's `surfaceDestroyed` before `ANativeWindow_release`).
    pub fn detach_surface(&mut self) {
        self.core.detach_surface();
    }

    /// Whether a native GPU surface is currently attached.
    pub fn has_surface(&self) -> bool {
        self.core.surface.is_some()
    }

    /// Reattaches a fresh Android `ANativeWindow *` after [`Self::detach_surface`], keeping
    /// the existing [`Runtime`] and app state intact.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface until the next [`Self::detach_surface`] or drop.
    #[cfg(target_os = "android")]
    pub unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        unsafe { self.core.attach_native_window(self.rt.core_mut(), native_window, viewport, scale) }
    }

    /// Attaches a custom [`Compositor`] (e.g. for [`El::effect`](crate::El::effect) shader passes)
    /// and turns on `Runtime::track_marks` so `rt.marks` aligns with `rt.instances`.
    pub fn with_compositor(mut self, compositor: impl Compositor<S>) -> Self {
        self.rt.track_marks = true;
        self.compositor = Some(Box::new(compositor));
        self
    }

    /// Clears each frame to transparent instead of the app root's fill, and makes the layer
    /// non-opaque, so whatever lies beneath it shows wherever nothing is drawn: a native video
    /// layer under the controls drawn over it. A fill on the app root still paints, so the app
    /// leaves it off while it wants to see through. Off again, the layer is opaque and clears to
    /// the root's fill. Returns whether the layer can composite translucent pixels at all.
    pub fn set_transparent(&mut self, on: bool) -> bool {
        self.core.set_transparent(self.rt.core_mut(), on)
    }

    /// Lets elements marked `El::system_material` leave their interior to native views, which
    /// the shell places from each frame's draws ([`LayerHost::frame_with`]).
    #[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
    pub(crate) fn set_native_materials(&mut self, on: bool) {
        let rt = self.rt.core_mut();
        if rt.paint.native_materials() != on {
            rt.paint.set_native_materials(on);
            rt.invalidate();
        }
    }

    pub fn runtime(&self) -> &Runtime<S> {
        &self.rt
    }

    pub fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.rt
    }

    /// Takes the haptics handlers asked for (`Tx::haptic`), oldest first, for the host to play:
    /// Rune does not link UIKit or call platform feedback generators from `LayerHost` because
    /// iOS 17.5+ `UIFeedbackGenerator(view:)` and Android `View.performHapticFeedback` require
    /// the host's native view on the main thread. Drain after each [`Self::frame`] (and after
    /// out-of-frame `Runtime::update` calls if desired). Identical haptics within 30 ms on the
    /// runtime clock are coalesced and at most 32 are retained (oldest dropped first).
    pub fn take_haptics(&mut self) -> Vec<crate::Haptic> {
        self.rt.take_haptics()
    }

    /// Siri Remote input, as keys (`rune::remote`): call it from `pressesBegan`/`pressesEnded`
    /// and the indirect touches of the hosting view, then request a frame. A held arrow repeats
    /// from [`LayerHost::frame`], whose `wake_after_secs` includes the next repeat.
    pub fn remote(&mut self, input: remote::Input) {
        let now = self.seconds();
        self.remote.input(&mut self.rt, input, now);
    }

    /// Hears how far a swipe on the touch surface has gone toward its next arrow
    /// ([`remote::Lean`]), each time it changes: for a focused control that drifts toward the
    /// finger before focus steps on. It is back to zero as the arrow fires and when the finger
    /// lifts. Runs as [`Runtime::update`] does, so the view re-runs with what it changed.
    pub fn on_remote_lean(mut self, f: fn(&mut S, remote::Lean, &mut crate::Tx)) -> Self {
        self.remote.on_lean = Some(f);
        self
    }

    /// Seconds since this host opened, the clock the remote's repeats run on.
    fn seconds(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// Updates the viewport in points and display scale, reconfiguring the swapchain only when
    /// a surface is attached and its clamped device-pixel dimensions change.
    pub fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        self.core.resize(self.rt.core_mut(), viewport, scale);
    }

    /// Steps animations and layout to `Instant::now()` and presents one frame, following the
    /// shared [`crate::frame::host_step`] order. Returns `drew: false` when suspended or detached.
    pub fn frame(&mut self) -> EmbedFrame {
        self.frame_with(None)
    }

    /// [`LayerHost::frame`], presenting with `materials` moved to this frame's material elements.
    pub(crate) fn frame_with(&mut self, materials: Option<&mut dyn NativeHost>) -> EmbedFrame {
        #[cfg(target_os = "ios")]
        self.rt.set_system_text_scale(crate::platform::text_scale::cached());
        let now = self.seconds();
        self.remote.poll(&mut self.rt, now);
        let mut out: EmbedFrame = match materials {
            Some(native) => embed_frame::run_embed_frame(&mut WithNative { host: self, native }).into(),
            None => embed_frame::run_embed_frame(self).into(),
        };
        out.blank = self.compositor.is_none() && self.rt.core().instances.is_empty();
        let remote_after = self.remote.wake_at().map(|due| (due - self.seconds()).max(0.0));
        out.wake_after_secs = match (out.wake_after_secs, remote_after) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        out
    }
}

impl<S: 'static> EmbedSurface for LayerHost<S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool { self.core.suspended || self.core.surface.is_none() }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.core.surface_health }
    fn renderer_srgb_blend(&self) -> bool { self.core.renderer.srgb_blend() }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn reblend(&mut self) -> bool { self.core.reblend(self.rt.core_mut()) }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.core.acquire() }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedEmbedFrame {
        self.core.prepare_draw(self.rt.core_mut(), drawable)
    }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) }

    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        if self.compositor.is_some() {
            let args = CompositorArgs {
                device: &self.core.gpu.device,
                queue: &self.core.gpu.queue,
                encoder: &mut prepared.encoder,
                target: &prepared.target,
                format: prepared.format,
                size: prepared.size,
                dt,
                update_ms,
                ui: &mut self.core.renderer,
            };
            compositor::render(self.compositor.as_deref_mut(), &mut self.rt, args)
        } else {
            self.core.draw_default(self.rt.core_mut(), prepared);
            false
        }
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.core.submit_and_present(prepared)
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.core.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.core.clock, rt, &mut app)
    }
}

/// A [`LayerHost`] presenting with a shell's native material views moved in step.
struct WithNative<'a, S: 'static> {
    host: &'a mut LayerHost<S>,
    native: &'a mut dyn NativeHost,
}

impl<S: 'static> WithNative<'_, S> {
    fn draws(&self) -> &[crate::system_material::MaterialDraw] {
        let rt = self.host.rt.core();
        if rt.paint.native_materials() { rt.paint.materials() } else { &[] }
    }
}

impl<S: 'static> EmbedSurface for WithNative<'_, S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool { self.host.suspended() }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { self.host.surface_health_mut() }
    fn renderer_srgb_blend(&self) -> bool { self.host.renderer_srgb_blend() }
    fn rt_srgb_blend(&self) -> bool { self.host.rt_srgb_blend() }
    fn reblend(&mut self) -> bool { self.host.reblend() }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        let draws = self.draws().to_vec();
        self.native.acquire(&draws);
        self.host.acquire()
    }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedEmbedFrame { self.host.prepare(drawable) }
    fn compositor_animating(&self) -> bool { self.host.compositor_animating() }
    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        self.host.render(prepared, dt, update_ms)
    }
    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        let draws = self.draws().to_vec();
        let scale = self.host.rt.core().window_scale();
        let mut presented = None;
        let mut prepared = Some(prepared);
        let host = &mut *self.host;
        self.native.present(&draws, scale, &mut || {
            if let Some(p) = prepared.take() { presented = Some(host.submit_and_present(p)); }
        });
        presented.unwrap_or_else(|| self.host.submit_and_present(prepared.take().expect("presented or still held")))
    }
    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) { self.host.clock_and_rt_mut() }
    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        self.host.with_driver(f)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };

    use super::LayerHost;
    use crate::compose::{Compositor, Frame};
    use crate::render::KIND_EFFECT;
    use crate::tooling::AppSpec;
    use crate::{Cx, El, col, effect};

    struct MarkProbe(Arc<AtomicU32>);

    impl Compositor<()> for MarkProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            for (idx, inst) in f.rt.instances.iter().enumerate() {
                if inst.params[1] == KIND_EFFECT {
                    self.0.store(f.rt.marks.get(idx).copied().unwrap_or(0), Ordering::Relaxed);
                }
            }
            f.draw_ui();
        }
    }

    /// A fresh `CAMetalLayer` and the host core made on it, or `None` without a GPU.
    #[allow(clippy::type_complexity)]
    fn layer_core() -> Option<(Retained<AnyObject>, super::LayerHostCore, (f32, f32), f32, crate::time::Instant)> {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        // SAFETY: `layer` is a valid retained `CAMetalLayer` the caller keeps alive past the core.
        let made = unsafe { super::LayerHostCore::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, (120.0, 80.0), 2.0) };
        let (core, size, scale, now) = made.ok()?;
        Some((layer, core, size, scale, now))
    }

    #[test]
    fn layer_host_keeps_srgb_blending_by_default() {
        let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
        let view = |_: &(), _: &mut Cx<()>| -> El { col() };
        let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
        core.configure_runtime(rt.core_mut(), now);
        assert!(rt.srgb_blend());
        assert!(core.renderer.srgb_blend());
        let format = core.surface.as_ref().expect("attached").config.format;
        assert!(!crate::window::blend_target(format, true).is_srgb(), "sRGB blending renders through an unencoded view");
        drop(core);
        drop(layer);
    }

    #[test]
    fn layer_host_keeps_a_runtime_that_blends_linear() {
        let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
        let view = |_: &(), _: &mut Cx<()>| -> El { col() };
        let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
        // As `App::srgb_blend(false)` configures a runtime before the host readies it.
        rt.set_srgb_blend(false);
        core.configure_runtime(rt.core_mut(), now);
        assert!(!rt.srgb_blend(), "the host must not switch an app's linear blending back to sRGB");
        assert!(!core.renderer.srgb_blend());
        let format = core.surface.as_ref().expect("attached").config.format;
        assert!(format.is_srgb(), "linear blending needs an sRGB-encoding surface, got {format:?}");
        assert_eq!(crate::window::blend_target(format, false), format);
        drop(core);
        drop(layer);
    }

    #[test]
    fn layer_host_runs_compositor_with_tracked_marks() {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let seen = Arc::new(AtomicU32::new(0));
        let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0)) };
        let spec = AppSpec::new("embed-test", (120.0, 80.0), || (), view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host` (dropped before `layer`).
        let host = unsafe {
            LayerHost::from_core_animation_layer(
                Retained::as_ptr(&layer) as *mut std::ffi::c_void,
                &spec,
                (),
                (120.0, 80.0),
                2.0,
                true,
                Arc::new(|| {}),
            )
        };
        let Ok(mut host) = host else { return };
        host = host.with_compositor(MarkProbe(seen.clone()));
        let out = host.frame();
        assert!(out.drew);
        assert_eq!(seen.load(Ordering::Relaxed), 42);
    }

    #[test]
    fn layer_host_compositor_receives_instance_and_adapter() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Seen {
            has_instance: bool,
            adapter_info: Option<wgpu::AdapterInfo>,
            device_info: Option<wgpu::AdapterInfo>,
        }
        struct HostProbe(Arc<Mutex<Seen>>);
        impl Compositor<()> for HostProbe {
            fn render(&mut self, f: &mut Frame<'_, ()>) {
                let mut seen = self.0.lock().unwrap();
                seen.has_instance = f.instance().is_some();
                seen.adapter_info = f.adapter().map(wgpu::Adapter::get_info);
                seen.device_info = Some(f.device.adapter_info());
                f.restore_device_callbacks();
                f.draw_ui();
            }
        }
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let seen = Arc::new(Mutex::new(Seen::default()));
        let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
        let spec = AppSpec::new("embed-host-probe", (120.0, 80.0), || (), view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer(
                Retained::as_ptr(&layer) as *mut std::ffi::c_void,
                &spec,
                (),
                (120.0, 80.0),
                2.0,
                true,
                Arc::new(|| {}),
            )
        };
        let Ok(mut host) = host else { return };
        host = host.with_compositor(HostProbe(Arc::clone(&seen)));
        let out = host.frame();
        assert!(out.drew);
        let seen = seen.lock().unwrap();
        assert!(seen.has_instance, "LayerHost Frame::instance must be Some");
        assert_eq!(
            seen.adapter_info,
            seen.device_info,
            "LayerHost Frame::adapter info must match Frame::device.adapter_info()",
        );
    }

    #[test]
    fn a_held_remote_arrow_wakes_the_host_for_its_repeat() {
        use crate::remote::{Button, Input, REPEAT_DELAY};
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let view = |_: &u32, _: &mut Cx<u32>| -> El { col().size(120.0, 80.0) };
        let on_key = |s: &mut u32, _: &crate::KeyEvent, _: &mut crate::Tx| { *s += 1; true };
        let spec = AppSpec { on_key: Some(on_key), ..AppSpec::new("embed-remote", (120.0, 80.0), || 0, view) };
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, &spec, 0, (120.0, 80.0), 2.0, true, Arc::new(|| {}))
        };
        let Ok(mut host) = host else { return };
        host.remote(Input::Press(Button::Down));
        let out = host.frame();
        assert_eq!(host.runtime().state, 1, "the press reached on_key");
        let wake = out.wake_after_secs.expect("a wake for the repeat");
        assert!(wake > 0.0 && wake <= REPEAT_DELAY, "{wake}");
        host.remote(Input::Release(Button::Down));
        assert_eq!(host.frame().wake_after_secs, None, "released: nothing to wake for");
    }

    #[derive(Default)]
    struct Views {
        acquired: Vec<usize>,
        presented: Vec<usize>,
    }

    impl crate::system_material::NativeHost for Views {
        fn acquire(&mut self, draws: &[crate::system_material::MaterialDraw]) {
            self.acquired.push(draws.len());
        }
        fn present(&mut self, draws: &[crate::system_material::MaterialDraw], _: f32, present: &mut dyn FnMut()) {
            self.presented.push(draws.len());
            present();
            present();
        }
    }

    #[test]
    fn native_materials_reach_the_shell_around_the_present() {
        use crate::{Color, SystemMaterial, el};
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let view = |_: &(), _: &mut Cx<()>| -> El {
            col().w_full().h_full().child(el().size(60.0, 40.0).fill(Color::WHITE).system_material(SystemMaterial::Popover))
        };
        let spec = AppSpec::new("embed-materials", (120.0, 80.0), || (), view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, &spec, (), (120.0, 80.0), 2.0, true, Arc::new(|| {}))
        };
        let Ok(mut host) = host else { return };
        let mut views = Views::default();
        let out = host.frame_with(Some(&mut views));
        assert!(out.drew && !out.blank, "without native views the element paints its fill");
        assert_eq!((views.acquired.as_slice(), views.presented.as_slice()), (&[0][..], &[0][..]));

        host.set_native_materials(true);
        let out = host.frame_with(Some(&mut views));
        assert!(out.drew && out.blank, "over a native view the fill goes");
        assert_eq!((views.acquired.as_slice(), views.presented.as_slice()), (&[0, 1][..], &[0, 1][..]));

        host.set_native_materials(false);
        host.frame_with(Some(&mut views));
        assert_eq!(views.presented.last(), Some(&0), "turned off, the shell is told to hide its views");
    }

    #[test]
    fn a_transparent_host_clears_to_nothing_and_says_when_it_drew_nothing() {
        use crate::Color;
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        // SAFETY: `isOpaque` is a `CALayer` getter.
        let opaque = |layer: &AnyObject| -> bool { unsafe { msg_send![layer, isOpaque] } };
        let view = |filled: &bool, _: &mut Cx<bool>| -> El {
            let root = col().w_full().h_full();
            if *filled { root.fill(Color::BLACK) } else { root }
        };
        let spec = AppSpec::new("embed-transparent", (120.0, 80.0), || true, view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, &spec, true, (120.0, 80.0), 2.0, true, Arc::new(|| {}))
        };
        let Ok(mut host) = host else { return };
        let out = host.frame();
        assert!(out.drew && out.blank, "an opaque host clears to the root's fill and skips painting it");
        assert!(opaque(&layer));
        assert_eq!(host.runtime().clear_color()[3], 1.0);

        assert!(host.set_transparent(true));
        assert!(!opaque(&layer));
        assert_eq!(host.runtime().clear_color(), [0.0; 4]);
        assert!(!host.frame().blank, "the root's fill paints over a transparent clear");
        host.runtime_mut().update(|filled, tx| { *filled = false; tx.instant() });
        assert!(host.frame().blank, "an unfilled root draws nothing");

        assert!(host.set_transparent(false));
        assert!(opaque(&layer));
        assert_eq!(host.runtime().clear_color()[3], 1.0);
    }
}
