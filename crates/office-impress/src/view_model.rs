//! Display-only slide model used by the read-only viewer.
//!
//! The editing model ([`crate::Presentation`]) only holds what the editor can
//! save back losslessly. A viewer can show much more: rich text runs with
//! paragraph alignment, tables with cell fills and borders, charts, preset
//! shapes, cropped and rotated pictures, and the deck's real aspect ratio.
//! Coordinates are in points from the slide's top-left corner.

use std::sync::Arc;

use crate::model::{Presentation, TextBox, SLIDE_HEIGHT_PT, SLIDE_WIDTH_PT};
use crate::objects::{ObjectKind, ShapeKind};

pub type Rgb = [u8; 3];

/// Rectangle in points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PtRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PtRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ViewDeck {
    /// Slide size in points.
    pub width_pt: f32,
    pub height_pt: f32,
    pub slides: Vec<ViewSlide>,
    /// Content that could not be shown.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ViewSlide {
    pub background: Option<Rgb>,
    pub elements: Vec<Element>,
    pub notes: String,
}

#[derive(Debug, Clone)]
pub enum Element {
    Shape(ShapeElement),
    Picture(PictureElement),
    Line(LineElement),
    Table(TableElement),
    Chart(ChartElement),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Geometry {
    Rect,
    RoundRect,
    Ellipse,
    Triangle,
    RightTriangle,
    Diamond,
    Parallelogram,
    Trapezoid,
    Pentagon,
    Hexagon,
    Octagon,
    RightArrow,
    LeftArrow,
    UpArrow,
    DownArrow,
    Chevron,
    HomePlate,
    Star5,
    Plus,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub color: Rgb,
    pub width_pt: f32,
}

#[derive(Debug, Clone)]
pub struct ShapeElement {
    pub rect: PtRect,
    /// Clockwise rotation in degrees.
    pub rotation: f32,
    pub geometry: Geometry,
    pub fill: Option<Rgb>,
    pub stroke: Option<Stroke>,
    pub text: Option<TextFrame>,
}

#[derive(Debug, Clone)]
pub struct PictureElement {
    pub rect: PtRect,
    pub rotation: f32,
    pub data: Arc<Vec<u8>>,
    /// Visible source area as fractions `[left, top, right, bottom]` of the image.
    pub crop: [f32; 4],
    pub stroke: Option<Stroke>,
}

#[derive(Debug, Clone)]
pub struct LineElement {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub stroke: Stroke,
    pub head_arrow: bool,
    pub tail_arrow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    pub text: String,
    pub size_pt: f32,
    pub color: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Paragraph {
    pub align: Align,
    /// Left margin of the text in points.
    pub indent_pt: f32,
    /// First-line offset relative to `indent_pt` (negative = hanging bullet).
    pub first_line_pt: f32,
    /// Bullet text drawn before the first line, e.g. "•" or "3.".
    pub bullet: Option<String>,
    pub runs: Vec<TextRun>,
    /// Font size of an empty paragraph (for its line height).
    pub empty_size_pt: f32,
    /// Line spacing multiplier (1.0 = single).
    pub line_spacing: f32,
    pub space_before_pt: f32,
    pub space_after_pt: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextFrame {
    pub paragraphs: Vec<Paragraph>,
    pub anchor: Anchor,
    /// Insets in points: left, top, right, bottom.
    pub insets: [f32; 4],
    pub wrap: bool,
}

impl Default for TextFrame {
    fn default() -> Self {
        Self {
            paragraphs: Vec::new(),
            anchor: Anchor::Top,
            insets: [7.2, 3.6, 7.2, 3.6],
            wrap: true,
        }
    }
}

impl TextFrame {
    pub fn is_blank(&self) -> bool {
        self.paragraphs
            .iter()
            .all(|p| p.runs.iter().all(|r| r.text.trim().is_empty()))
    }

    pub fn plain_text(&self) -> String {
        self.paragraphs
            .iter()
            .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone)]
pub struct TableCell {
    pub text: TextFrame,
    pub fill: Option<Rgb>,
    /// Columns / rows this cell spans; 0 means covered by a merged neighbour.
    pub col_span: usize,
    pub row_span: usize,
}

#[derive(Debug, Clone)]
pub struct TableElement {
    pub rect: PtRect,
    pub col_widths: Vec<f32>,
    pub row_heights: Vec<f32>,
    pub rows: Vec<Vec<TableCell>>,
    pub border: Option<Stroke>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    /// Vertical bars.
    Column,
    /// Horizontal bars.
    Bar,
    Line,
    Area,
    Pie,
    Doughnut,
    Scatter,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartSeries {
    pub name: String,
    pub values: Vec<Option<f64>>,
    /// X values for scatter charts.
    pub x_values: Vec<Option<f64>>,
    pub color: Rgb,
    /// Per-point colours (pie slices).
    pub point_colors: Vec<Rgb>,
}

#[derive(Debug, Clone)]
pub struct ChartElement {
    pub rect: PtRect,
    pub kind: ChartKind,
    pub stacked: bool,
    pub title: Option<String>,
    pub categories: Vec<String>,
    pub series: Vec<ChartSeries>,
    pub show_legend: bool,
}

/// Default series colours (Office palette) when a chart does not set any.
pub const CHART_PALETTE: [Rgb; 6] = [
    [0x44, 0x72, 0xC4],
    [0xED, 0x7D, 0x31],
    [0xA5, 0xA5, 0xA5],
    [0xFF, 0xC0, 0x00],
    [0x5B, 0x9B, 0xD5],
    [0x70, 0xAD, 0x47],
];

impl ViewDeck {
    /// Display model for a presentation from the editing model (rust-office decks).
    pub fn from_presentation(presentation: &Presentation) -> Self {
        let theme = &presentation.theme;
        let (w, h) = (SLIDE_WIDTH_PT, SLIDE_HEIGHT_PT);
        let rect_of = |b: crate::Bounds| PtRect::new(b.x * w, b.y * h, b.w * w, b.h * h);
        let text_frame = |text: &str, size: f32, color: Rgb, bold: bool| TextFrame {
            paragraphs: text
                .split('\n')
                .map(|line| Paragraph {
                    runs: vec![TextRun {
                        text: line.to_string(),
                        size_pt: size,
                        color,
                        bold,
                        italic: false,
                        underline: false,
                        strike: false,
                    }],
                    empty_size_pt: size,
                    line_spacing: 1.0,
                    ..Paragraph::default()
                })
                .collect(),
            insets: [0.0; 4],
            ..TextFrame::default()
        };
        let textbox = |t: &TextBox, size: f32, color: Rgb, bold: bool| {
            Element::Shape(ShapeElement {
                rect: PtRect::new(t.x * w, t.y * h, t.w * w, t.h * h),
                rotation: 0.0,
                geometry: Geometry::Rect,
                fill: None,
                stroke: None,
                text: Some(text_frame(&t.text, size, color, bold)),
            })
        };
        let slides = presentation
            .slides
            .iter()
            .map(|slide| {
                let mut elements = vec![
                    textbox(&slide.title, theme.title_font_pt, theme.title_color, true),
                    textbox(&slide.body, theme.body_font_pt, theme.body_color, false),
                ];
                for object in &slide.objects {
                    let rect = rect_of(object.bounds);
                    elements.push(match &object.kind {
                        ObjectKind::Text {
                            text,
                            font_pt,
                            color,
                        } => Element::Shape(ShapeElement {
                            rect,
                            rotation: 0.0,
                            geometry: Geometry::Rect,
                            fill: None,
                            stroke: None,
                            text: Some(text_frame(text, *font_pt, *color, false)),
                        }),
                        ObjectKind::Shape { shape, fill } => Element::Shape(ShapeElement {
                            rect,
                            rotation: 0.0,
                            geometry: match shape {
                                ShapeKind::Rectangle => Geometry::Rect,
                                ShapeKind::Ellipse => Geometry::Ellipse,
                            },
                            fill: Some(*fill),
                            stroke: None,
                            text: None,
                        }),
                        ObjectKind::Image { data } => Element::Picture(PictureElement {
                            rect,
                            rotation: 0.0,
                            data: data.clone(),
                            crop: [0.0, 0.0, 1.0, 1.0],
                            stroke: None,
                        }),
                    });
                }
                ViewSlide {
                    background: Some(theme.background),
                    elements,
                    notes: slide.notes.clone(),
                }
            })
            .collect();
        ViewDeck {
            width_pt: w,
            height_pt: h,
            slides,
            warnings: Vec::new(),
        }
    }
}
