//! System backdrop materials (`El::system_material`): the platform blurs what is behind the
//! window under an element's rounded rect. On macOS a native view per material sits under the
//! transparent Metal layer and moves in the same Core Animation transaction as the drawable,
//! so the material, Rune's shadow and the content on top present together. On tvOS the same
//! holds for a `UIVisualEffectView` under an app's layer while it is transparent (an underlay
//! is set), and there the view also follows the element's clips, soft ones included. Everywhere
//! else, in opaque windows and in headless renders, the element's fill (or a neutral tint)
//! stands in.

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "tvos")]
pub(crate) mod uikit;
#[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
pub(crate) mod windows;
#[cfg(test)]
mod tests;

use crate::Color;
use rune_motion::NodeId;

/// A backdrop material the system composites behind a window.
///
/// On Windows 11 (`windows-system-material`) and Linux Wayland, the element's fill controls
/// whether behind-window blur is requested:
/// - **No fill**: the material draws alone (Windows 11 Acrylic supplies Microsoft's WinUI 3
///   light/dark tint; Wayland draws transparent over compositor blur).
/// - **Translucent fill (`alpha < 1.0`)**: draws as a tint over the live blur.
/// - **Opaque fill (`alpha >= 1.0`)**: the fill wins and no material or blur is requested (use
///   for surfaces that blur only when a theme makes them translucent). Drop `.fill(...)` or make
///   it translucent to blur.
///
/// On Windows 11, light-theme Acrylic uses Microsoft's WinUI 3 light recipes (`#FCFCFC` /
/// `#F3F3F3`), which are designed for dark text chosen from the active theme.
///
/// ```no_run
/// use rune::{Color, El, SystemMaterial, el};
///
/// // No fill: platform material alone (self-tinted Acrylic on Windows 11).
/// let _pill: El = el().size(220.0, 48.0).radius(24.0).system_material(SystemMaterial::Popover);
///
/// // Translucent fill: tinted over the live blur.
/// let _tinted: El = el().w(240.0).h_full()
///     .fill(Color::BLACK.alpha(0.35))
///     .system_material(SystemMaterial::Sidebar);
///
/// // Opaque fill: stays solid and unblurred on Windows/Wayland (no material requested).
/// let _solid: El = el().w_full().h(48.0).fill(Color::WHITE).system_material(SystemMaterial::Sidebar);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SystemMaterial {
    /// Liquid Glass (`NSGlassEffectView`, regular style) on macOS 26 and later; the popover
    /// material on earlier macOS. On tvOS, `UIGlassEffect` (regular) from tvOS 26, and the
    /// regular blur before it.
    Glass,
    /// The popover vibrancy material (`NSVisualEffectView`, `.popover`, behind window, always
    /// active). On tvOS, the regular `UIBlurEffect`, as `Sidebar` is there.
    Popover,
    /// The sidebar vibrancy material (`NSVisualEffectView`, `.sidebar`, behind window,
    /// following the window's active state: vibrant while active and flat when inactive,
    /// matching Finder and Mail sidebars). Kept as `.sidebar` in legacy mode and before
    /// macOS 26.
    Sidebar,
}

/// Maximum backdrop saturation multiplier supported by [`MaterialParams::saturation`].
pub(crate) const MAX_MATERIAL_SATURATION: f32 = 4.0;

const fn clamp_param(v: f32, max: f32) -> Option<f32> {
    if !v.is_finite() {
        None
    } else if v <= 0.0 {
        Some(0.0)
    } else if v > max {
        Some(max)
    } else {
        Some(v)
    }
}

/// Optional per-element appearance overrides for
/// [`El::system_material_with`](crate::El::system_material_with).
///
/// Every field defaults to `None`, leaving the platform preset unchanged. On Windows 11
/// (`windows-system-material`), these tune the Acrylic `CompositionEffectBrush` recipe:
/// - [`Self::tint`]: optional RGB tint colour (alpha ignored); unset keeps the active
///   `(SystemMaterial, dark)` WinUI 3 light/dark theme colour automatically.
/// - [`Self::tint_opacity`]: Color/Tint blend pass opacity (`0.0..=1.0`).
/// - [`Self::luminosity_opacity`]: Luminosity blend pass opacity (`0.0..=1.0`).
/// - [`Self::saturation`]: backdrop colour saturation multiplier (`0.0` = monochrome, `1.0` =
///   unchanged, `> 1.0` = saturation boost such as `1.5`–`1.8`, clamped to `0.0..=4.0`).
///
/// Platforms that cannot honour a field ignore it.
///
/// ```
/// use rune::{Color, MaterialParams};
///
/// const GLASS_LOOK: MaterialParams = MaterialParams::new()
///     .luminosity_opacity(0.70)
///     .tint_opacity(0.08)
///     .saturation(1.6);
/// assert_eq!(GLASS_LOOK.get_luminosity_opacity(), Some(0.70));
/// assert_eq!(GLASS_LOOK.get_tint_opacity(), Some(0.08));
/// assert_eq!(GLASS_LOOK.get_saturation(), Some(1.6));
/// assert_eq!(GLASS_LOOK.get_tint(), None);
///
/// let tinted = GLASS_LOOK.tint(Color { r: 0.1, g: 0.2, b: 0.4, a: 1.0 });
/// assert!(tinted.get_tint().is_some());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MaterialParams {
    pub(crate) tint: Option<Color>,
    pub(crate) tint_opacity: Option<f32>,
    pub(crate) luminosity_opacity: Option<f32>,
    pub(crate) saturation: Option<f32>,
}

impl MaterialParams {
    /// Empty overrides: keep every platform preset's default tint, luminosity, and saturation.
    pub const fn new() -> Self {
        Self { tint: None, tint_opacity: None, luminosity_opacity: None, saturation: None }
    }

    /// Override the material's RGB tint colour (alpha is ignored; control blend strengths with
    /// [`Self::tint_opacity`] and [`Self::luminosity_opacity`]). Leaving this unset keeps each
    /// [`SystemMaterial`] preset's light/dark theme colour automatically.
    pub const fn tint(mut self, color: Color) -> Self {
        self.tint = Some(color);
        self
    }

    /// Override the Color/Tint blend pass opacity (`0.0..=1.0`; non-finite clears the override).
    pub const fn tint_opacity(mut self, opacity: f32) -> Self {
        self.tint_opacity = clamp_param(opacity, 1.0);
        self
    }

    /// Override the Luminosity blend pass opacity (`0.0..=1.0`; non-finite clears the override).
    pub const fn luminosity_opacity(mut self, opacity: f32) -> Self {
        self.luminosity_opacity = clamp_param(opacity, 1.0);
        self
    }

    /// Adjust backdrop colour saturation (`0.0` = monochrome, `1.0` = unchanged backdrop,
    /// `> 1.0` = over-saturated boost such as `1.5`–`1.8`, clamped to `0.0..=4.0`; non-finite
    /// clears the override).
    pub const fn saturation(mut self, saturation: f32) -> Self {
        self.saturation = clamp_param(saturation, MAX_MATERIAL_SATURATION);
        self
    }

    /// Configured RGB tint colour override, or `None` to keep the platform preset's theme colour.
    pub const fn get_tint(&self) -> Option<Color> { self.tint }

    /// Configured Color/Tint opacity override in `0.0..=1.0`, or `None` for the preset default.
    pub const fn get_tint_opacity(&self) -> Option<f32> { self.tint_opacity }

    /// Configured Luminosity opacity override in `0.0..=1.0`, or `None` for the preset default.
    pub const fn get_luminosity_opacity(&self) -> Option<f32> { self.luminosity_opacity }

    /// Configured backdrop saturation multiplier in `0.0..=4.0`, or `None` for unchanged (`1.0`).
    pub const fn get_saturation(&self) -> Option<f32> { self.saturation }
}

/// Default native material views per window. Elements past the window's limit draw their
/// fallback instead; raise or lower the per-window cap (up to 64) with
/// [`App::max_native_materials`](crate::App::max_native_materials).
pub const MAX_NATIVE_MATERIALS: usize = 4;

/// Hard upper bound on per-window native material views so a large configured limit cannot
/// exhaust AppKit backdrop surfaces.
pub(crate) const MAX_NATIVE_MATERIALS_CAP: usize = 64;

/// Minimum effective element opacity required to remain in a Wayland compositor blur region.
/// Wayland blur protocols (`ext_background_effect_v1`, `org_kde_kwin_blur`) have no opacity
/// parameter, so dropping an element below 0.10 prevents a full-strength blur ghost during
/// exit fades.
pub(crate) const WAYLAND_BLUR_MIN_OPACITY: f32 = 0.10;

/// Per-frame physical-pixel geometry and ancestor clip for one `El::system_material` element
/// participating in Wayland compositor blur (`platform::wayland::backdrop`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaylandMaterialBlur {
    pub rect: [f32; 4],
    pub radius: f32,
    pub clip: [f32; 4],
    pub opacity: f32,
}

/// Clamp a configured per-window native material cap to the internal ceiling.
pub(crate) fn clamp_max_native_materials(max: usize) -> usize {
    max.min(MAX_NATIVE_MATERIALS_CAP)
}

/// AppKit `NSVisualEffectView` `(material, blendingMode, state)` for non-Glass materials:
/// - `Sidebar`: `NSVisualEffectMaterialSidebar` (7), `BehindWindow` (0),
///   `FollowsWindowActiveState` (0).
/// - `Popover` (and any non-Glass fallback): `NSVisualEffectMaterialPopover` (6),
///   `BehindWindow` (0), `Active` (1).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn visual_effect_config(material: SystemMaterial) -> (isize, isize, isize) {
    match material {
        SystemMaterial::Sidebar => (7, 0, 0),
        _ => (6, 0, 1),
    }
}

/// One-time stderr notice when visible `El::system_material` elements exceed the per-window cap.
pub(crate) fn fallback_notice(fallen: usize, total: usize, limit: usize) -> String {
    let first = limit + 1;
    if fallen == 1 {
        format!(
            "rune: native system material {first} of {total} exceeded limit {limit} and fell back to its fill (raise with App::max_native_materials)"
        )
    } else {
        format!(
            "rune: {fallen} of {total} native system materials ({first}..={total}) exceeded limit {limit} and fell back to their fill (raise with App::max_native_materials)"
        )
    }
}

/// One visible [`El::system_material`](crate::El::system_material) element as built this frame,
/// in paint order and in the window's physical pixels (divide by the window scale for points).
///
/// On macOS Rune hosts a native material view for each of these. Elsewhere Rune draws the
/// element's fallback fill and nothing more, but the rects are still collected, so an app can
/// drive its own backdrop (a companion window or composition visual) under them with
/// [`ConfiguredOverlay::on_materials`](crate::ConfiguredOverlay::on_materials) or
/// [`Runtime::system_materials`](crate::Runtime::system_materials). Only elements within the
/// window's native material limit ([`App::max_native_materials`](crate::App::max_native_materials))
/// are listed. Read-only: Rune builds these, apps don't.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct MaterialDraw {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The element's [`SystemMaterial`].
    pub material: SystemMaterial,
    /// x, y, width, height from the window's top left, in physical pixels. The element's whole
    /// rect: clipping by a scroll view or a clipping ancestor is not applied, so a backdrop
    /// that must stop at a clip edge has to clip itself.
    pub rect: [f32; 4],
    /// Corner radius in physical pixels (the largest corner), already clamped to half the
    /// shorter side.
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// The element's effective opacity, ancestors included.
    pub opacity: f32,
    /// Per-element appearance overrides set by [`El::system_material_with`](crate::El::system_material_with).
    pub(crate) params: MaterialParams,
    /// The clip on the element from its ancestors (x0, y0, x1, y1), and its soft edges: the fade
    /// widths (left, top, right, bottom; negative for a linear ramp) and where each ramp starts.
    pub(crate) clip: [f32; 4],
    pub(crate) fade: [f32; 4],
    pub(crate) fade_origin: [f32; 4],
}

/// Alpha along one axis of a native view, as gradient stops: the location, from 0 at the view's
/// start to 1 at its end, and the alpha there. Two stops at one location are a hard edge.
#[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
pub(crate) type Stops = Vec<[f64; 2]>;

/// How many straight pieces a smoothstep ramp becomes in a gradient; a linear one needs one.
#[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
const RAMP_PIECES: usize = 8;

impl MaterialDraw {
    /// The element's frame (x, y, width, height from the window's top left) and corner radius
    /// in window points, given the window scale ([`MaterialFrame::scale`]).
    pub fn points(&self, scale: f32) -> ([f64; 4], f64) {
        let s = f64::from(scale.max(1e-3));
        (self.rect.map(|v| f64::from(v) / s), f64::from(self.radius) / s)
    }

    /// Per-element appearance overrides set by
    /// [`El::system_material_with`](crate::El::system_material_with), or [`MaterialParams::new`]
    /// when built with [`El::system_material`](crate::El::system_material).
    pub const fn params(&self) -> MaterialParams { self.params }

    /// What of the view its clip shows, across (x) and down (y), as a mask's gradient stops:
    /// `None` for an axis the clip leaves whole. Rounded clips count as their rectangle.
    #[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
    pub(crate) fn mask(&self) -> (Option<Stops>, Option<Stops>) {
        let axis = |e: usize| {
            let (lo, len) = (self.rect[e], self.rect[e + 2]);
            stops(lo, len, [self.clip[e], self.clip[e + 2]], [self.fade[e], self.fade[e + 2]], [self.fade_origin[e], self.fade_origin[e + 2]])
        };
        (axis(0), axis(1))
    }

    /// The mask a native view takes where its own alpha can't fade it (UIKit's effect views):
    /// `mask` with the opacity folded into the stops down the view. `None` when it shows whole.
    #[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
    pub(crate) fn faded_mask(&self) -> Option<(Option<Stops>, Stops)> {
        let (across, down) = self.mask();
        let opacity = f64::from(self.opacity.clamp(0.0, 1.0));
        (across.is_some() || down.is_some() || opacity < 1.0).then(|| {
            let down = down.unwrap_or_else(|| vec![[0.0, 1.0], [1.0, 1.0]]);
            (across, down.into_iter().map(|[at, a]| [at, a * opacity]).collect())
        })
    }
}

/// One axis of `MaterialDraw::mask`: a view from `lo` over `len`, cut hard outside `clip` and
/// ramping in over `fade` from each `origin`, as `clip.wgsl` draws a soft clip.
#[cfg_attr(not(any(test, target_os = "tvos")), allow(dead_code))]
fn stops(lo: f32, len: f32, clip: [f32; 2], fade: [f32; 2], origin: [f32; 2]) -> Option<Stops> {
    if len <= 0.0 { return None; }
    let hi = lo + len;
    let ramp = |d: f32, w: f32| {
        if w == 0.0 { return 1.0; }
        let x = (d / w.abs()).clamp(0.0, 1.0);
        if w < 0.0 { x } else { x * x * (3.0 - 2.0 * x) }
    };
    let alpha = |p: f32| if p < clip[0] || p > clip[1] { 0.0 } else { ramp(p - origin[0], fade[0]) * ramp(origin[1] - p, fade[1]) };
    let mut at = vec![lo, hi, clip[0], clip[1]];
    for (o, w, sign) in [(origin[0], fade[0], 1.0), (origin[1], fade[1], -1.0)] {
        let pieces = if w < 0.0 { 1 } else { RAMP_PIECES };
        if w != 0.0 { at.extend((0..=pieces).map(|k| o + sign * w.abs() * k as f32 / pieces as f32)); }
    }
    at.retain(|p| (lo..=hi).contains(p));
    at.sort_by(f32::total_cmp);
    at.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    const EPS: f32 = 1e-3;
    let mut out = Stops::new();
    for p in at {
        let loc = f64::from((p - lo) / len);
        let (before, after) = (alpha(p - EPS), alpha(p + EPS));
        if p > lo { out.push([loc, f64::from(before)]); }
        if p < hi && (p == lo || (after - before).abs() > 1e-4) { out.push([loc, f64::from(after)]); }
    }
    out.iter().any(|s| s[1] < 0.999).then_some(out)
}

/// A shell's native material views, which an embedded host moves around each present.
#[cfg_attr(not(target_os = "tvos"), allow(dead_code))]
pub(crate) trait NativeHost {
    /// This frame's draws, before the drawable is acquired: the drawable presents in the views'
    /// transaction only when the layer said so as it was acquired.
    fn acquire(&mut self, draws: &[MaterialDraw]);
    /// Presents the frame (`present`) with the views matching `draws`.
    fn present(&mut self, draws: &[MaterialDraw], scale: f32, present: &mut dyn FnMut());
}

/// One presented frame's [`MaterialDraw`]s and the window scale they are measured at, as
/// [`ConfiguredOverlay::on_materials`](crate::ConfiguredOverlay::on_materials) hears it.
#[derive(Clone, Copy, Debug)]
pub struct MaterialFrame<'a> {
    draws: &'a [MaterialDraw],
    scale: f32,
}

impl<'a> MaterialFrame<'a> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn new(draws: &'a [MaterialDraw], scale: f32) -> Self { Self { draws, scale } }

    /// The frame's material elements in paint order, in physical pixels; empty when none are
    /// visible.
    pub fn draws(&self) -> &'a [MaterialDraw] { self.draws }

    /// Physical pixels per window point (the window's scale, before the view's zoom).
    pub fn scale(&self) -> f32 { self.scale }
}

impl<S: 'static> crate::Runtime<S> {
    /// The visible [`El::system_material`](crate::El::system_material) elements of the last
    /// built frame, in paint order and physical pixels ([`MaterialDraw`]), for an app that
    /// drives its own backdrop under them where Rune hosts no native material. A window can
    /// read them from `App::on_frame_drawn`; an overlay hears each frame's just before it
    /// presents through [`ConfiguredOverlay::on_materials`](crate::ConfiguredOverlay::on_materials).
    ///
    /// ```
    /// # use rune::{Env, Runtime, SystemMaterial, el};
    /// let view = |_: &(), _: &mut rune::Cx<()>| el().size(100.0, 40.0).radius(20.0).system_material(SystemMaterial::Glass);
    /// let mut rt = Runtime::new((), view, (100.0, 40.0), Env::default());
    /// rt.frame(0.0);
    /// let draw = rt.system_materials()[0];
    /// assert_eq!(draw.points(rt.window_scale()), ([0.0, 0.0, 100.0, 40.0], 20.0));
    /// ```
    pub fn system_materials(&self) -> &[MaterialDraw] { self.core().paint.materials() }
}

/// The native material draws and window backing scale to hand to the platform material host.
/// `MaterialDraw` rects and radii are in physical device pixels, while native material views
/// sit in window points, so this uses `window_scale()` rather than `env.scale` (`window_scale * zoom`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[MaterialDraw], f32) {
    (rt.paint.materials(), rt.window_scale())
}

/// Non-opaque material draws for Windows 11 Acrylic visuals (excludes elements whose resolved
/// fill is opaque, matching Wayland's fill rules while `Runtime::system_materials` and
/// `on_materials` keep listing every visible material element).
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) fn windows_present_draws(rt: &crate::runtime::RuntimeCore) -> &[MaterialDraw] {
    rt.paint.windows_material_draws()
}

/// Callback registered by [`ConfiguredOverlay::on_materials`](crate::ConfiguredOverlay::on_materials).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) type OnMaterials = Box<dyn FnMut(MaterialFrame<'_>)>;

/// Hands a frame about to present to `ConfiguredOverlay::on_materials`, when one is set.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn announce(hook: &mut Option<OnMaterials>, rt: &crate::runtime::RuntimeCore) {
    if let Some(hook) = hook {
        let (draws, scale) = present_draws(rt);
        hook(MaterialFrame::new(draws, scale));
    }
}

/// Which existing view each draw takes: the view that showed the same element, else a free view
/// of the same material, else none (the caller makes one). `views` holds each view's material
/// and the element it showed last; `draws` each draw's material and element.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "tvos", all(target_os = "windows", feature = "windows-system-material"))), allow(dead_code))]
pub(crate) fn assign(views: &[(SystemMaterial, Option<NodeId>)], draws: &[(SystemMaterial, NodeId)]) -> Vec<Option<usize>> {
    let mut taken = vec![false; views.len()];
    let mut out = vec![None; draws.len()];
    for (slot, &(material, id)) in out.iter_mut().zip(draws) {
        if let Some(v) = (0..views.len()).find(|&v| !taken[v] && views[v] == (material, Some(id))) {
            taken[v] = true;
            *slot = Some(v);
        }
    }
    for (slot, &(material, _)) in out.iter_mut().zip(draws) {
        if slot.is_some() { continue; }
        if let Some(v) = (0..views.len()).find(|&v| !taken[v] && views[v].0 == material) {
            taken[v] = true;
            *slot = Some(v);
        }
    }
    out
}

/// Consecutive unchanged frames before dropping `presentsWithTransaction` for static native
/// materials. Long enough to avoid flip-flopping (and reacquiring drawables) when a material
/// moves below the display refresh rate, short enough (~33 ms at 120 Hz) that sustained
/// scrolling or typing beside a static sidebar or glass pill presents asynchronously.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const STATIC_SETTLE_FRAMES: u8 = 4;

/// Snapshot of one native material slot's visible properties in window points.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MaterialSlotState {
    pub(crate) material: SystemMaterial,
    pub(crate) owner: Option<NodeId>,
    pub(crate) shape: Option<([f64; 4], f64, bool)>,
    pub(crate) shown: Option<f64>,
}

/// Whether applying `draws` (at window backing `scale`, with `resolve` mapping each draw's
/// `SystemMaterial` to the native view kind) leaves every currently shown slot identical and
/// adds or hides none.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn slots_match_draws_by(
    slot_count: usize,
    slot_at: impl Fn(usize) -> MaterialSlotState,
    draws: &[MaterialDraw],
    scale: f32,
    mut resolve: impl FnMut(SystemMaterial) -> SystemMaterial,
) -> bool {
    let draws = &draws[..draws.len().min(MAX_NATIVE_MATERIALS_CAP)];
    if slot_count > 128 {
        return false;
    }
    let shown_count = (0..slot_count).filter(|&i| slot_at(i).shown.is_some()).count();
    if shown_count != draws.len() {
        return false;
    }
    let mut matched = 0u128;
    for draw in draws {
        let material = resolve(draw.material);
        let (frame, radius) = draw.points(scale);
        let shape = (frame, radius, draw.continuous);
        let alpha = f64::from(draw.opacity.clamp(0.0, 1.0));
        let Some(idx) = (0..slot_count).find(|&i| {
            if (matched & (1u128 << i)) != 0 {
                return false;
            }
            let s = slot_at(i);
            s.material == material
                && s.owner == Some(draw.id)
                && s.shape == Some(shape)
                && s.shown == Some(alpha)
        }) else {
            return false;
        };
        matched |= 1u128 << idx;
    }
    true
}

#[cfg(test)]
pub(crate) fn slots_match_draws(
    slots: &[MaterialSlotState],
    draws: &[MaterialDraw],
    scale: f32,
    resolve: impl FnMut(SystemMaterial) -> SystemMaterial,
) -> bool {
    slots_match_draws_by(slots.len(), |i| slots[i], draws, scale, resolve)
}

/// Updates the consecutive unchanged-frame counter for active synced native materials and
/// returns the desired `PresentFlag::materials` state: `Some(true)` when any material changed,
/// `Some(false)` once `STATIC_SETTLE_FRAMES` unchanged frames have passed, or `None` while
/// still settling.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn material_sync_flag(changed: bool, static_frames: &mut u8) -> Option<bool> {
    if changed {
        *static_frames = 0;
        Some(true)
    } else {
        *static_frames = static_frames.saturating_add(1);
        (*static_frames >= STATIC_SETTLE_FRAMES).then_some(false)
    }
}

/// The views to remove, last first, from views of these materials, `true` where spare: all but
/// the first spare of each material, so unmounting a few elements needn't keep their views.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "tvos")), allow(dead_code))]
pub(crate) fn surplus(views: &[(SystemMaterial, bool)]) -> Vec<usize> {
    (0..views.len()).rev().filter(|&k| views[k].1 && views[..k].iter().any(|&(m, spare)| spare && m == views[k].0)).collect()
}

/// The Metal layer's `presentsWithTransaction`, which native materials, a moving window frame,
/// a live resize, and a newly created window's order-in launch frame all need. One owner, so none
/// turns it off under another.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PresentFlag {
    moving: bool,
    materials: bool,
    live: bool,
    launch: bool,
    written: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl PresentFlag {
    /// Whether the layer presents with transactions.
    pub(crate) fn written(&self) -> bool {
        self.written
    }

    /// A window frame animation started or stopped. The value to write, when it changed.
    pub(crate) fn moving(&mut self, on: bool) -> Option<bool> {
        self.moving = on;
        self.write()
    }

    /// Native materials synced with the drawable switched on or off. The value to write, when it changed.
    pub(crate) fn materials(&mut self, on: bool) -> Option<bool> {
        self.materials = on;
        self.write()
    }

    /// The user started or stopped dragging the window's edge. The value to write, when it changed.
    pub(crate) fn live(&mut self, on: bool) -> Option<bool> {
        self.live = on;
        self.write()
    }

    /// A newly created window is presenting its first frame inside the order-in transaction.
    /// The value to write, when it changed.
    pub(crate) fn launch(&mut self, on: bool) -> Option<bool> {
        self.launch = on;
        self.write()
    }

    fn write(&mut self) -> Option<bool> {
        let on = self.moving || self.materials || self.live || self.launch;
        (on != self.written).then(|| { self.written = on; on })
    }
}

/// One corner radius for a rect: native materials take a single radius, so this uses the
/// largest corner, clamped to half the shorter side as Rune's own rounded rects are.
pub(crate) fn clamp_radius(radii: [f32; 4], width: f32, height: f32) -> f32 {
    radii.into_iter().fold(0.0f32, f32::max).min(width.min(height) * 0.5).max(0.0)
}

/// What a material element paints in Rune's own surface when no native view backs it: its
/// fill, or a neutral tint close to the material's average look when it has none.
pub(crate) fn fallback_fill(fill: Color, dark: bool) -> Color {
    if fill.a > 0.0 { return fill; }
    if dark { Color { r: 0.16, g: 0.16, b: 0.17, a: 0.94 } } else { Color { r: 0.96, g: 0.96, b: 0.97, a: 0.94 } }
}

/// How the shell hosts materials, from `RUNE_SYSTEM_MATERIAL`: unset for native views synced
/// with the drawable; `legacy` forces the pre-26 `NSVisualEffectView` path; `unsynced` moves
/// native views outside the drawable's transaction (to compare); `off` draws the fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Synced,
    Legacy,
    Unsynced,
    Off,
}

impl Mode {
    pub(crate) fn parse(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            Some("legacy") => Mode::Legacy,
            Some("unsynced") => Mode::Unsynced,
            Some("off" | "0") => Mode::Off,
            _ => Mode::Synced,
        }
    }

    #[cfg_attr(not(any(target_os = "macos", target_os = "tvos", all(target_os = "windows", feature = "windows-system-material"), all(unix, not(target_os = "ios"), not(target_os = "tvos"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn from_env() -> Mode {
        Mode::parse(rune_core::env::var("RUNE_SYSTEM_MATERIAL").as_deref())
    }

    /// Resolves which native material backs `material` given whether `NSGlassEffectView` is
    /// available: `Glass` falls back to `Popover` before macOS 26 and in legacy mode, while
    /// `Popover` and `Sidebar` stay as requested.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn resolve_with(self, material: SystemMaterial, has_glass: bool) -> SystemMaterial {
        match material {
            SystemMaterial::Glass if self == Mode::Legacy || !has_glass => SystemMaterial::Popover,
            other => other,
        }
    }
}
