use super::*;
use super::tests::pixels;
use crate::{Anim, Color, Cx, El, Env, Runtime, el};

/// A focusable card: its shadow plate is an `El::cache` child under the card's `El::scale`
/// spring. `keep` leaves the plate mounted at opacity 0 while unfocused instead of unmounting it.
#[derive(Clone, Copy)]
struct Card { focused: bool, keep: bool }

fn card_view(s: &Card, _: &mut Cx<Card>) -> El {
    let shown = s.focused || s.keep;
    let mut card = el().key("card").size(120.0, 80.0).absolute(40.0, 40.0)
        .scale(if s.focused { 1.1 } else { 1.0 })
        .scale_motion(crate::Spring::new(0.3, 0.0));
    if shown {
        let mut plate = el().key("plate").size(120.0, 80.0).absolute(0.0, 0.0).cache()
            .opacity(if s.focused { 1.0 } else { 0.0 }).opacity_motion(Anim::INSTANT)
            .transition_motion(Anim::INSTANT, Anim::INSTANT);
        for k in 0..12 {
            plate = plate.child(el().size(120.0, 80.0).absolute(0.0, 0.0).radius(12.0)
                .shadow(2.0 + k as f32, 4.0 + 3.0 * k as f32, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.08 }));
        }
        card = card.child(plate);
    }
    el().size(200.0, 160.0).child(card.child(el().key("poster").size(120.0, 80.0).absolute(0.0, 0.0).fill(Color::WHITE)))
}

/// What the plate cost per frame from the focus commit until the window stops asking for frames.
#[derive(Debug, Default)]
struct FocusCost {
    frames: usize,
    /// Frames that drew into the plate's texture (`LayerStats::extra_passes`).
    rasters: usize,
    /// Frames that drew the plate's primitives straight into the window instead of compositing
    /// its texture.
    live: usize,
    peak_bytes: u64,
    end_bytes: u64,
}

/// Focuses, unfocuses, commits once more (so a plate mounted again is a new node), then measures
/// a second focus press, so the keep-mounted plate has a texture from the first one.
fn focus_cost(keep: bool) -> Option<FocusCost> {
    let gpu = Gpu::test_headless()?;
    let target = Offscreen::new(&gpu.device, 200, 160);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(Card { focused: false, keep }, card_view, (200.0, 160.0), Env::new(true, 1.0));
    let run = |rt: &mut Runtime<Card>, renderer: &mut Renderer| {
        let wants = rt.frame(1.0 / 60.0);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (200, 160));
        let _ = pixels(&gpu, renderer, &target);
        wants
    };
    let settle = |rt: &mut Runtime<Card>, renderer: &mut Renderer| {
        let mut frames = 0;
        while run(rt, renderer) { frames += 1; assert!(frames < 600, "the card comes to rest"); }
    };
    settle(&mut rt, &mut renderer);
    let unfocused = rt.instances.len();
    for focused in [true, false] {
        rt.update(|s, _| s.focused = focused);
        settle(&mut rt, &mut renderer);
    }
    rt.invalidate();
    settle(&mut rt, &mut renderer);
    rt.update(|s, _| s.focused = true);
    let mut cost = FocusCost::default();
    loop {
        let wants = run(&mut rt, &mut renderer);
        let stats = renderer.layer_stats();
        let cached = rt.instances.iter().any(|i| i.params[1] == KIND_LAYER && i.params[3] == 1.0);
        cost.frames += 1;
        cost.rasters += usize::from(stats.extra_passes > 0);
        cost.live += usize::from(!cached && rt.instances.len() > unfocused);
        cost.peak_bytes = cost.peak_bytes.max(stats.bytes);
        cost.end_bytes = stats.bytes;
        if !wants { break; }
        assert!(cost.frames < 600, "the focus spring lands");
    }
    Some(cost)
}

/// The plate's texture: its 120x80 rect and shadows land in the 256x256 bucket.
const PLATE: u64 = 256 * 256 * 8;

#[test]
fn a_cache_mounted_with_a_focus_scale_spring_draws_live_until_it_rests_then_rasterizes() {
    let Some(cost) = focus_cost(false) else { return };
    assert_eq!(cost.live, cost.frames - 1, "{cost:?}");
    assert_eq!(cost.rasters, 1, "{cost:?}");
    assert_eq!((cost.peak_bytes, cost.end_bytes), (2 * PLATE, 2 * PLATE), "the unmounted plate's texture is still held: {cost:?}");
}

#[test]
fn a_kept_cache_shown_with_a_focus_scale_spring_draws_live_until_it_lands() {
    let Some(cost) = focus_cost(true) else { return };
    assert_eq!(cost.live, cost.frames - 1, "{cost:?}");
    assert_eq!(cost.rasters, 0, "{cost:?}");
    assert_eq!((cost.peak_bytes, cost.end_bytes), (PLATE, PLATE), "{cost:?}");
}
