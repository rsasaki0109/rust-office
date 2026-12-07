//! Painter for the display-only slide model ([`office_impress::ViewDeck`]).
//!
//! Draws rich text (runs, alignment, bullets, anchoring), preset shapes with
//! rotation, cropped/rotated pictures, connectors, tables and charts.

use std::collections::HashMap;
use std::sync::Arc;

use egui::epaint::{Mesh, PathShape, Vertex};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Color32, Context, FontFamily, FontId, Galley, Painter, Pos2, Rect, Shape, TextureHandle,
    TextureOptions, Vec2,
};
use office_impress::{
    Align as TextAlign, Anchor, ChartElement, ChartKind, Element, Geometry, LineElement,
    PictureElement, PtRect, Rgb, ShapeElement, Stroke, TableElement, TextFrame, ViewDeck,
    ViewSlide,
};

/// GPU textures for pictures in a deck, keyed by their shared image bytes.
#[derive(Default)]
pub struct DeckTextures {
    entries: HashMap<usize, (Arc<Vec<u8>>, Option<TextureHandle>)>,
}

impl DeckTextures {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn get(&mut self, ctx: &Context, data: &Arc<Vec<u8>>) -> Option<egui::TextureId> {
        let key = Arc::as_ptr(data) as usize;
        let entry = self.entries.entry(key).or_insert_with(|| {
            let texture = crate::slides::slide_image(data).ok().map(|image| {
                ctx.load_texture(format!("deck_image_{key}"), image, TextureOptions::LINEAR)
            });
            (data.clone(), texture)
        });
        entry.1.as_ref().map(|t| t.id())
    }
}

fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Maps slide points to screen pixels.
#[derive(Clone, Copy)]
struct View {
    origin: Pos2,
    scale: f32,
}

impl View {
    fn pos(self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x * self.scale, y * self.scale)
    }
    fn rect(self, r: PtRect) -> Rect {
        Rect::from_min_size(self.pos(r.x, r.y), Vec2::new(r.w, r.h) * self.scale)
    }
}

/// Paint one slide of `deck` into `rect` (which should have the deck's aspect ratio).
pub fn paint_view_slide(
    ui: &egui::Ui,
    rect: Rect,
    deck: &ViewDeck,
    slide: &ViewSlide,
    textures: &mut DeckTextures,
) {
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let ctx = ui.ctx();
    let view = View {
        origin: rect.min,
        scale: rect.width() / deck.width_pt.max(1.0),
    };
    painter.rect_filled(
        rect,
        0.0,
        color(slide.background.unwrap_or([255, 255, 255])),
    );
    for element in &slide.elements {
        match element {
            Element::Shape(shape) => paint_shape(ctx, &painter, view, shape),
            Element::Picture(picture) => paint_picture(ctx, &painter, view, picture, textures),
            Element::Line(line) => paint_line(&painter, view, line),
            Element::Table(table) => paint_table(ctx, &painter, view, table),
            Element::Chart(chart) => paint_chart(ctx, &painter, view, chart),
        }
    }
}

// ------------------------------------------------------------------ shapes

/// Outline of a preset geometry in unit coordinates (0..1).
fn outline(geometry: Geometry, w: f32, h: f32) -> Vec<(f32, f32)> {
    let ellipse = |n: usize| {
        (0..n)
            .map(|i| {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                (0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin())
            })
            .collect::<Vec<_>>()
    };
    let regular = |n: usize, start: f32| {
        (0..n)
            .map(|i| {
                let a = start + i as f32 / n as f32 * std::f32::consts::TAU;
                (0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin())
            })
            .collect::<Vec<_>>()
    };
    match geometry {
        Geometry::Rect => vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
        Geometry::RoundRect => {
            // Corner radius: 1/6 of the shorter side (PowerPoint's default).
            let r = w.min(h) / 6.0;
            let (rx, ry) = (r / w.max(1e-3), r / h.max(1e-3));
            let mut pts = Vec::new();
            for (cx, cy, start) in [
                (1.0 - rx, ry, -90.0f32),
                (1.0 - rx, 1.0 - ry, 0.0),
                (rx, 1.0 - ry, 90.0),
                (rx, ry, 180.0),
            ] {
                for i in 0..=6 {
                    let a = (start + i as f32 * 15.0).to_radians();
                    pts.push((cx + rx * a.cos(), cy + ry * a.sin()));
                }
            }
            pts
        }
        Geometry::Ellipse => ellipse(64),
        Geometry::Triangle => vec![(0.5, 0.0), (1.0, 1.0), (0.0, 1.0)],
        Geometry::RightTriangle => vec![(0.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
        Geometry::Diamond => vec![(0.5, 0.0), (1.0, 0.5), (0.5, 1.0), (0.0, 0.5)],
        Geometry::Parallelogram => vec![(0.25, 0.0), (1.0, 0.0), (0.75, 1.0), (0.0, 1.0)],
        Geometry::Trapezoid => vec![(0.25, 0.0), (0.75, 0.0), (1.0, 1.0), (0.0, 1.0)],
        Geometry::Pentagon => regular(5, -std::f32::consts::FRAC_PI_2),
        Geometry::Hexagon => vec![
            (0.25, 0.0),
            (0.75, 0.0),
            (1.0, 0.5),
            (0.75, 1.0),
            (0.25, 1.0),
            (0.0, 0.5),
        ],
        Geometry::Octagon => {
            let k = 0.29;
            vec![
                (k, 0.0),
                (1.0 - k, 0.0),
                (1.0, k),
                (1.0, 1.0 - k),
                (1.0 - k, 1.0),
                (k, 1.0),
                (0.0, 1.0 - k),
                (0.0, k),
            ]
        }
        Geometry::RightArrow => vec![
            (0.0, 0.25),
            (0.6, 0.25),
            (0.6, 0.0),
            (1.0, 0.5),
            (0.6, 1.0),
            (0.6, 0.75),
            (0.0, 0.75),
        ],
        Geometry::LeftArrow => vec![
            (1.0, 0.25),
            (1.0, 0.75),
            (0.4, 0.75),
            (0.4, 1.0),
            (0.0, 0.5),
            (0.4, 0.0),
            (0.4, 0.25),
        ],
        Geometry::UpArrow => vec![
            (0.25, 1.0),
            (0.25, 0.4),
            (0.0, 0.4),
            (0.5, 0.0),
            (1.0, 0.4),
            (0.75, 0.4),
            (0.75, 1.0),
        ],
        Geometry::DownArrow => vec![
            (0.25, 0.0),
            (0.75, 0.0),
            (0.75, 0.6),
            (1.0, 0.6),
            (0.5, 1.0),
            (0.0, 0.6),
            (0.25, 0.6),
        ],
        Geometry::Chevron => vec![
            (0.0, 0.0),
            (0.7, 0.0),
            (1.0, 0.5),
            (0.7, 1.0),
            (0.0, 1.0),
            (0.3, 0.5),
        ],
        Geometry::HomePlate => vec![(0.0, 0.0), (0.8, 0.0), (1.0, 0.5), (0.8, 1.0), (0.0, 1.0)],
        Geometry::Star5 => (0..10)
            .map(|i| {
                let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                let r = if i % 2 == 0 { 0.5 } else { 0.19 };
                (0.5 + r * a.cos(), 0.5 + r * a.sin())
            })
            .collect(),
        Geometry::Plus => {
            let (a, b) = (0.25, 0.75);
            vec![
                (a, 0.0),
                (b, 0.0),
                (b, a),
                (1.0, a),
                (1.0, b),
                (b, b),
                (b, 1.0),
                (a, 1.0),
                (a, b),
                (0.0, b),
                (0.0, a),
                (a, a),
            ]
        }
    }
}

fn rotate(p: Pos2, center: Pos2, degrees: f32) -> Pos2 {
    if degrees == 0.0 {
        return p;
    }
    let (s, c) = degrees.to_radians().sin_cos();
    let d = p - center;
    center + Vec2::new(d.x * c - d.y * s, d.x * s + d.y * c)
}

fn cross(o: Pos2, a: Pos2, b: Pos2) -> f32 {
    (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x)
}

/// Ear-clipping triangulation of a simple polygon.
fn triangulate(points: &[Pos2]) -> Vec<u32> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    let mut idx: Vec<usize> = if area > 0.0 {
        (0..n).collect()
    } else {
        (0..n).rev().collect()
    };
    let mut out = Vec::new();
    let mut guard = 0;
    while idx.len() > 3 && guard < n * n {
        guard += 1;
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (points[ia], points[ib], points[ic]);
            if cross(a, b, c) <= 0.0 {
                continue; // reflex corner
            }
            let inside = idx.iter().any(|&j| {
                if j == ia || j == ib || j == ic {
                    return false;
                }
                let p = points[j];
                cross(a, b, p) > 0.0 && cross(b, c, p) > 0.0 && cross(c, a, p) > 0.0
            });
            if inside {
                continue;
            }
            out.extend([ia as u32, ib as u32, ic as u32]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if idx.len() == 3 {
        out.extend(idx.iter().map(|&i| i as u32));
    } else {
        // Degenerate polygon: fall back to a fan.
        out.clear();
        for i in 1..n - 1 {
            out.extend([0, i as u32, i as u32 + 1]);
        }
    }
    out
}

fn fill_polygon(painter: &Painter, points: &[Pos2], fill: Color32) {
    let mut mesh = Mesh::default();
    for &p in points {
        mesh.colored_vertex(p, fill);
    }
    mesh.indices = triangulate(points);
    painter.add(Shape::mesh(mesh));
}

fn paint_shape(ctx: &Context, painter: &Painter, view: View, shape: &ShapeElement) {
    let rect = view.rect(shape.rect);
    if shape.fill.is_some() || shape.stroke.is_some() {
        let points: Vec<Pos2> = outline(shape.geometry, rect.width(), rect.height())
            .into_iter()
            .map(|(u, v)| {
                rotate(
                    rect.min + Vec2::new(u * rect.width(), v * rect.height()),
                    rect.center(),
                    shape.rotation,
                )
            })
            .collect();
        if let Some(fill) = shape.fill {
            fill_polygon(painter, &points, color(fill));
        }
        if let Some(stroke) = shape.stroke {
            painter.add(PathShape::closed_line(
                points,
                egui::Stroke::new((stroke.width_pt * view.scale).max(0.5), color(stroke.color)),
            ));
        }
    }
    if let Some(text) = &shape.text {
        paint_text(ctx, painter, rect, text, view.scale);
    }
}

fn paint_line(painter: &Painter, view: View, line: &LineElement) {
    let a = view.pos(line.from.0, line.from.1);
    let b = view.pos(line.to.0, line.to.1);
    let width = (line.stroke.width_pt * view.scale).max(0.5);
    let stroke = egui::Stroke::new(width, color(line.stroke.color));
    painter.line_segment([a, b], stroke);
    let head = |tip: Pos2, from: Pos2| {
        let dir = (tip - from).normalized();
        if !dir.x.is_finite() {
            return;
        }
        let size = (width * 3.0).max(6.0);
        let normal = Vec2::new(-dir.y, dir.x);
        let base = tip - dir * size;
        painter.add(Shape::convex_polygon(
            vec![tip, base + normal * size * 0.5, base - normal * size * 0.5],
            color(line.stroke.color),
            egui::Stroke::NONE,
        ));
    };
    if line.tail_arrow {
        head(b, a);
    }
    if line.head_arrow {
        head(a, b);
    }
}

fn paint_picture(
    ctx: &Context,
    painter: &Painter,
    view: View,
    picture: &PictureElement,
    textures: &mut DeckTextures,
) {
    let rect = view.rect(picture.rect);
    let [l, t, r, b] = picture.crop;
    let corners = [
        (rect.left_top(), Pos2::new(l, t)),
        (rect.right_top(), Pos2::new(r, t)),
        (rect.right_bottom(), Pos2::new(r, b)),
        (rect.left_bottom(), Pos2::new(l, b)),
    ];
    let positions: Vec<Pos2> = corners
        .iter()
        .map(|(p, _)| rotate(*p, rect.center(), picture.rotation))
        .collect();
    match textures.get(ctx, &picture.data) {
        Some(texture) => {
            let mut mesh = Mesh::with_texture(texture);
            for (pos, (_, uv)) in positions.iter().zip(corners) {
                mesh.vertices.push(Vertex {
                    pos: *pos,
                    uv,
                    color: Color32::WHITE,
                });
            }
            mesh.indices = vec![0, 1, 2, 0, 2, 3];
            painter.add(Shape::mesh(mesh));
        }
        None => fill_polygon(painter, &positions, Color32::from_gray(220)),
    }
    if let Some(stroke) = picture.stroke {
        painter.add(PathShape::closed_line(
            positions,
            egui::Stroke::new((stroke.width_pt * view.scale).max(0.5), color(stroke.color)),
        ));
    }
}

// ------------------------------------------------------------------ text

struct LaidParagraph {
    galley: Arc<Galley>,
    bullet: Option<Arc<Galley>>,
    /// Text start offset from the content box's left edge.
    x: f32,
    bullet_x: f32,
    space_before: f32,
    space_after: f32,
    height: f32,
    align: TextAlign,
    bold: bool,
    bold_offset: f32,
}

fn layout_text(ctx: &Context, frame: &TextFrame, width: f32, scale: f32) -> Vec<LaidParagraph> {
    frame
        .paragraphs
        .iter()
        .map(|p| {
            let indent = p.indent_pt.max(0.0) * scale;
            let mut job = LayoutJob::default();
            let first_size = p.runs.first().map_or(p.empty_size_pt, |r| r.size_pt);
            // Without a bullet, a positive first-line indent shifts the first line.
            let lead = if p.bullet.is_none() && p.first_line_pt > 0.0 {
                p.first_line_pt * scale
            } else {
                0.0
            };
            for (i, run) in p.runs.iter().enumerate() {
                let size = (run.size_pt * scale).max(1.0);
                let ink = color(run.color);
                let line = egui::Stroke::new((size / 16.0).max(1.0), ink);
                job.append(
                    &run.text,
                    if i == 0 { lead } else { 0.0 },
                    TextFormat {
                        font_id: FontId::new(size, FontFamily::Proportional),
                        color: ink,
                        italics: run.italic,
                        underline: if run.underline {
                            line
                        } else {
                            egui::Stroke::NONE
                        },
                        strikethrough: if run.strike { line } else { egui::Stroke::NONE },
                        line_height: Some(size * 1.2 * p.line_spacing),
                        ..TextFormat::default()
                    },
                );
            }
            if job.text.is_empty() {
                let size = (p.empty_size_pt * scale).max(1.0);
                job.append(
                    "",
                    0.0,
                    TextFormat {
                        font_id: FontId::proportional(size),
                        line_height: Some(size * 1.2 * p.line_spacing),
                        ..TextFormat::default()
                    },
                );
            }
            let available = (width - indent).max(1.0);
            job.wrap.max_width = if frame.wrap { available } else { f32::INFINITY };
            match p.align {
                TextAlign::Center => job.halign = Align::Center,
                TextAlign::Right => job.halign = Align::RIGHT,
                TextAlign::Justify => job.justify = true,
                TextAlign::Left => {}
            }
            let galley = ctx.fonts_mut(|f| f.layout_job(job));
            let bullet = p.bullet.as_ref().map(|b| {
                let run = p.runs.iter().find(|r| !r.text.trim().is_empty());
                let size = run.map_or(first_size, |r| r.size_pt) * scale;
                let ink = run.map_or(Color32::BLACK, |r| color(r.color));
                ctx.fonts_mut(|f| {
                    f.layout_no_wrap(b.clone(), FontId::proportional(size.max(1.0)), ink)
                })
            });
            let text_runs: Vec<_> = p
                .runs
                .iter()
                .filter(|r| !r.text.trim().is_empty())
                .collect();
            let bold = !text_runs.is_empty() && text_runs.iter().all(|r| r.bold);
            let height = galley.size().y;
            LaidParagraph {
                galley,
                bullet,
                x: indent,
                bullet_x: (p.indent_pt + p.first_line_pt).max(0.0) * scale,
                space_before: p.space_before_pt * scale,
                space_after: p.space_after_pt * scale,
                height,
                align: p.align,
                bold,
                bold_offset: (first_size * scale / 28.0).clamp(0.4, 2.0),
            }
        })
        .collect()
}

fn laid_height(paragraphs: &[LaidParagraph]) -> f32 {
    paragraphs
        .iter()
        .enumerate()
        .map(|(i, p)| p.height + if i > 0 { p.space_before } else { 0.0 } + p.space_after)
        .sum()
}

/// Height in pixels the text needs inside a box `width` pixels wide.
fn text_height(ctx: &Context, frame: &TextFrame, width: f32, scale: f32) -> f32 {
    let [l, t, r, b] = frame.insets.map(|v| v * scale);
    laid_height(&layout_text(ctx, frame, width - l - r, scale)) + t + b
}

fn paint_text(ctx: &Context, painter: &Painter, rect: Rect, frame: &TextFrame, scale: f32) {
    let [l, t, r, b] = frame.insets.map(|v| v * scale);
    let content = Rect::from_min_max(
        rect.min + Vec2::new(l, t),
        Pos2::new(rect.max.x - r, rect.max.y - b),
    );
    let width = content.width().max(1.0);
    let laid = layout_text(ctx, frame, width, scale);
    let total = laid_height(&laid);
    let mut y = match frame.anchor {
        Anchor::Top => content.top(),
        Anchor::Middle => content.center().y - total / 2.0,
        Anchor::Bottom => content.bottom() - total,
    };
    for (i, p) in laid.iter().enumerate() {
        if i > 0 {
            y += p.space_before;
        }
        let left = content.left() + p.x;
        let x = match p.align {
            TextAlign::Center => left + (content.right() - left) / 2.0,
            TextAlign::Right => content.right(),
            _ => left,
        };
        let pos = Pos2::new(x, y);
        if let Some(bullet) = &p.bullet {
            let first_row = p.galley.rows.first().map_or(0.0, |r| r.rect().height());
            let by = y + (first_row - bullet.size().y).max(0.0) * 0.5;
            let bx = match p.align {
                TextAlign::Left | TextAlign::Justify => content.left() + p.bullet_x,
                _ => {
                    let row_left = p.galley.rows.first().map_or(0.0, |r| r.rect().left());
                    pos.x + row_left - bullet.size().x - 4.0
                }
            };
            painter.galley(Pos2::new(bx, by), bullet.clone(), Color32::BLACK);
        }
        painter.galley(pos, p.galley.clone(), Color32::BLACK);
        if p.bold {
            painter.galley(
                pos + Vec2::new(p.bold_offset, 0.0),
                p.galley.clone(),
                Color32::BLACK,
            );
        }
        y += p.height + p.space_after;
    }
}

// ------------------------------------------------------------------ tables

fn paint_table(ctx: &Context, painter: &Painter, view: View, table: &TableElement) {
    let origin = view.pos(table.rect.x, table.rect.y);
    let cols: Vec<f32> = table.col_widths.iter().map(|w| w * view.scale).collect();
    if cols.is_empty() {
        return;
    }
    let col_x: Vec<f32> = std::iter::once(0.0)
        .chain(cols.iter().scan(0.0, |x, w| {
            *x += w;
            Some(*x)
        }))
        .collect();
    let span_width = |c: usize, span: usize| {
        let end = (c + span.max(1)).min(cols.len());
        col_x[end] - col_x[c.min(cols.len())]
    };
    // Rows grow to fit their text, as in PowerPoint.
    let mut heights: Vec<f32> = table.row_heights.iter().map(|h| h * view.scale).collect();
    heights.resize(table.rows.len(), 18.0 * view.scale);
    for (r, row) in table.rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell.col_span == 0 || cell.row_span != 1 || c >= cols.len() {
                continue;
            }
            let needed = text_height(ctx, &cell.text, span_width(c, cell.col_span), view.scale);
            heights[r] = heights[r].max(needed);
        }
    }
    let row_y: Vec<f32> = std::iter::once(0.0)
        .chain(heights.iter().scan(0.0, |y, h| {
            *y += h;
            Some(*y)
        }))
        .collect();
    let mut cells = Vec::new();
    for (r, row) in table.rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell.col_span == 0 || cell.row_span == 0 || c >= cols.len() {
                continue;
            }
            let bottom = (r + cell.row_span).min(heights.len());
            let rect = Rect::from_min_max(
                origin + Vec2::new(col_x[c], row_y[r]),
                origin + Vec2::new(col_x[c] + span_width(c, cell.col_span), row_y[bottom]),
            );
            cells.push((rect, cell));
        }
    }
    for (rect, cell) in &cells {
        if let Some(fill) = cell.fill {
            painter.rect_filled(*rect, 0.0, color(fill));
        }
    }
    for (rect, cell) in &cells {
        paint_text(ctx, painter, *rect, &cell.text, view.scale);
    }
    if let Some(Stroke { color: c, width_pt }) = table.border {
        let stroke = egui::Stroke::new((width_pt * view.scale).max(0.5), color(c));
        for (rect, _) in &cells {
            painter.rect_stroke(*rect, 0.0, stroke, egui::StrokeKind::Middle);
        }
    }
}

// ------------------------------------------------------------------ charts

fn nice_step(range: f64) -> f64 {
    if range <= 0.0 || !range.is_finite() {
        return 1.0;
    }
    let raw = range / 5.0;
    let mag = 10f64.powf(raw.log10().floor());
    let norm = raw / mag;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * mag
}

fn format_value(v: f64) -> String {
    if v.abs() >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if v.abs() >= 1e4 {
        format!("{:.0}K", v / 1e3)
    } else if v.fract().abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn paint_chart(ctx: &Context, painter: &Painter, view: View, chart: &ChartElement) {
    let rect = view.rect(chart.rect);
    let s = view.scale;
    let small = FontId::proportional((9.0 * s).max(6.0));
    let ink = Color32::from_gray(70);
    let grid = Color32::from_gray(217);
    let mut area = rect.shrink(6.0 * s);

    if let Some(title) = &chart.title {
        let galley = ctx.fonts_mut(|f| {
            f.layout(
                title.clone(),
                FontId::proportional((14.0 * s).max(7.0)),
                Color32::from_gray(50),
                area.width(),
            )
        });
        painter.galley(
            Pos2::new(area.center().x - galley.size().x / 2.0, area.top()),
            galley.clone(),
            ink,
        );
        area.min.y += galley.size().y + 4.0 * s;
    }

    let pie = matches!(chart.kind, ChartKind::Pie | ChartKind::Doughnut);
    // Legend entries: categories for pies, series otherwise.
    let legend: Vec<(String, Color32)> = if !chart.show_legend {
        Vec::new()
    } else if pie {
        let series = &chart.series[0];
        chart
            .categories
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), color(point_color(series, i))))
            .collect()
    } else {
        chart
            .series
            .iter()
            .map(|se| (se.name.clone(), color(se.color)))
            .collect()
    };
    if !legend.is_empty() {
        let row_h = small.size * 1.4;
        let mut x = area.left();
        let mut rows = 1;
        let items: Vec<_> = legend
            .iter()
            .map(|(name, c)| {
                let g = ctx.fonts_mut(|f| f.layout_no_wrap(name.clone(), small.clone(), ink));
                let w = g.size().x + small.size * 1.6;
                if x + w > area.right() && x > area.left() {
                    rows += 1;
                    x = area.left();
                }
                x += w;
                (g, *c, w)
            })
            .collect();
        let top = area.bottom() - rows as f32 * row_h;
        let (mut x, mut y) = (area.left(), top);
        let total_first: f32 = items.iter().map(|i| i.2).sum::<f32>().min(area.width());
        if rows == 1 {
            x = area.center().x - total_first / 2.0;
        }
        for (g, c, w) in items {
            if x + w > area.right() && x > area.left() {
                x = area.left();
                y += row_h;
            }
            let sw = small.size * 0.8;
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(x, y + (row_h - sw) / 2.0), Vec2::splat(sw)),
                0.0,
                c,
            );
            painter.galley(
                Pos2::new(x + sw + 3.0 * s, y + (row_h - g.size().y) / 2.0),
                g,
                ink,
            );
            x += w;
        }
        area.max.y = top - 4.0 * s;
    }
    if area.width() < 4.0 || area.height() < 4.0 {
        return;
    }
    if pie {
        paint_pie(painter, area, chart);
        return;
    }

    // Value range.
    let n_cat = chart
        .series
        .iter()
        .map(|se| se.values.len())
        .max()
        .unwrap_or(0)
        .max(chart.categories.len())
        .max(1);
    let stacked = chart.stacked
        && matches!(
            chart.kind,
            ChartKind::Column | ChartKind::Bar | ChartKind::Area
        );
    let (mut lo, mut hi) = (0.0f64, 0.0f64);
    for i in 0..n_cat {
        let (mut pos, mut neg) = (0.0, 0.0);
        for se in &chart.series {
            let v = se.values.get(i).copied().flatten().unwrap_or(0.0);
            if stacked {
                if v >= 0.0 {
                    pos += v
                } else {
                    neg += v
                }
            } else {
                hi = hi.max(v);
                lo = lo.min(v);
            }
        }
        if stacked {
            hi = hi.max(pos);
            lo = lo.min(neg);
        }
    }
    if (hi - lo).abs() < 1e-12 {
        hi = lo + 1.0;
    }
    let step = nice_step(hi - lo);
    let hi = (hi / step).ceil() * step;
    let lo = (lo / step).floor() * step;

    // Scatter x range.
    let scatter = chart.kind == ChartKind::Scatter;
    let (mut x_lo, mut x_hi) = (f64::INFINITY, f64::NEG_INFINITY);
    if scatter {
        for se in &chart.series {
            for (i, _) in se.values.iter().enumerate() {
                let x = se
                    .x_values
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(i as f64 + 1.0);
                x_lo = x_lo.min(x);
                x_hi = x_hi.max(x);
            }
        }
        if !x_lo.is_finite() || (x_hi - x_lo).abs() < 1e-12 {
            x_lo = 0.0;
            x_hi = 1.0;
        }
    }

    let horizontal = chart.kind == ChartKind::Bar;
    let ticks: Vec<f64> = {
        let mut t = Vec::new();
        let mut v = lo;
        while v <= hi + step * 0.5 && t.len() < 50 {
            t.push(v);
            v += step;
        }
        t
    };
    let label_w = ticks
        .iter()
        .map(|v| {
            ctx.fonts_mut(|f| f.layout_no_wrap(format_value(*v), small.clone(), ink))
                .size()
                .x
        })
        .fold(0.0, f32::max);
    let cat_labels: Vec<Arc<Galley>> = (0..n_cat)
        .map(|i| {
            let text = if scatter {
                String::new()
            } else {
                chart
                    .categories
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string())
            };
            ctx.fonts_mut(|f| f.layout_no_wrap(text, small.clone(), ink))
        })
        .collect();
    let cat_w = cat_labels.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let plot = if horizontal {
        Rect::from_min_max(
            Pos2::new(area.left() + cat_w + 6.0 * s, area.top()),
            Pos2::new(area.right() - 4.0 * s, area.bottom() - small.size * 1.6),
        )
    } else {
        Rect::from_min_max(
            Pos2::new(
                area.left() + label_w + 6.0 * s,
                area.top() + small.size * 0.6,
            ),
            Pos2::new(area.right() - 4.0 * s, area.bottom() - small.size * 1.8),
        )
    };
    if plot.width() < 4.0 || plot.height() < 4.0 {
        return;
    }
    // Value → pixel along the value axis.
    let value_px = |v: f64| -> f32 {
        let t = ((v - lo) / (hi - lo)) as f32;
        if horizontal {
            plot.left() + t * plot.width()
        } else {
            plot.bottom() - t * plot.height()
        }
    };

    // Grid lines and value labels.
    for v in &ticks {
        let p = value_px(*v);
        let g = ctx.fonts_mut(|f| f.layout_no_wrap(format_value(*v), small.clone(), ink));
        if horizontal {
            painter.line_segment(
                [Pos2::new(p, plot.top()), Pos2::new(p, plot.bottom())],
                egui::Stroke::new(1.0, grid),
            );
            painter.galley(
                Pos2::new(p - g.size().x / 2.0, plot.bottom() + 2.0 * s),
                g,
                ink,
            );
        } else {
            painter.line_segment(
                [Pos2::new(plot.left(), p), Pos2::new(plot.right(), p)],
                egui::Stroke::new(1.0, grid),
            );
            painter.galley(
                Pos2::new(plot.left() - g.size().x - 4.0 * s, p - g.size().y / 2.0),
                g,
                ink,
            );
        }
    }
    let axis = egui::Stroke::new(1.0, Color32::from_gray(160));
    let zero = value_px(0.0_f64.clamp(lo, hi));
    if horizontal {
        painter.line_segment(
            [Pos2::new(zero, plot.top()), Pos2::new(zero, plot.bottom())],
            axis,
        );
    } else {
        painter.line_segment(
            [Pos2::new(plot.left(), zero), Pos2::new(plot.right(), zero)],
            axis,
        );
    }

    // Category positions.
    let band = if horizontal {
        plot.height() / n_cat as f32
    } else {
        plot.width() / n_cat as f32
    };
    let cat_center = |i: usize| -> f32 {
        if horizontal {
            // Bar charts list the first category at the bottom, like PowerPoint.
            plot.bottom() - band * (i as f32 + 0.5)
        } else {
            plot.left() + band * (i as f32 + 0.5)
        }
    };
    let x_px = |x: f64| plot.left() + ((x - x_lo) / (x_hi - x_lo)) as f32 * plot.width();
    if !scatter {
        // Thin out labels that would overlap.
        let every = if horizontal {
            ((small.size * 1.2) / band).ceil().max(1.0) as usize
        } else {
            ((cat_w + 4.0 * s) / band).ceil().max(1.0) as usize
        };
        for (i, g) in cat_labels.iter().enumerate() {
            if i % every != 0 {
                continue;
            }
            let c = cat_center(i);
            if horizontal {
                painter.galley(
                    Pos2::new(plot.left() - g.size().x - 4.0 * s, c - g.size().y / 2.0),
                    g.clone(),
                    ink,
                );
            } else {
                painter.galley(
                    Pos2::new(c - g.size().x / 2.0, plot.bottom() + 3.0 * s),
                    g.clone(),
                    ink,
                );
            }
        }
    } else {
        let xs = nice_step(x_hi - x_lo);
        let mut x = (x_lo / xs).ceil() * xs;
        let mut n = 0;
        while x <= x_hi + 1e-9 && n < 50 {
            let g = ctx.fonts_mut(|f| f.layout_no_wrap(format_value(x), small.clone(), ink));
            painter.galley(
                Pos2::new(x_px(x) - g.size().x / 2.0, plot.bottom() + 3.0 * s),
                g,
                ink,
            );
            x += xs;
            n += 1;
        }
    }

    match chart.kind {
        ChartKind::Column | ChartKind::Bar => {
            let n_series = chart.series.len().max(1);
            let group = band * 0.7;
            let bar = if stacked {
                group
            } else {
                group / n_series as f32
            };
            let mut pos_acc = vec![0.0f64; n_cat];
            let mut neg_acc = vec![0.0f64; n_cat];
            for (k, se) in chart.series.iter().enumerate() {
                for (i, v) in se.values.iter().enumerate().take(n_cat) {
                    let Some(v) = *v else { continue };
                    let (from, to) = if stacked {
                        let acc = if v >= 0.0 {
                            &mut pos_acc[i]
                        } else {
                            &mut neg_acc[i]
                        };
                        let from = *acc;
                        *acc += v;
                        (from, *acc)
                    } else {
                        (0.0, v)
                    };
                    let offset = match (stacked, horizontal) {
                        (true, _) => -group / 2.0,
                        // First series nearest the axis origin (bottom / left).
                        (false, true) => group / 2.0 - bar * (k + 1) as f32,
                        (false, false) => -group / 2.0 + bar * k as f32,
                    };
                    let c = cat_center(i) + offset;
                    let (a, b) = (value_px(from), value_px(to));
                    let r = if horizontal {
                        Rect::from_min_max(Pos2::new(a.min(b), c), Pos2::new(a.max(b), c + bar))
                    } else {
                        Rect::from_min_max(Pos2::new(c, a.min(b)), Pos2::new(c + bar, a.max(b)))
                    };
                    let fill = se.point_colors.get(i).copied().unwrap_or(se.color);
                    painter.rect_filled(r, 0.0, color(fill));
                }
            }
        }
        ChartKind::Line | ChartKind::Area => {
            let mut base = vec![0.0f64; n_cat];
            for se in &chart.series {
                let pts: Vec<(usize, Pos2, Pos2)> = se
                    .values
                    .iter()
                    .enumerate()
                    .take(n_cat)
                    .filter_map(|(i, v)| {
                        let v = (*v)?;
                        let from = if stacked { base[i] } else { 0.0 };
                        let to = from + v;
                        if stacked {
                            base[i] = to;
                        }
                        let x = cat_center(i);
                        Some((i, Pos2::new(x, value_px(to)), Pos2::new(x, value_px(from))))
                    })
                    .collect();
                if chart.kind == ChartKind::Area {
                    let fill = color(se.color).gamma_multiply(0.85);
                    for w in pts.windows(2) {
                        let (a, b) = (w[0], w[1]);
                        fill_polygon(painter, &[a.1, b.1, b.2, a.2], fill);
                    }
                } else {
                    let stroke = egui::Stroke::new((2.25 * s).max(1.0), color(se.color));
                    painter.add(Shape::line(pts.iter().map(|p| p.1).collect(), stroke));
                    for p in &pts {
                        painter.circle_filled(p.1, (2.5 * s).max(1.5), color(se.color));
                    }
                }
            }
        }
        ChartKind::Scatter => {
            for se in &chart.series {
                for (i, v) in se.values.iter().enumerate() {
                    let Some(v) = *v else { continue };
                    let x = se
                        .x_values
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(i as f64 + 1.0);
                    painter.circle_filled(
                        Pos2::new(x_px(x), value_px(v)),
                        (3.0 * s).max(2.0),
                        color(se.color),
                    );
                }
            }
        }
        ChartKind::Pie | ChartKind::Doughnut => {}
    }
}

fn point_color(series: &office_impress::ChartSeries, i: usize) -> Rgb {
    series
        .point_colors
        .get(i)
        .copied()
        .unwrap_or(office_impress::CHART_PALETTE[i % office_impress::CHART_PALETTE.len()])
}

fn paint_pie(painter: &Painter, area: Rect, chart: &ChartElement) {
    let series = &chart.series[0];
    let values: Vec<f64> = series
        .values
        .iter()
        .map(|v| v.unwrap_or(0.0).max(0.0))
        .collect();
    let total: f64 = values.iter().sum();
    if total <= 0.0 {
        return;
    }
    let center = area.center();
    let radius = area.width().min(area.height()) * 0.45;
    let inner = if chart.kind == ChartKind::Doughnut {
        radius * 0.5
    } else {
        0.0
    };
    let mut angle = -std::f32::consts::FRAC_PI_2;
    for (i, v) in values.iter().enumerate() {
        let sweep = (*v / total) as f32 * std::f32::consts::TAU;
        if sweep <= 0.0 {
            continue;
        }
        let steps = ((sweep / std::f32::consts::TAU) * 96.0).ceil().max(2.0) as usize;
        let fill = color(point_color(series, i));
        let mut mesh = Mesh::default();
        for k in 0..=steps {
            let a = angle + sweep * k as f32 / steps as f32;
            let dir = Vec2::new(a.cos(), a.sin());
            mesh.colored_vertex(center + dir * radius, fill);
            mesh.colored_vertex(center + dir * inner, fill);
        }
        for k in 0..steps as u32 {
            let (o0, i0, o1, i1) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
            mesh.indices.extend([o0, i0, o1, i0, i1, o1]);
        }
        painter.add(Shape::mesh(mesh));
        // White separators between slices.
        let dir = Vec2::new(angle.cos(), angle.sin());
        painter.line_segment(
            [center + dir * inner, center + dir * radius],
            egui::Stroke::new(1.0, Color32::WHITE),
        );
        angle += sweep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangulates_concave_shapes() {
        for geometry in [
            Geometry::Star5,
            Geometry::Plus,
            Geometry::RightArrow,
            Geometry::Chevron,
        ] {
            let pts: Vec<Pos2> = outline(geometry, 100.0, 100.0)
                .into_iter()
                .map(|(x, y)| Pos2::new(x * 100.0, y * 100.0))
                .collect();
            let tris = triangulate(&pts);
            assert_eq!(tris.len(), (pts.len() - 2) * 3, "{geometry:?}");
            // Total triangle area equals the polygon area.
            let area = |a: Pos2, b: Pos2, c: Pos2| cross(a, b, c).abs() / 2.0;
            let sum: f32 = tris
                .chunks(3)
                .map(|t| area(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]))
                .sum();
            let poly: f32 = (0..pts.len())
                .map(|i| {
                    let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                    a.x * b.y - b.x * a.y
                })
                .sum::<f32>()
                .abs()
                / 2.0;
            assert!((sum - poly).abs() < 1.0, "{geometry:?}: {sum} vs {poly}");
        }
    }

    #[test]
    fn nice_axis_steps() {
        assert_eq!(nice_step(10.0), 2.0);
        assert_eq!(nice_step(7.0), 2.0);
        assert_eq!(nice_step(1000.0), 200.0);
        assert_eq!(format_value(2.50), "2.5");
        assert_eq!(format_value(25000.0), "25K");
    }
}
