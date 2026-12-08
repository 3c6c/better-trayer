//! Canonical 16x16 vector icon library (`HANDOFF.md §7`).
//!
//! Pure `tiny-skia` paths with 1.5px canonical stroke, round caps/joins, and zero icon-font dependencies.

use tiny_skia::{
    Color as SkiaColor, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::config::Color;

/// Internal UI glyphs drawn in the 16x16 canonical coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VectorIcon {
    ChevronUp,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Close,
    ArrowDown,
    Plus,
    Check,
    Filter,
    Launch,
    Eye,
    EyeOff,
    Customize,
    Search,
    External,
    RadioUnchecked,
    RadioChecked,
    FallbackApp,
}

#[must_use]
pub fn to_skia_color(c: Color) -> SkiaColor {
    SkiaColor::from_rgba8(c.r, c.g, c.b, c.a)
}

#[must_use]
fn icon_stroke(scale: f32) -> Stroke {
    Stroke {
        width: (1.5 * scale).max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn stroke_path(pixmap: &mut Pixmap, path: &Path, color: Color, scale: f32, transform: Transform) {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(to_skia_color(color));
    let stroke = icon_stroke(scale);
    pixmap.stroke_path(path, &paint, &stroke, transform, None);
}

fn fill_path(pixmap: &mut Pixmap, path: &Path, color: Color, transform: Transform) {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(to_skia_color(color));
    pixmap.fill_path(path, &paint, tiny_skia::FillRule::Winding, transform, None);
}

/// Draw a canonical vector icon into `pixmap` at top-left `(x, y)` scaled to `size x size`.
#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive match table for the 18 canonical vector glyphs"
)]
pub fn draw_vector_icon(
    pixmap: &mut Pixmap,
    icon: VectorIcon,
    x: f32,
    y: f32,
    size: f32,
    color: Color,
    bg_color: Color,
) {
    let scale = size / 16.0;
    let tf = Transform::from_scale(scale, scale).post_translate(x, y);

    match icon {
        VectorIcon::ChevronUp => {
            let mut pb = PathBuilder::new();
            pb.move_to(4.0, 10.0);
            pb.line_to(8.0, 6.0);
            pb.line_to(12.0, 10.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::ChevronDown => {
            let mut pb = PathBuilder::new();
            pb.move_to(4.0, 6.0);
            pb.line_to(8.0, 10.0);
            pb.line_to(12.0, 6.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::ChevronLeft => {
            let mut pb = PathBuilder::new();
            pb.move_to(10.0, 4.0);
            pb.line_to(6.0, 8.0);
            pb.line_to(10.0, 12.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::ChevronRight => {
            let mut pb = PathBuilder::new();
            pb.move_to(6.0, 4.0);
            pb.line_to(10.0, 8.0);
            pb.line_to(6.0, 12.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Close => {
            let mut pb = PathBuilder::new();
            pb.move_to(4.5, 4.5);
            pb.line_to(11.5, 11.5);
            pb.move_to(11.5, 4.5);
            pb.line_to(4.5, 11.5);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::ArrowDown => {
            let mut pb = PathBuilder::new();
            pb.move_to(8.0, 3.0);
            pb.line_to(8.0, 12.0);
            pb.move_to(4.5, 8.5);
            pb.line_to(8.0, 12.0);
            pb.line_to(11.5, 8.5);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Plus => {
            let mut pb = PathBuilder::new();
            pb.move_to(3.5, 8.0);
            pb.line_to(12.5, 8.0);
            pb.move_to(8.0, 3.5);
            pb.line_to(8.0, 12.5);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Check => {
            let mut pb = PathBuilder::new();
            pb.move_to(3.5, 8.0);
            pb.line_to(6.5, 11.0);
            pb.line_to(12.5, 5.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Filter => {
            let mut pb = PathBuilder::new();
            pb.move_to(2.5, 3.5);
            pb.line_to(13.5, 3.5);
            pb.line_to(9.5, 8.5);
            pb.line_to(9.5, 12.0);
            pb.line_to(6.5, 13.0);
            pb.line_to(6.5, 8.5);
            pb.close();
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Launch => {
            let mut pb = PathBuilder::new();
            pb.move_to(4.0, 3.5);
            pb.line_to(12.0, 8.0);
            pb.line_to(4.0, 12.5);
            pb.close();
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::Eye | VectorIcon::EyeOff => {
            let mut pb = PathBuilder::new();
            pb.move_to(2.0, 8.0);
            pb.cubic_to(5.0, 2.5, 11.0, 2.5, 14.0, 8.0);
            pb.cubic_to(11.0, 13.5, 5.0, 13.5, 2.0, 8.0);
            pb.close();
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
            if let Some(pupil) = PathBuilder::from_circle(8.0, 8.0, 2.0) {
                stroke_path(pixmap, &pupil, color, 1.0, tf);
            }
            if icon == VectorIcon::EyeOff {
                let mut slash = PathBuilder::new();
                slash.move_to(3.0, 3.0);
                slash.line_to(13.0, 13.0);
                if let Some(p) = slash.finish() {
                    stroke_path(pixmap, &p, color, 1.0, tf);
                }
            }
        }
        VectorIcon::Customize => {
            let mut rails = PathBuilder::new();
            rails.move_to(2.5, 5.0);
            rails.line_to(5.0, 5.0);
            rails.move_to(9.0, 5.0);
            rails.line_to(13.5, 5.0);
            rails.move_to(2.5, 11.0);
            rails.line_to(8.0, 11.0);
            rails.move_to(12.0, 11.0);
            rails.line_to(13.5, 11.0);
            if let Some(p) = rails.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
            for (cx, cy) in [(7.0, 5.0), (10.0, 11.0)] {
                if let Some(knob) = PathBuilder::from_circle(cx, cy, 2.0) {
                    fill_path(pixmap, &knob, bg_color, tf);
                    stroke_path(pixmap, &knob, color, 1.0, tf);
                }
            }
        }
        VectorIcon::Search => {
            if let Some(lens) = PathBuilder::from_circle(6.5, 6.5, 4.2) {
                stroke_path(pixmap, &lens, color, 1.0, tf);
            }
            let mut handle = PathBuilder::new();
            handle.move_to(10.5, 10.5);
            handle.line_to(13.5, 13.5);
            if let Some(p) = handle.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::External => {
            let mut pb = PathBuilder::new();
            pb.move_to(8.0, 3.5);
            pb.line_to(12.5, 3.5);
            pb.line_to(12.5, 8.0);
            pb.move_to(12.5, 3.5);
            pb.line_to(6.0, 10.0);
            pb.move_to(5.5, 4.0);
            pb.line_to(3.5, 4.0);
            pb.line_to(3.5, 12.5);
            pb.line_to(12.0, 12.5);
            pb.line_to(12.0, 10.0);
            if let Some(p) = pb.finish() {
                stroke_path(pixmap, &p, color, 1.0, tf);
            }
        }
        VectorIcon::RadioUnchecked | VectorIcon::RadioChecked => {
            if let Some(outer) = PathBuilder::from_circle(8.0, 8.0, 5.0) {
                stroke_path(pixmap, &outer, color, 1.0, tf);
            }
            if icon == VectorIcon::RadioChecked
                && let Some(inner) = PathBuilder::from_circle(8.0, 8.0, 2.2)
            {
                fill_path(pixmap, &inner, color, tf);
            }
        }
        VectorIcon::FallbackApp => {
            if let Some(box_rect) = tiny_skia::Rect::from_xywh(3.0, 3.0, 10.0, 10.0) {
                let path = PathBuilder::from_rect(box_rect);
                stroke_path(pixmap, &path, color, 1.0, tf);
            }
            if let Some(dot) = PathBuilder::from_circle(8.0, 8.0, 1.8) {
                fill_path(pixmap, &dot, color, tf);
            }
        }
    }
}
