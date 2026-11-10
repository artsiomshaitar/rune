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

#[test]
fn layer_host_configured_and_detach_reattach_preserve_state_and_blend_mode() {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer1: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let layer2: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let view = |s: &u32, _: &mut Cx<u32>| -> El { col().size(100.0, 60.0).child(crate::text(format!("{s}"))) };
    let (_, state, _, mut cfg) = crate::App::new(AppSpec::new("embed-reattach", (100.0, 60.0), || 7u32, view))
        .srgb_blend(false)
        .into_parts(None);
    let spec = AppSpec::new("embed-reattach", (100.0, 60.0), || 7u32, view);
    // SAFETY: `layer1` is a valid retained `CAMetalLayer` outliving initial attachment.
    let host = unsafe {
        LayerHost::from_core_animation_layer_configured(
            Retained::as_ptr(&layer1) as *mut std::ffi::c_void,
            &spec,
            *state,
            (100.0, 60.0),
            2.0,
            true,
            Arc::new(|| {}),
            Some(std::mem::take(&mut cfg)),
        )
    };
    let Ok(mut host) = host else { return };
    assert!(host.has_surface());
    assert!(!host.runtime().srgb_blend());
    assert!(host.frame().drew);

    host.runtime_mut().update(|s, _| *s = 42);
    host.detach_surface();
    assert!(!host.has_surface());
    assert!(!host.frame().drew, "detached surface skips drawing while keeping state");

    // SAFETY: `layer2` is a valid retained `CAMetalLayer` outliving `host`.
    unsafe {
        host.attach_core_animation_layer(Retained::as_ptr(&layer2) as *mut std::ffi::c_void, (140.0, 90.0), 2.0)
            .expect("reattach second CAMetalLayer");
    }
    assert!(host.has_surface());
    assert!(!host.runtime().srgb_blend(), "reattach preserves linear blend mode");
    assert_eq!(host.runtime().state, 42, "reattach preserves runtime state");
    assert!(host.frame().drew);
    drop(host);
    drop(layer2);
    drop(layer1);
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
