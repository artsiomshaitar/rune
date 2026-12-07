//! An `El::cache` subtree drawn at the pose Rune's `P_SCALE` spring above it lands at
//! (`RasterPass::Land`): a second walk of its nodes that leaves only instances behind, while the
//! walk at the current pose keeps hit testing, element rects and every per-node record.
use super::*;

impl RuntimeCore {
    /// Draws cache node `i`, at `paint_index`, and its subtree at their landing pose into the
    /// scope `frame.active_cache` holds open for it, and leaves each per-node record as it was:
    /// `frame` comes back with only its instances' counts moved on.
    pub(super) fn paint_landed(&mut self, i: usize, paint_index: usize, mut frame: finish::PaintFrameInit) -> finish::PaintFrameInit {
        let layers = std::mem::take(&mut frame.layers);
        let walk = finish::PaintFrameInit { land: Some(i), ..frame };
        let node_at = |at: usize| if walk.tree_order { self.paint.layer_paint_order[at] } else { at };
        let inside = |mut j: usize| loop {
            match self.tree.nodes[j].parent {
                Some(p) if p == i => break true,
                Some(p) => j = p,
                None => break false,
            }
        };
        let end = (paint_index + 1..walk.n_nodes).find(|&at| !inside(node_at(at))).unwrap_or(walk.n_nodes);
        let kept = (self.paint.inh_scratch[i], self.paint.drawn[i], self.paint.drawn_scale[i], self.paint.seen[i]);
        let lazy = (self.paint.self_origin_delta.clone(), self.paint.offset_snap_now.clone(), self.paint.unturned_drawn.clone());
        let mut walk = self.walk(paint_index..end, walk);
        self.close_layers(None, &mut walk.layers, &mut walk.active_cache, &mut walk.glyph_count);
        (self.paint.inh_scratch[i], self.paint.drawn[i], self.paint.drawn_scale[i], self.paint.seen[i]) = kept;
        (self.paint.self_origin_delta, self.paint.offset_snap_now, self.paint.unturned_drawn) = lazy;
        finish::PaintFrameInit { layers, land: None, ..walk }
    }

    /// What a cache drawn at its landing pose inherits from `pinh`, its parent's at the current
    /// pose: the scales above at their targets, still, and snapped as they will be at rest.
    pub(super) fn landed_inh(&mut self, mut pinh: Inh) -> Inh {
        let parent_cold = pinh.cold;
        let mut cold = *self.paint.inh_cold_of(&pinh);
        let scale = cold.scale_target;
        let unscaled = (scale - 1.0).abs() <= 1e-5 && cold.anchor == cold.anchor_to;
        cold.blur *= scale / pinh.scale.max(1e-4);
        cold.still = (scale, cold.anchor, cold.anchor_to);
        cold.held = cold.still;
        cold.press_off_by = [0.0; 2];
        cold.snap_layer = if unscaled { 0 } else { self.paint.pixel_snap.rested(cold.snap_layer, None) };
        pinh.scale = scale;
        pinh.scale_motion = ScaleMotion::Still;
        pinh.set_held_moving(false);
        pinh.set_scale_tracked(false);
        pinh.cold = self.paint.store_inh_cold(parent_cold, cold);
        pinh
    }
}
