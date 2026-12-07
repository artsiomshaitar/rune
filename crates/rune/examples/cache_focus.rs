//! Cards that grow on a spring when pressed, each drawn through `El::cache`: its shadows and
//! label raster once, at the scale the card lands at, and composite scaled while it grows.
//!
//! Headless trace and motion audit (`scripts/motion-audit/run.sh` records both):
//!   cargo run -p rune --features tooling --example cache_focus -- --script scripts/motion-audit/scenarios/cache-focus.json --trace t.jsonl --trace-all
use rune::{AppSpec, Color, Cx, El, Spring, TextStyle, el, oklch, row, text};

struct State {
    focused: Option<usize>,
}

fn card(s: &State, k: usize) -> El {
    let mut face = el()
        .key(format!("face-{k}"))
        .size(120.0, 80.0)
        .cache()
        .radius(12.0)
        .fill(oklch(0.42, 0.08, 250.0 + 40.0 * k as f32))
        .padding(10.0)
        .child(text(format!("Card {}", k + 1)).font(TextStyle::new(15.0, 600.0)).color(Color::WHITE));
    for d in 0..6 {
        face = face.shadow(2.0 + d as f32, 4.0 + 3.0 * d as f32, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.1 });
    }
    el().key(format!("card-{k}"))
        .size(120.0, 80.0)
        .scale(if s.focused == Some(k) { 1.1 } else { 1.0 })
        .scale_motion(Spring::new(0.3, 0.0))
        .on_press(move |s: &mut State| s.focused = if s.focused == Some(k) { None } else { Some(k) })
        .child(face)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    row()
        .w_full()
        .h_full()
        .padding(40.0)
        .gap(32.0)
        .fill(oklch(0.18, 0.01, 250.0))
        .children((0..3).map(|k| card(s, k)))
}

fn main() {
    rune::run(AppSpec::new("Cache focus", (520.0, 200.0), || State { focused: None }, view));
}
