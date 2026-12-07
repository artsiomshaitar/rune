use super::*;
use super::tests::pixels;
use crate::{Anim, Color, Cx, El, Env, Runtime, el};

/// A card that springs to 1.1 on focus over its plate: shadows, a fill that takes presses and a
/// label. `cached` puts the plate under `El::cache`.
#[derive(Clone, Copy)]
struct Card { cached: bool, focused: bool, shade: f32, presses: u32 }

fn card_view(s: &Card, _: &mut Cx<Card>) -> El {
    let still = |e: El| e.transition_motion(Anim::INSTANT, Anim::INSTANT);
    let mut plate = el().key("plate").size(120.0, 80.0).absolute(0.0, 0.0);
    if s.cached { plate = plate.cache(); }
    for k in 0..4 {
        plate = plate.child(still(el().size(120.0, 80.0).absolute(0.0, 0.0).radius(12.0)
            .shadow(2.0 + k as f32, 4.0 + 3.0 * k as f32, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.2 })));
    }
    plate = plate.child(still(el().key("face").size(120.0, 80.0).absolute(0.0, 0.0).radius(12.0)
        .fill(Color { r: s.shade, g: 0.4, b: 0.8, a: 1.0 }).on_press(|s: &mut Card| s.presses += 1)
        .child(crate::text("Card").color(Color::WHITE))));
    el().size(200.0, 160.0).child(el().key("card").size(120.0, 80.0).absolute(40.0, 40.0)
        .scale(if s.focused { 1.1 } else { 1.0 }).scale_motion(crate::Spring::new(0.3, 0.0)).child(plate))
}

struct Rig<'a> { gpu: &'a Gpu, target: &'a Offscreen, renderer: Renderer, rt: Runtime<Card> }

impl<'a> Rig<'a> {
    fn new(gpu: &'a Gpu, target: &'a Offscreen, cached: bool) -> Self {
        let rt = Runtime::new(Card { cached, focused: false, shade: 0.2, presses: 0 }, card_view, (200.0, 160.0), Env::new(true, 1.0));
        let mut rig = Self { gpu, target, renderer: Renderer::new(&gpu.device, OFFSCREEN_FORMAT), rt };
        rig.settle();
        rig
    }

    /// One frame: whether the window wants another, and its pixels.
    fn frame(&mut self) -> (bool, Vec<u8>) {
        let wants = self.rt.frame(1.0 / 60.0);
        self.renderer.prepare(&self.gpu.device, &self.gpu.queue, &mut self.rt.text.atlas, &self.rt.instances, (200, 160));
        (wants, pixels(self.gpu, &self.renderer, self.target))
    }

    fn settle(&mut self) -> Vec<u8> {
        for _ in 0..600 {
            let (wants, out) = self.frame();
            if !wants { return out; }
        }
        panic!("the card comes to rest");
    }

    /// Whether this frame drew the plate through its cache's scope.
    fn cached(&self) -> bool {
        self.rt.instances.iter().any(|i| i.params[1] == KIND_LAYER && i.params[3] == 1.0)
    }

    /// Whether it composited the plate from its texture without drawing its shadows.
    fn composited(&self) -> bool {
        self.cached() && !self.rt.instances.iter().any(|i| i.params[1] == crate::render::KIND_SHADOW)
    }
}

#[test]
fn a_cache_under_a_scale_spring_rests_on_the_pixels_it_draws_uncached() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 200, 160);
    let mut rigs = [false, true].map(|cached| Rig::new(&gpu, &target, cached));
    let [plain, cached] = rigs.each_mut().map(|rig| {
        rig.rt.update(|s, _| s.focused = true);
        rig.settle()
    });
    let max_diff = cached.iter().zip(&plain).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "at rest the cached card draws what the uncached one does (max_diff={max_diff})");
    assert!(rigs[1].composited(), "the plate stays cached");
}

/// Focuses the card, runs `frames` frames of its spring, then applies `f` in a commit and runs
/// the spring out: how many frames drew into the plate's texture and how many drew it live.
fn commit_mid_spring(frames: usize, f: impl FnOnce(&mut Card)) -> Option<(usize, usize)> {
    let gpu = Gpu::test_headless()?;
    let target = Offscreen::new(&gpu.device, 200, 160);
    let mut rig = Rig::new(&gpu, &target, true);
    rig.rt.update(|s, _| s.focused = true);
    for _ in 0..frames {
        assert!(rig.frame().0, "the spring is still running");
    }
    rig.rt.update(|s, tx| { f(s); tx.instant(); });
    let (mut rasters, mut live) = (0, 0);
    for _ in 0..600 {
        let (wants, _) = rig.frame();
        rasters += usize::from(rig.renderer.layer_stats().extra_passes > 0);
        live += usize::from(!rig.cached());
        if !wants { return Some((rasters, live)); }
    }
    panic!("the card comes to rest");
}

#[test]
fn a_commit_mid_spring_that_changes_nothing_rasterizes_nothing_and_draws_nothing_live() {
    let Some((rasters, live)) = commit_mid_spring(5, |s| s.presses += 0) else { return };
    assert_eq!((rasters, live), (0, 0));
}

#[test]
fn a_commit_mid_spring_that_changes_the_content_rasterizes_it_once() {
    let Some((rasters, live)) = commit_mid_spring(5, |s| s.shade = 0.9) else { return };
    assert_eq!((rasters, live), (1, 0));
}

#[test]
fn a_press_at_the_edge_of_a_cached_card_mid_spring_lands_where_it_does_uncached() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 200, 160);
    let presses = [false, true].map(|cached| {
        let mut rig = Rig::new(&gpu, &target, cached);
        rig.rt.update(|s, _| s.focused = true);
        for _ in 0..4 { rig.frame(); }
        let mut hits = Vec::new();
        for at in 0..4 {
            let face = rig.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("face")).expect("face listed").rect;
            assert!(face[2] > 120.5 && face[2] < 131.5, "mid-spring: {face:?}");
            let (x0, y0, x1, y1) = (face[0], face[1], face[0] + face[2], face[1] + face[3]);
            let (x, y) = [(x0 + 0.5, y0 + 0.5), (x0 - 0.5, y0 + 10.0), (x1 - 0.5, y1 - 0.5), (x1 + 0.5, y1 - 10.0)][at];
            let before = rig.rt.state.presses;
            rig.rt.pointer_move(x, y);
            rig.rt.pointer_down(x, y);
            rig.rt.pointer_up(x, y);
            rig.frame();
            hits.push(rig.rt.state.presses > before);
        }
        assert!(cached == rig.composited(), "the plate is composited from its texture only when cached");
        hits
    });
    assert_eq!(presses[0], [true, false, true, false]);
    assert_eq!(presses[1], presses[0], "the cached card takes presses where the uncached one does");
}
