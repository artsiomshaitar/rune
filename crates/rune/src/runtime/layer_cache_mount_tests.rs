use super::*;
use super::tests::{near, pixels, rgba};
use crate::{Anim, Color, Cx, El, Env, Runtime, el};

/// A focusable card: its shadow plate is an `El::cache` child under the card's `El::scale`
/// spring. `keep` leaves the plate mounted at opacity 0 while unfocused instead of unmounting it.
/// The plate's shadows mount without an entrance of their own: each one's default fade-in would
/// be motion inside the cache, which draws it live until the last fade settles.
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
                .shadow(2.0 + k as f32, 4.0 + 3.0 * k as f32, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.08 })
                .transition_motion(Anim::INSTANT, Anim::INSTANT));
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
    first_bytes: u64,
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
        if cost.frames == 0 { cost.first_bytes = stats.bytes; }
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
fn a_cache_mounted_again_with_a_focus_scale_spring_composites_the_texture_it_left() {
    let Some(cost) = focus_cost(false) else { return };
    assert_eq!((cost.rasters, cost.live), (0, 0), "{cost:?}");
    assert_eq!((cost.first_bytes, cost.peak_bytes, cost.end_bytes), (PLATE, PLATE, PLATE), "{cost:?}");
}

#[test]
fn a_kept_cache_shown_with_a_focus_scale_spring_composites_the_texture_it_kept() {
    let Some(cost) = focus_cost(true) else { return };
    assert_eq!((cost.rasters, cost.live), (0, 0), "{cost:?}");
    assert_eq!((cost.first_bytes, cost.peak_bytes, cost.end_bytes), (PLATE, PLATE, PLATE), "{cost:?}");
}

#[derive(Clone, Copy)]
struct Cards { first: bool, second: bool, third: bool }

fn cards_view(s: &Cards, _: &mut Cx<Cards>) -> El {
    let card = |key: &str, x: f32, c: Color| {
        el().key(key).size(24.0, 24.0).absolute(x, 4.0).cache().fill(c)
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
            .child(el().size(10.0, 10.0).fill(Color::WHITE))
    };
    let mut root = el().size(64.0, 32.0).child(
        card("first", 4.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .opacity(if s.first { 1.0 } else { 0.0 }).opacity_motion(Anim::INSTANT),
    );
    if s.second {
        root = root.child(card("second", 36.0, Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }));
    }
    if s.third {
        root = root.child(card("third", 20.0, Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }));
    }
    root
}

const CARD: u64 = 64 * 64 * 8;

struct Cached { gpu: Gpu, target: Offscreen, renderer: Renderer, rt: Runtime<Cards> }

impl Cached {
    fn new(budget: u64) -> Option<Self> {
        let gpu = Gpu::test_headless()?;
        let target = Offscreen::new(&gpu.device, 64, 32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.set_cache_budget(budget);
        let rt = Runtime::new(Cards { first: true, second: true, third: false }, cards_view, (64.0, 32.0), Env::new(true, 1.0));
        let mut cached = Self { gpu, target, renderer, rt };
        cached.frame();
        Some(cached)
    }

    fn frame(&mut self) -> Vec<u8> {
        self.rt.frame(1.0 / 60.0);
        self.renderer.prepare(&self.gpu.device, &self.gpu.queue, &mut self.rt.text.atlas, &self.rt.instances, (64, 32));
        pixels(&self.gpu, &self.renderer, &self.target)
    }

    /// Applies `f` and then commits once more, so an element mounted after it is a new node.
    fn set(&mut self, f: impl FnOnce(&mut Cards)) -> Vec<u8> {
        self.rt.update(|s, tx| { f(s); tx.instant(); });
        self.frame();
        self.rt.invalidate();
        self.frame()
    }
}

#[test]
fn a_cache_mounted_again_draws_the_texture_it_left() {
    let Some(mut c) = Cached::new(DEFAULT_CACHE_BUDGET) else { return };
    assert_eq!(c.renderer.layer_stats().bytes, 2 * CARD);
    c.set(|s| s.second = false);
    assert_eq!(c.renderer.layer_stats().bytes, 2 * CARD, "the unmounted card's texture is kept");
    let allocations = c.renderer.layer_stats().allocations;
    c.rt.update(|s, tx| { s.second = true; tx.instant(); });
    let out = c.frame();
    assert_eq!(c.renderer.layer_stats().extra_passes, 0, "the card mounted again draws nothing new");
    assert_eq!(c.renderer.layer_stats().allocations, allocations);
    near(&out[(16 * 64 + 40) * 4..][..4], rgba([0.0, 0.0, 1.0, 1.0]));
}

#[test]
fn a_hidden_mounted_cache_outlives_an_unmounted_one_under_the_budget() {
    let Some(mut c) = Cached::new(2 * CARD) else { return };
    c.set(|s| s.first = false);
    c.set(|s| s.second = false);
    c.set(|s| s.third = true);
    assert_eq!(c.renderer.layer_stats().bytes, 2 * CARD, "the hidden card and the mounted one");
    c.rt.update(|s, tx| { s.first = true; tx.instant(); });
    let out = c.frame();
    assert_eq!(c.renderer.layer_stats().extra_passes, 0, "the hidden card kept its texture");
    near(&out[(16 * 64 + 8) * 4..][..4], rgba([1.0, 0.0, 0.0, 1.0]));
}
