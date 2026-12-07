//! Best-effort PPTX reader for read-only viewing.
//!
//! [`crate::load_pptx_bytes`] refuses decks whose content the editor could not
//! save back without loss. A viewer has no such constraint: this reader builds
//! a [`ViewDeck`] with rich text (alignment, bullets, run formatting inherited
//! from layouts and masters), preset shapes, connectors, cropped/rotated
//! pictures, tables, charts, SmartArt drawings, backgrounds, master/layout
//! decorations and speaker notes, at the deck's real slide size. Whatever it
//! cannot show is reported in [`ViewDeck::warnings`] instead of failing.
//! Package size and ZIP limits are still enforced.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use zip::ZipArchive;

use crate::pptx::PptxError;
use crate::pptx_read::{
    parse_relationships, parse_slide_ids, part_path, read_optional_zip_string, read_zip_string,
    Relationship,
};
use crate::view_model::{
    Align, Anchor, ChartElement, ChartKind, ChartSeries, Element, Geometry, LineElement, Paragraph,
    PictureElement, PtRect, Rgb, ShapeElement, Stroke, TableCell, TableElement, TextFrame, TextRun,
    ViewDeck, ViewSlide, CHART_PALETTE,
};

const MAX_NODES: usize = 400_000;
const MAX_DEPTH: usize = 256;
const MAX_ELEMENTS_PER_SLIDE: usize = 3_000;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: u64 = 96 * 1024 * 1024;
const MAX_CHART_POINTS: usize = 10_000;
const EMU_PER_PT: f64 = 12_700.0;

/// Load a PPTX for display. Unsupported objects are skipped and reported in
/// [`ViewDeck::warnings`] rather than rejecting the whole file.
pub fn load_pptx_bytes_for_viewing(bytes: &[u8]) -> Result<ViewDeck, PptxError> {
    crate::pptx_limits::package_size(bytes.len() as u64)?;
    crate::pptx_limits::directory(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    crate::pptx_limits::archive(&mut archive)?;

    let manifest = read_zip_string(&mut archive, "ppt/presentation.xml")?;
    let ids = parse_slide_ids(&manifest)?;
    crate::pptx_limits::ModelBudget::slide_count(ids.len())?;
    let manifest_tree = parse_tree(&manifest)?;
    let (slide_w, slide_h) = manifest_tree
        .child("sldSz")
        .map(|n| {
            (
                n.num("cx").unwrap_or(12_192_000),
                n.num("cy").unwrap_or(6_858_000),
            )
        })
        .unwrap_or((12_192_000, 6_858_000));
    let rels = match read_optional_zip_string(&mut archive, "ppt/_rels/presentation.xml.rels")? {
        Some(xml) => parse_relationships(&xml)?,
        None => HashMap::new(),
    };
    let default_text_style = manifest_tree.child("defaultTextStyle").map(clone_node);

    let mut ctx = Context {
        archive,
        images: HashMap::new(),
        image_bytes: 0,
        warnings: Vec::new(),
        parts: HashMap::new(),
        colors: HashMap::new(),
        default_text_style,
        size_pt: (
            (slide_w.max(1) as f64 / EMU_PER_PT) as f32,
            (slide_h.max(1) as f64 / EMU_PER_PT) as f32,
        ),
    };
    ctx.colors = ctx.theme_colors(&rels);

    let mut slides = Vec::new();
    for (number, id) in ids.iter().enumerate() {
        let Some(rel) = rels.get(id).filter(|r| !r.external) else {
            ctx.warn(format!("Slide {}: missing slide relationship", number + 1));
            slides.push(ViewSlide::default());
            continue;
        };
        let slide = part_path(&rel.target, "ppt")
            .and_then(|path| ctx.slide(&path))
            .unwrap_or_else(|err| {
                ctx.warn(format!("Slide {}: {err}", number + 1));
                ViewSlide::default()
            });
        slides.push(slide);
    }
    if slides.is_empty() {
        slides.push(ViewSlide::default());
    }
    let mut warnings = ctx.warnings;
    warnings.sort();
    warnings.dedup();
    Ok(ViewDeck {
        width_pt: ctx.size_pt.0,
        height_pt: ctx.size_pt.1,
        slides,
        warnings,
    })
}

// ------------------------------------------------------------------ XML tree

#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

fn clone_node(node: &Node) -> Node {
    Node {
        name: node.name.clone(),
        attrs: node.attrs.clone(),
        children: node.children.iter().map(clone_node).collect(),
        text: node.text.clone(),
    }
}

impl Node {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    fn num(&self, key: &str) -> Option<i64> {
        self.attr(key)?.trim().parse().ok()
    }
    fn flag(&self, key: &str) -> Option<bool> {
        self.attr(key).map(|v| v == "1" || v == "true")
    }
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    fn path(&self, names: &[&str]) -> Option<&Node> {
        names.iter().try_fold(self, |node, name| node.child(name))
    }
    /// Depth-first search for the first descendant (or self) with `name`.
    fn find(&self, name: &str) -> Option<&Node> {
        if self.name == name {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(name))
    }
    fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        if self.name == name {
            out.push(self);
        }
        for child in &self.children {
            child.find_all(name, out);
        }
    }
    /// Concatenated text of all `t` descendants.
    fn all_text(&self) -> String {
        let mut nodes = Vec::new();
        self.find_all("t", &mut nodes);
        nodes.iter().map(|n| n.text.as_str()).collect()
    }
}

fn local(name: &[u8]) -> String {
    let name = String::from_utf8_lossy(name);
    match name.rsplit_once(':') {
        Some((_, local)) => local.to_string(),
        None => name.into_owned(),
    }
}

fn start_node(e: &BytesStart<'_>) -> Result<Node, PptxError> {
    let mut node = Node {
        name: local(e.name().as_ref()),
        ..Node::default()
    };
    for attr in e.attributes() {
        let attr = attr.map_err(|err| PptxError::Parse(err.to_string()))?;
        let value = attr
            .unescape_value()
            .map_err(|err| PptxError::Parse(err.to_string()))?;
        node.attrs
            .push((local(attr.key.as_ref()), value.into_owned()));
    }
    Ok(node)
}

/// Namespace-agnostic tree; element and attribute names keep only the local part.
fn parse_tree(xml: &str) -> Result<Node, PptxError> {
    let mut reader = Reader::from_str(xml);
    let mut stack = vec![Node::default()];
    let mut count = 0usize;
    let too_complex = || PptxError::Parse("XML part is too complex to display".into());
    loop {
        let event = reader
            .read_event()
            .map_err(|err| PptxError::Parse(err.to_string()))?;
        match event {
            Event::Start(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() > MAX_DEPTH {
                    return Err(too_complex());
                }
                stack.push(start_node(&e)?);
            }
            Event::Empty(e) => {
                count += 1;
                if count > MAX_NODES {
                    return Err(too_complex());
                }
                let node = start_node(&e)?;
                stack.last_mut().expect("root").children.push(node);
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let node = stack.pop().expect("node");
                    stack.last_mut().expect("parent").children.push(node);
                }
            }
            Event::Text(t) => {
                let text = t
                    .unescape()
                    .map_err(|err| PptxError::Parse(err.to_string()))?;
                stack.last_mut().expect("node").text.push_str(&text);
            }
            Event::CData(t) => {
                let top = stack.last_mut().expect("node");
                top.text.push_str(&String::from_utf8_lossy(t.as_ref()));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    while stack.len() > 1 {
        let node = stack.pop().expect("node");
        stack.last_mut().expect("parent").children.push(node);
    }
    stack
        .pop()
        .expect("root")
        .children
        .pop()
        .ok_or_else(|| PptxError::Parse("empty XML part".into()))
}

// ------------------------------------------------------------------ geometry

/// Maps child EMU coordinates through group transforms to slide EMUs.
#[derive(Clone, Copy)]
struct Transform {
    sx: f64,
    sy: f64,
    tx: f64,
    ty: f64,
}

impl Transform {
    const IDENTITY: Self = Self {
        sx: 1.0,
        sy: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (x * self.sx + self.tx, y * self.sy + self.ty)
    }

    fn translate(self, dx: f64, dy: f64) -> Self {
        Transform {
            tx: self.tx + self.sx * dx,
            ty: self.ty + self.sy * dy,
            ..self
        }
    }

    fn group(self, xfrm: &Node) -> Self {
        let pair = |name: &str, a: &str, b: &str| {
            xfrm.child(name)
                .map(|n| (n.num(a).unwrap_or(0) as f64, n.num(b).unwrap_or(0) as f64))
        };
        let (Some(off), Some(ext)) = (pair("off", "x", "y"), pair("ext", "cx", "cy")) else {
            return self;
        };
        let ch_off = pair("chOff", "x", "y").unwrap_or(off);
        let ch_ext = pair("chExt", "cx", "cy").unwrap_or(ext);
        let sx = if ch_ext.0 > 0.0 {
            ext.0 / ch_ext.0
        } else {
            1.0
        };
        let sy = if ch_ext.1 > 0.0 {
            ext.1 / ch_ext.1
        } else {
            1.0
        };
        let inner = Transform {
            sx,
            sy,
            tx: off.0 - ch_off.0 * sx,
            ty: off.1 - ch_off.1 * sy,
        };
        Transform {
            sx: self.sx * inner.sx,
            sy: self.sy * inner.sy,
            tx: self.sx * inner.tx + self.tx,
            ty: self.sy * inner.ty + self.ty,
        }
    }

    /// Slide rectangle in points for an EMU rectangle.
    fn rect(self, (x, y, w, h): (f64, f64, f64, f64)) -> PtRect {
        let (x0, y0) = self.apply(x, y);
        let (x1, y1) = self.apply(x + w, y + h);
        PtRect::new(
            (x0.min(x1) / EMU_PER_PT) as f32,
            (y0.min(y1) / EMU_PER_PT) as f32,
            ((x1 - x0).abs() / EMU_PER_PT) as f32,
            ((y1 - y0).abs() / EMU_PER_PT) as f32,
        )
    }

    fn scale_pt(self) -> f32 {
        ((self.sx.abs() + self.sy.abs()) / 2.0) as f32
    }
}

/// EMU rectangle `(x, y, w, h)` from an `a:xfrm`.
fn xfrm_rect(xfrm: &Node) -> Option<(f64, f64, f64, f64)> {
    let off = xfrm.child("off")?;
    let ext = xfrm.child("ext")?;
    Some((
        off.num("x")? as f64,
        off.num("y")? as f64,
        ext.num("cx")? as f64,
        ext.num("cy")? as f64,
    ))
}

fn rotation(xfrm: Option<&Node>) -> f32 {
    xfrm.and_then(|x| x.num("rot"))
        .map_or(0.0, |r| (r as f64 / 60_000.0) as f32)
        .rem_euclid(360.0)
}

fn emu_pt(value: i64) -> f32 {
    (value as f64 / EMU_PER_PT) as f32
}

fn geometry(prst: &str) -> Option<Geometry> {
    Some(match prst {
        "rect" | "flowChartProcess" | "snip1Rect" | "snip2SameRect" | "snip2DiagRect"
        | "snipRoundRect" | "frame" | "bracketPair" | "plaque" => Geometry::Rect,
        "roundRect"
        | "round1Rect"
        | "round2SameRect"
        | "round2DiagRect"
        | "flowChartAlternateProcess"
        | "flowChartTerminator"
        | "wedgeRoundRectCallout" => Geometry::RoundRect,
        "ellipse"
        | "circle"
        | "flowChartConnector"
        | "donut"
        | "pie"
        | "chord"
        | "wedgeEllipseCallout" => Geometry::Ellipse,
        "triangle" | "flowChartExtract" => Geometry::Triangle,
        "rtTriangle" => Geometry::RightTriangle,
        "diamond" | "flowChartDecision" => Geometry::Diamond,
        "parallelogram" | "flowChartInputOutput" => Geometry::Parallelogram,
        "trapezoid" | "flowChartManualOperation" => Geometry::Trapezoid,
        "pentagon" => Geometry::Pentagon,
        "homePlate" => Geometry::HomePlate,
        "hexagon" | "flowChartPreparation" => Geometry::Hexagon,
        "octagon" => Geometry::Octagon,
        "rightArrow" | "stripedRightArrow" | "notchedRightArrow" => Geometry::RightArrow,
        "leftArrow" => Geometry::LeftArrow,
        "upArrow" => Geometry::UpArrow,
        "downArrow" => Geometry::DownArrow,
        "chevron" => Geometry::Chevron,
        "star5" | "star4" | "star6" | "star7" | "star8" | "star10" | "star12" => Geometry::Star5,
        "plus" | "mathPlus" | "flowChartSummingJunction" => Geometry::Plus,
        "wedgeRectCallout"
        | "flowChartDocument"
        | "flowChartMultidocument"
        | "flowChartPredefinedProcess"
        | "flowChartInternalStorage" => Geometry::Rect,
        _ => return None,
    })
}

// ------------------------------------------------------------------ colours

fn hex_rgb(value: &str) -> Option<Rgb> {
    if value.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(value, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn rgb_to_hsl([r, g, b]: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < 1e-9 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;
    (h, s, l)
}

fn hsl_to_rgb((h, s, l): (f64, f64, f64)) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h * 6.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    [to(r), to(g), to(b)]
}

/// Apply DrawingML colour transforms (`lumMod`, `lumOff`, `tint`, `shade`).
fn apply_mods(mut color: Rgb, node: &Node) -> Rgb {
    for m in &node.children {
        let Some(val) = m.num("val").map(|v| v as f64 / 100_000.0) else {
            continue;
        };
        match m.name.as_str() {
            "lumMod" => {
                let (h, s, l) = rgb_to_hsl(color);
                color = hsl_to_rgb((h, s, (l * val).clamp(0.0, 1.0)));
            }
            "lumOff" => {
                let (h, s, l) = rgb_to_hsl(color);
                color = hsl_to_rgb((h, s, (l + val).clamp(0.0, 1.0)));
            }
            "tint" => {
                color = color.map(|c| (c as f64 + (255.0 - c as f64) * (1.0 - val)).round() as u8);
            }
            "shade" => color = color.map(|c| (c as f64 * val).round() as u8),
            _ => {}
        }
    }
    color
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

// ------------------------------------------------------------------ parts

/// A parsed layout or master part with its relationships.
struct Part {
    tree: Node,
    dir: String,
    rels: HashMap<String, Relationship>,
}

impl Part {
    fn placeholders(&self) -> impl Iterator<Item = &Node> {
        self.tree
            .path(&["cSld", "spTree"])
            .into_iter()
            .flat_map(|t| t.children.iter())
            .filter(|c| placeholder_of(c).is_some())
    }
}

struct Inherited {
    layout: Option<Part>,
    master: Option<Part>,
}

fn placeholder_of(shape: &Node) -> Option<(String, Option<String>)> {
    let nv = shape
        .children
        .iter()
        .find(|c| c.name.starts_with("nv") && c.name.ends_with("Pr"))?;
    let ph = nv.path(&["nvPr", "ph"])?;
    Some((
        ph.attr("type").unwrap_or("body").to_string(),
        ph.attr("idx").map(str::to_string),
    ))
}

fn is_title(kind: &str) -> bool {
    matches!(kind, "title" | "ctrTitle")
}

fn find_placeholder<'a>(part: &'a Part, kind: &str, idx: Option<&str>) -> Option<&'a Node> {
    let kind_of = |n: &Node| placeholder_of(n).map(|(k, _)| k).unwrap_or_default();
    let idx_of = |n: &Node| placeholder_of(n).and_then(|(_, i)| i);
    let same = |n: &&Node| {
        let k = kind_of(n);
        k == kind || (is_title(&k) && is_title(kind)) || (kind == "subTitle" && k == "body")
    };
    let list: Vec<&Node> = part.placeholders().collect();
    idx.and_then(|idx| {
        list.iter()
            .copied()
            .find(|n| idx_of(n).as_deref() == Some(idx) && same(n))
    })
    .or_else(|| {
        // For body/obj placeholders, the type alone is ambiguous: prefer idx.
        idx.and_then(|idx| {
            list.iter()
                .copied()
                .find(|n| idx_of(n).as_deref() == Some(idx))
        })
    })
    .or_else(|| list.iter().copied().find(same))
}

impl Inherited {
    /// Matching placeholder shapes: layout first, then master.
    fn placeholders(&self, kind: &str, idx: Option<&str>) -> Vec<&Node> {
        let mut out = Vec::new();
        if let Some(layout) = &self.layout {
            out.extend(find_placeholder(layout, kind, idx));
        }
        if let Some(master) = &self.master {
            // Masters only carry typed placeholders; match by type.
            out.extend(find_placeholder(master, kind, None));
        }
        out
    }

    fn master_style(&self, kind: Option<&str>) -> Option<&Node> {
        let style = match kind {
            Some(k) if is_title(k) => "titleStyle",
            Some(_) => "bodyStyle",
            None => "otherStyle",
        };
        self.master.as_ref()?.tree.path(&["txStyles", style])
    }
}

/// Lookup chains for one text body: list styles and body properties, most
/// specific first.
struct TextStyle<'a> {
    lists: Vec<&'a Node>,
    bodies: Vec<&'a Node>,
    default_color: Option<Rgb>,
    default_bold: bool,
}

// ------------------------------------------------------------------ reader

struct Context<R> {
    archive: ZipArchive<R>,
    images: HashMap<String, Arc<Vec<u8>>>,
    image_bytes: u64,
    warnings: Vec<String>,
    parts: HashMap<String, Arc<Inherited>>,
    colors: HashMap<String, Rgb>,
    default_text_style: Option<Node>,
    /// Slide size in points.
    size_pt: (f32, f32),
}

/// Where a shape tree came from: its part's folder and relationships.
#[derive(Clone, Copy)]
struct Scope<'a> {
    dir: &'a str,
    rels: &'a HashMap<String, Relationship>,
    inherited: &'a Inherited,
    /// Placeholders are drawn only from the slide itself.
    is_slide: bool,
}

fn rels_path(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((dir, file)) => (dir.to_string(), format!("{dir}/_rels/{file}.rels")),
        None => (String::new(), format!("_rels/{path}.rels")),
    }
}

fn related<'a>(rels: &'a HashMap<String, Relationship>, suffix: &str) -> Option<&'a Relationship> {
    let mut found: Vec<_> = rels
        .iter()
        .filter(|(_, r)| !r.external && r.kind.ends_with(suffix))
        .collect();
    found.sort_by(|a, b| a.0.cmp(b.0));
    found.first().map(|(_, r)| *r)
}

impl<R: Read + Seek> Context<R> {
    fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }

    fn rels(&mut self, path: &str) -> (String, HashMap<String, Relationship>) {
        let (dir, rels) = rels_path(path);
        let rels = read_optional_zip_string(&mut self.archive, &rels)
            .ok()
            .flatten()
            .and_then(|xml| parse_relationships(&xml).ok())
            .unwrap_or_default();
        (dir, rels)
    }

    fn part(&mut self, path: &str) -> Option<Part> {
        let xml = read_optional_zip_string(&mut self.archive, path).ok()??;
        let tree = parse_tree(&xml).ok()?;
        let (dir, rels) = self.rels(path);
        Some(Part { tree, dir, rels })
    }

    fn theme_colors(&mut self, rels: &HashMap<String, Relationship>) -> HashMap<String, Rgb> {
        let mut colors = HashMap::new();
        let theme = related(rels, "/theme")
            .and_then(|r| part_path(&r.target, "ppt").ok())
            .unwrap_or_else(|| "ppt/theme/theme1.xml".into());
        let Some(part) = self.part(&theme) else {
            return colors;
        };
        if let Some(scheme) = part.tree.find("clrScheme") {
            for entry in &scheme.children {
                let value = entry
                    .child("srgbClr")
                    .and_then(|c| c.attr("val"))
                    .or_else(|| entry.child("sysClr").and_then(|c| c.attr("lastClr")))
                    .and_then(hex_rgb);
                if let Some(value) = value {
                    colors.insert(entry.name.clone(), value);
                }
            }
        }
        for (alias, target) in [
            ("tx1", "dk1"),
            ("bg1", "lt1"),
            ("tx2", "dk2"),
            ("bg2", "lt2"),
        ] {
            if let Some(color) = colors.get(target).copied() {
                colors.insert(alias.into(), color);
            }
        }
        colors
    }

    fn accent(&self, n: usize) -> Rgb {
        self.colors
            .get(&format!("accent{}", n % 6 + 1))
            .copied()
            .unwrap_or(CHART_PALETTE[n % CHART_PALETTE.len()])
    }

    fn text_color(&self) -> Rgb {
        self.colors.get("tx1").copied().unwrap_or([0, 0, 0])
    }

    /// Resolve the colour child of a fill-like node (`solidFill`, `fillRef`, …).
    fn color(&self, fill: &Node) -> Option<Rgb> {
        for c in &fill.children {
            let base = match c.name.as_str() {
                "srgbClr" => c.attr("val").and_then(hex_rgb),
                "schemeClr" => c.attr("val").and_then(|v| {
                    self.colors
                        .get(v)
                        .copied()
                        .or_else(|| (v == "phClr").then(|| self.accent(0)))
                }),
                "sysClr" => c.attr("lastClr").and_then(hex_rgb),
                "scrgbClr" => {
                    let p = |k: &str| {
                        c.num(k)
                            .map(|v| ((v as f64 / 100_000.0).clamp(0.0, 1.0) * 255.0) as u8)
                    };
                    Some([p("r")?, p("g")?, p("b")?])
                }
                "hslClr" => {
                    let h = c.num("hue")? as f64 / 21_600_000.0;
                    let s = c.num("sat")? as f64 / 100_000.0;
                    let l = c.num("lum")? as f64 / 100_000.0;
                    Some(hsl_to_rgb((h, s, l)))
                }
                "prstClr" => match c.attr("val")? {
                    "black" => Some([0, 0, 0]),
                    "white" => Some([255, 255, 255]),
                    "red" => Some([255, 0, 0]),
                    "green" => Some([0, 128, 0]),
                    "blue" => Some([0, 0, 255]),
                    "yellow" => Some([255, 255, 0]),
                    "gray" | "grey" => Some([128, 128, 128]),
                    _ => None,
                },
                _ => continue,
            };
            return base.map(|color| apply_mods(color, c));
        }
        None
    }

    /// Fill colour of a `spPr`-like node: `Some(None)` = explicitly no fill.
    fn fill(&self, props: &Node) -> Option<Option<Rgb>> {
        for child in &props.children {
            match child.name.as_str() {
                "noFill" => return Some(None),
                "solidFill" => return Some(self.color(child)),
                "gradFill" => {
                    // Average of the gradient stops approximates the look.
                    let mut stops = Vec::new();
                    child.find_all("gs", &mut stops);
                    let colors: Vec<Rgb> = stops.iter().filter_map(|gs| self.color(gs)).collect();
                    if colors.is_empty() {
                        return Some(None);
                    }
                    let avg = [0, 1, 2].map(|i| {
                        (colors.iter().map(|c| c[i] as u32).sum::<u32>() / colors.len() as u32)
                            as u8
                    });
                    return Some(Some(avg));
                }
                "pattFill" => return Some(child.child("fgClr").and_then(|c| self.color(c))),
                "grpFill" => return None,
                _ => {}
            }
        }
        None
    }

    fn line(&self, props: Option<&Node>, style: Option<&Node>, scale: f32) -> Option<Stroke> {
        let ln = props.and_then(|p| p.child("ln"));
        if let Some(ln) = ln {
            if ln.child("noFill").is_some() {
                return None;
            }
            let width = ln.num("w").map_or(0.75, emu_pt).max(0.25) * scale;
            let color = ln
                .child("solidFill")
                .and_then(|f| self.color(f))
                .or_else(|| {
                    ln.child("gradFill")
                        .and_then(|g| g.find("gs"))
                        .and_then(|gs| self.color(gs))
                })
                .or_else(|| {
                    style
                        .and_then(|s| s.child("lnRef"))
                        .filter(|r| r.attr("idx").is_some_and(|i| i != "0"))
                        .and_then(|r| self.color(r))
                })?;
            return Some(Stroke {
                color,
                width_pt: width,
            });
        }
        let r = style?.child("lnRef")?;
        let idx = r.num("idx").unwrap_or(0);
        if idx == 0 {
            return None;
        }
        Some(Stroke {
            color: self.color(r)?,
            width_pt: 0.75 * idx as f32 * scale,
        })
    }

    /// Background colour or picture of a slide/layout/master part.
    fn background(
        &mut self,
        part: &Node,
        dir: &str,
        rels: &HashMap<String, Relationship>,
    ) -> Option<Background> {
        let bg = part.path(&["cSld", "bg"])?;
        if let Some(pr) = bg.child("bgPr") {
            if let Some(blip) = pr.path(&["blipFill", "blip"]) {
                if let Some(data) = blip
                    .attr("embed")
                    .and_then(|id| rels.get(id))
                    .filter(|r| !r.external)
                    .and_then(|r| part_path(&r.target, dir).ok())
                    .and_then(|target| match self.image(&target) {
                        Ok(data) => Some(data),
                        Err(err) => {
                            self.warn(format!("Background picture: {err}"));
                            None
                        }
                    })
                {
                    return Some(Background::Picture(data));
                }
            }
            return self.fill(pr).flatten().map(Background::Color);
        }
        bg.child("bgRef")
            .and_then(|r| self.color(r))
            .map(Background::Color)
    }

    /// Layout and master parts for a slide layout part (cached).
    fn inherited(&mut self, layout_path: &str) -> Arc<Inherited> {
        if let Some(found) = self.parts.get(layout_path) {
            return found.clone();
        }
        let layout = self.part(layout_path);
        let master = layout.as_ref().and_then(|l| {
            related(&l.rels, "/slideMaster").and_then(|r| part_path(&r.target, &l.dir).ok())
        });
        let master = master.and_then(|m| self.part(&m));
        let inherited = Arc::new(Inherited { layout, master });
        self.parts
            .insert(layout_path.to_string(), inherited.clone());
        inherited
    }

    fn slide(&mut self, path: &str) -> Result<ViewSlide, PptxError> {
        let xml = read_zip_string(&mut self.archive, path)?;
        let tree = parse_tree(&xml)?;
        let (dir, rels) = self.rels(path);
        let inherited =
            match related(&rels, "/slideLayout").and_then(|r| part_path(&r.target, &dir).ok()) {
                Some(layout) => self.inherited(&layout),
                None => Arc::new(Inherited {
                    layout: None,
                    master: None,
                }),
            };
        let mut slide = ViewSlide::default();
        let mut elements = Vec::new();

        // Background: slide, then layout, then master.
        let mut background = self.background(&tree, &dir, &rels);
        for part in [&inherited.layout, &inherited.master].into_iter().flatten() {
            if background.is_none() {
                background = self.background(&part.tree, &part.dir, &part.rels);
            }
        }
        match background {
            Some(Background::Color(color)) => slide.background = Some(color),
            Some(Background::Picture(data)) => {
                slide.background = Some([255, 255, 255]);
                elements.push(Element::Picture(PictureElement {
                    rect: PtRect::new(0.0, 0.0, self.size_pt.0, self.size_pt.1),
                    rotation: 0.0,
                    data,
                    crop: [0.0, 0.0, 1.0, 1.0],
                    stroke: None,
                }));
            }
            None => slide.background = self.colors.get("bg1").copied().or(Some([255, 255, 255])),
        }

        // Decorations from the master and layout (not their placeholders).
        let show = |n: &Node| n.flag("showMasterSp").unwrap_or(true);
        if show(&tree) {
            let layout_shows_master = inherited.layout.as_ref().is_none_or(|l| show(&l.tree));
            let parts: Vec<&Part> = [
                inherited.master.as_ref().filter(|_| layout_shows_master),
                inherited.layout.as_ref(),
            ]
            .into_iter()
            .flatten()
            .collect();
            for part in parts {
                if let Some(sp_tree) = part.tree.path(&["cSld", "spTree"]) {
                    let scope = Scope {
                        dir: &part.dir,
                        rels: &part.rels,
                        inherited: &inherited,
                        is_slide: false,
                    };
                    self.walk(sp_tree, Transform::IDENTITY, scope, &mut elements);
                }
            }
        }
        if let Some(sp_tree) = tree.path(&["cSld", "spTree"]) {
            let scope = Scope {
                dir: &dir,
                rels: &rels,
                inherited: &inherited,
                is_slide: true,
            };
            self.walk(sp_tree, Transform::IDENTITY, scope, &mut elements);
        }
        if elements.len() > MAX_ELEMENTS_PER_SLIDE {
            elements.truncate(MAX_ELEMENTS_PER_SLIDE);
            self.warn(format!("{path}: too many objects; some were not shown"));
        }
        slide.elements = elements;
        if let Some(notes) =
            related(&rels, "/notesSlide").and_then(|r| part_path(&r.target, &dir).ok())
        {
            if let Ok(Some(xml)) = read_optional_zip_string(&mut self.archive, &notes) {
                if let Ok(tree) = parse_tree(&xml) {
                    slide.notes = notes_text(&tree);
                }
            }
        }
        Ok(slide)
    }

    fn walk(
        &mut self,
        group: &Node,
        transform: Transform,
        scope: Scope<'_>,
        out: &mut Vec<Element>,
    ) {
        for child in &group.children {
            match child.name.as_str() {
                "sp" => self.shape(child, transform, scope, out),
                "pic" => self.picture(child, transform, scope, out),
                "cxnSp" => self.connector(child, transform, out),
                "grpSp" => {
                    let inner = child
                        .path(&["grpSpPr", "xfrm"])
                        .map_or(transform, |x| transform.group(x));
                    self.walk(child, inner, scope, out);
                }
                "graphicFrame" => self.frame(child, transform, scope, out),
                "AlternateContent" => {
                    // Prefer the plain DrawingML fallback when there is one.
                    if let Some(choice) = child.child("Fallback").or_else(|| child.child("Choice"))
                    {
                        self.walk(choice, transform, scope, out);
                    }
                }
                "contentPart" => self.warn("Ink drawings are not shown"),
                _ => {}
            }
        }
    }

    /// Build the style chains for a text body inside `shape`.
    fn text_style<'a>(
        &'a self,
        shape: &'a Node,
        scope: Scope<'a>,
        placeholder: Option<&(String, Option<String>)>,
    ) -> TextStyle<'a> {
        let mut lists = Vec::new();
        let mut bodies = Vec::new();
        if let Some(body) = shape.child("txBody") {
            lists.extend(body.child("lstStyle"));
            bodies.extend(body.child("bodyPr"));
        }
        let kind = placeholder.map(|(k, _)| k.as_str());
        if let Some((k, idx)) = placeholder {
            for ph in scope.inherited.placeholders(k, idx.as_deref()) {
                if let Some(body) = ph.child("txBody") {
                    lists.extend(body.child("lstStyle"));
                    bodies.extend(body.child("bodyPr"));
                }
            }
        }
        lists.extend(scope.inherited.master_style(kind));
        lists.extend(self.default_text_style.as_ref());
        let default_color = shape
            .path(&["style", "fontRef"])
            .and_then(|r| self.color(r));
        TextStyle {
            lists,
            bodies,
            default_color,
            default_bold: false,
        }
    }

    fn text_frame(&self, body: &Node, style: &TextStyle<'_>, scale: f32) -> TextFrame {
        let body_attr = |key: &str| style.bodies.iter().find_map(|b| b.attr(key));
        let body_num = |key: &str| style.bodies.iter().find_map(|b| b.num(key));
        let font_scale = style
            .bodies
            .first()
            .and_then(|b| b.child("normAutofit"))
            .and_then(|a| a.num("fontScale"))
            .map_or(1.0, |v| v as f32 / 100_000.0);
        let anchor = match body_attr("anchor") {
            Some("ctr") => Anchor::Middle,
            Some("b") => Anchor::Bottom,
            _ => Anchor::Top,
        };
        let inset = |key: &str, default: i64| emu_pt(body_num(key).unwrap_or(default)) * scale;
        let mut frame = TextFrame {
            paragraphs: Vec::new(),
            anchor,
            insets: [
                inset("lIns", 91_440),
                inset("tIns", 45_720),
                inset("rIns", 91_440),
                inset("bIns", 45_720),
            ],
            wrap: body_attr("wrap") != Some("none"),
        };
        let mut counters = [0usize; 9];
        for p in body.children_named("p") {
            let ppr = p.child("pPr");
            let level = ppr.and_then(|n| n.num("lvl")).unwrap_or(0).clamp(0, 8) as usize;
            let level_name = format!("lvl{}pPr", level + 1);
            let mut levels: Vec<&Node> = Vec::new();
            levels.extend(ppr);
            levels.extend(style.lists.iter().filter_map(|l| l.child(&level_name)));
            let lvl_attr = |key: &str| levels.iter().find_map(|n| n.attr(key));
            let def_rprs: Vec<&Node> = levels.iter().filter_map(|n| n.child("defRPr")).collect();

            let align = match lvl_attr("algn") {
                Some("ctr") => Align::Center,
                Some("r") => Align::Right,
                Some("just") | Some("dist") => Align::Justify,
                _ => Align::Left,
            };
            let mar_l = lvl_attr("marL")
                .and_then(|v| v.parse().ok())
                .map_or(0.0, emu_pt)
                * scale;
            let first = lvl_attr("indent")
                .and_then(|v| v.parse().ok())
                .map_or(0.0, emu_pt)
                * scale;
            let spacing =
                |name: &str| -> Option<&Node> { levels.iter().find_map(|n| n.child(name)) };
            let line_spacing = spacing("lnSpc")
                .and_then(|n| n.child("spcPct"))
                .and_then(|n| n.num("val"))
                .map_or(1.0, |v| (v as f32 / 100_000.0).clamp(0.5, 3.0));
            let space_pt = |name: &str| {
                spacing(name)
                    .and_then(|n| n.child("spcPts"))
                    .and_then(|n| n.num("val"))
                    .map_or(0.0, |v| v as f32 / 100.0 * scale)
            };

            // Run properties: explicit, then inherited defaults by level.
            let run_props = |rpr: Option<&Node>| {
                let get = |key: &str| {
                    rpr.and_then(|r| r.attr(key))
                        .or_else(|| def_rprs.iter().find_map(|d| d.attr(key)))
                };
                let size = get("sz")
                    .and_then(|v| v.parse::<f32>().ok())
                    .map_or(18.0, |v| v / 100.0)
                    * font_scale
                    * scale;
                let color = rpr
                    .and_then(|r| r.child("solidFill"))
                    .and_then(|f| self.color(f))
                    .or(style.default_color)
                    .or_else(|| {
                        def_rprs
                            .iter()
                            .find_map(|d| d.child("solidFill"))
                            .and_then(|f| self.color(f))
                    })
                    .unwrap_or_else(|| self.text_color());
                let bold = get("b").map_or(style.default_bold, |v| v == "1" || v == "true");
                let italic = get("i").is_some_and(|v| v == "1" || v == "true");
                let underline = get("u").is_some_and(|v| v != "none");
                let strike = get("strike").is_some_and(|v| v != "noStrike");
                TextRun {
                    text: String::new(),
                    size_pt: size.clamp(1.0, 400.0),
                    color,
                    bold,
                    italic,
                    underline,
                    strike,
                }
            };

            let mut runs = Vec::new();
            for part in &p.children {
                match part.name.as_str() {
                    "r" | "fld" => {
                        let mut run = run_props(part.child("rPr"));
                        run.text = part.child("t").map(|t| t.text.clone()).unwrap_or_default();
                        if part.name == "fld" && run.text.is_empty() {
                            continue;
                        }
                        runs.push(run);
                    }
                    "br" => {
                        let mut run = run_props(part.child("rPr"));
                        run.text = "\n".into();
                        runs.push(run);
                    }
                    _ => {}
                }
            }
            let empty_size_pt = run_props(p.child("endParaRPr")).size_pt;
            let has_text = runs.iter().any(|r| !r.text.trim().is_empty());

            // Bullets: the first level that says anything decides.
            let bullet_node = levels.iter().find(|n| {
                n.children.iter().any(|c| {
                    matches!(
                        c.name.as_str(),
                        "buNone" | "buChar" | "buAutoNum" | "buBlip"
                    )
                })
            });
            let mut bullet = None;
            if let Some(node) = bullet_node.filter(|_| has_text) {
                if let Some(ch) = node.child("buChar").and_then(|c| c.attr("char")) {
                    bullet = Some(normalize_bullet(ch));
                } else if let Some(auto) = node.child("buAutoNum") {
                    counters[level] += 1;
                    let start = auto.num("startAt").unwrap_or(1).max(1) as usize;
                    bullet = Some(auto_number(
                        auto.attr("type").unwrap_or("arabicPeriod"),
                        counters[level] + start - 1,
                    ));
                } else if node.child("buBlip").is_some() {
                    bullet = Some("•".into());
                }
            }
            if bullet_node.is_none_or(|n| n.child("buAutoNum").is_none()) && has_text {
                counters[level..].iter_mut().for_each(|c| *c = 0);
            }

            frame.paragraphs.push(Paragraph {
                align,
                indent_pt: mar_l,
                first_line_pt: first,
                bullet,
                runs,
                empty_size_pt,
                line_spacing,
                space_before_pt: space_pt("spcBef"),
                space_after_pt: space_pt("spcAft"),
            });
        }
        while frame
            .paragraphs
            .last()
            .is_some_and(|p| p.runs.iter().all(|r| r.text.is_empty()))
            && frame.paragraphs.len() > 1
        {
            frame.paragraphs.pop();
        }
        frame
    }

    fn shape(
        &mut self,
        shape: &Node,
        transform: Transform,
        scope: Scope<'_>,
        out: &mut Vec<Element>,
    ) {
        let placeholder = placeholder_of(shape);
        if placeholder.is_some() && !scope.is_slide {
            return; // layout/master placeholders are prompts, not content
        }
        let inherited_ph: Vec<&Node> = placeholder
            .as_ref()
            .map(|(k, idx)| scope.inherited.placeholders(k, idx.as_deref()))
            .unwrap_or_default();
        let xfrm = shape.path(&["spPr", "xfrm"]).or_else(|| {
            inherited_ph
                .iter()
                .find_map(|ph| ph.path(&["spPr", "xfrm"]))
        });
        let Some(emu) = xfrm.and_then(xfrm_rect) else {
            if shape
                .child("txBody")
                .is_some_and(|b| !b.all_text().trim().is_empty())
            {
                self.warn("A text box without a position was not shown");
            }
            return;
        };
        let rect = transform.rect(emu);
        let scale = transform.scale_pt();
        let props = shape.child("spPr");
        let style_node = shape.child("style");

        let prst = props
            .and_then(|p| p.child("prstGeom"))
            .and_then(|g| g.attr("prst"));
        if prst == Some("line") || prst.is_some_and(|p| p.starts_with("straightConnector")) {
            self.connector(shape, transform, out);
            return;
        }
        let geometry = match prst {
            Some(p) => geometry(p).unwrap_or_else(|| {
                self.warn(format!("Shape “{p}” is drawn as a rectangle"));
                Geometry::Rect
            }),
            None if props.is_some_and(|p| p.child("custGeom").is_some()) => {
                self.warn("Freeform shapes are drawn as rectangles");
                Geometry::Rect
            }
            None => Geometry::Rect,
        };
        let mut fill = props.and_then(|p| self.fill(p));
        if fill.is_none() {
            // Placeholders can inherit their fill; plain shapes use the theme style.
            fill = inherited_ph
                .iter()
                .find_map(|ph| ph.child("spPr").and_then(|p| self.fill(p)));
        }
        let fill = fill.unwrap_or_else(|| {
            style_node
                .and_then(|s| s.child("fillRef"))
                .filter(|r| r.attr("idx").is_some_and(|i| i != "0"))
                .and_then(|r| self.color(r))
        });
        let stroke = self.line(props, style_node, scale);

        let text = shape.child("txBody").map(|body| {
            let style = self.text_style(shape, scope, placeholder.as_ref());
            self.text_frame(body, &style, scale)
        });
        let text = text.filter(|t| !t.is_blank());
        if fill.is_none() && stroke.is_none() && text.is_none() {
            return;
        }
        let rot = rotation(xfrm);
        // SmartArt drawings give text its own rectangle.
        if let (Some(text), Some(txt_rect)) = (
            text.clone(),
            shape
                .child("txXfrm")
                .and_then(xfrm_rect)
                .map(|r| transform.rect(r)),
        ) {
            out.push(Element::Shape(ShapeElement {
                rect,
                rotation: rot,
                geometry,
                fill,
                stroke,
                text: None,
            }));
            out.push(Element::Shape(ShapeElement {
                rect: txt_rect,
                rotation: rotation(shape.child("txXfrm")),
                geometry: Geometry::Rect,
                fill: None,
                stroke: None,
                text: Some(text),
            }));
            return;
        }
        out.push(Element::Shape(ShapeElement {
            rect,
            rotation: rot,
            geometry,
            fill,
            stroke,
            text,
        }));
    }

    fn connector(&mut self, shape: &Node, transform: Transform, out: &mut Vec<Element>) {
        let props = shape.child("spPr");
        let Some(xfrm) = props.and_then(|p| p.child("xfrm")) else {
            return;
        };
        let Some((x, y, w, h)) = xfrm_rect(xfrm) else {
            return;
        };
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + h);
        if xfrm.flag("flipH") == Some(true) {
            std::mem::swap(&mut x0, &mut x1);
        }
        if xfrm.flag("flipV") == Some(true) {
            std::mem::swap(&mut y0, &mut y1);
        }
        let Some(stroke) = self
            .line(props, shape.child("style"), transform.scale_pt())
            .or(
                // A connector with no line properties still draws a thin line.
                Some(Stroke {
                    color: self.text_color(),
                    width_pt: 0.75,
                }),
            )
        else {
            return;
        };
        let ln = props.and_then(|p| p.child("ln"));
        let arrow = |name: &str| {
            ln.and_then(|l| l.child(name))
                .and_then(|e| e.attr("type"))
                .is_some_and(|t| t != "none")
        };
        let p0 = transform.apply(x0, y0);
        let p1 = transform.apply(x1, y1);
        let pt = |(x, y): (f64, f64)| ((x / EMU_PER_PT) as f32, (y / EMU_PER_PT) as f32);
        if shape
            .path(&["spPr", "prstGeom"])
            .and_then(|g| g.attr("prst"))
            .is_some_and(|p| p.starts_with("bentConnector") || p.starts_with("curvedConnector"))
        {
            self.warn("Elbow and curved connectors are drawn as straight lines");
        }
        out.push(Element::Line(LineElement {
            from: pt(p0),
            to: pt(p1),
            stroke,
            head_arrow: arrow("headEnd"),
            tail_arrow: arrow("tailEnd"),
        }));
    }

    fn picture(
        &mut self,
        pic: &Node,
        transform: Transform,
        scope: Scope<'_>,
        out: &mut Vec<Element>,
    ) {
        let xfrm = pic.path(&["spPr", "xfrm"]);
        let emu = xfrm.and_then(xfrm_rect).or_else(|| {
            placeholder_of(pic).and_then(|(kind, idx)| {
                scope
                    .inherited
                    .placeholders(&kind, idx.as_deref())
                    .iter()
                    .find_map(|ph| ph.path(&["spPr", "xfrm"]).and_then(xfrm_rect))
            })
        });
        let Some(emu) = emu else {
            return;
        };
        let Some(fill) = pic.child("blipFill") else {
            return;
        };
        let Some(rid) = fill.child("blip").and_then(|b| b.attr("embed")) else {
            self.warn("A linked (non-embedded) picture was not shown");
            return;
        };
        let Some(target) = scope
            .rels
            .get(rid)
            .filter(|r| !r.external)
            .and_then(|r| part_path(&r.target, scope.dir).ok())
        else {
            self.warn("A picture with a missing relationship was not shown");
            return;
        };
        let crop = fill.child("srcRect").map_or([0.0, 0.0, 1.0, 1.0], |s| {
            let f = |k: &str| s.num(k).unwrap_or(0) as f32 / 100_000.0;
            [f("l"), f("t"), 1.0 - f("r"), 1.0 - f("b")]
        });
        let stroke = self.line(pic.child("spPr"), pic.child("style"), transform.scale_pt());
        match self.image(&target) {
            Ok(data) => out.push(Element::Picture(PictureElement {
                rect: transform.rect(emu),
                rotation: rotation(xfrm),
                data,
                crop,
                stroke,
            })),
            Err(err) => self.warn(err),
        }
    }

    fn image(&mut self, target: &str) -> Result<Arc<Vec<u8>>, String> {
        if let Some(data) = self.images.get(target) {
            return Ok(data.clone());
        }
        let lower = target.to_lowercase();
        if [".emf", ".wmf", ".svg", ".tif", ".tiff"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            let ext = lower.rsplit('.').next().unwrap_or_default().to_uppercase();
            return Err(format!("{ext} pictures are not shown"));
        }
        let file = self
            .archive
            .by_name(target)
            .map_err(|e| format!("Picture {target}: {e}"))?;
        if file.size() > MAX_IMAGE_BYTES {
            return Err("Pictures over 16 MiB are not shown".into());
        }
        if self.image_bytes + file.size() > MAX_TOTAL_IMAGE_BYTES {
            return Err("Some pictures were skipped (96 MiB total limit)".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Picture {target}: {e}"))?;
        crate::decode_image(&bytes)
            .map_err(|_| "Some pictures use an unsupported format".to_string())?;
        self.image_bytes += bytes.len() as u64;
        let data = Arc::new(bytes);
        self.images.insert(target.to_string(), data.clone());
        Ok(data)
    }

    fn frame(
        &mut self,
        frame: &Node,
        transform: Transform,
        scope: Scope<'_>,
        out: &mut Vec<Element>,
    ) {
        let Some(emu) = frame.child("xfrm").and_then(xfrm_rect) else {
            return;
        };
        let rect = transform.rect(emu);
        let Some(data) = frame.path(&["graphic", "graphicData"]) else {
            return;
        };
        let uri = data.attr("uri").unwrap_or_default();
        if let Some(table) = data.child("tbl") {
            let table = self.table(table, rect, transform.scale_pt());
            out.push(Element::Table(table));
        } else if uri.ends_with("/chart") || data.child("chart").is_some() {
            match self.chart(data, rect, scope) {
                Ok(chart) => out.push(Element::Chart(chart)),
                Err(err) => self.warn(err),
            }
        } else if uri.ends_with("/diagram") || data.child("relIds").is_some() {
            if !self.smartart(data, emu, transform, scope, out) {
                self.warn("A SmartArt graphic without a saved drawing was not shown");
            }
        } else if let Some(pic) = data.find("pic") {
            // OLE objects and similar keep a preview picture.
            let mut fake = clone_node(pic);
            if fake.path(&["spPr", "xfrm"]).is_none() {
                let xfrm = clone_node(frame.child("xfrm").expect("checked"));
                match fake.children.iter_mut().find(|c| c.name == "spPr") {
                    Some(sp) => sp.children.push(xfrm),
                    None => fake.children.push(Node {
                        name: "spPr".into(),
                        children: vec![xfrm],
                        ..Node::default()
                    }),
                }
            }
            self.picture(&fake, transform, scope, out);
        } else {
            self.warn("Embedded objects (video, OLE, …) are not shown");
        }
    }

    fn table(&mut self, tbl: &Node, rect: PtRect, scale: f32) -> TableElement {
        let pr = tbl.child("tblPr");
        let first_row = pr.and_then(|p| p.flag("firstRow")).unwrap_or(false);
        let band_row = pr.and_then(|p| p.flag("bandRow")).unwrap_or(false);
        let styled = pr.is_some_and(|p| p.child("tableStyleId").is_some()) || first_row || band_row;
        let accent = self.accent(0);
        let col_widths: Vec<f32> = tbl
            .child("tblGrid")
            .map(|g| {
                g.children_named("gridCol")
                    .map(|c| c.num("w").map_or(72.0, emu_pt) * scale)
                    .collect()
            })
            .unwrap_or_default();
        let mut row_heights = Vec::new();
        let mut rows = Vec::new();
        for (r, tr) in tbl.children_named("tr").enumerate() {
            row_heights.push(tr.num("h").map_or(18.0, emu_pt) * scale);
            let header = first_row && r == 0;
            let mut cells = Vec::new();
            for tc in tr.children_named("tc") {
                let tc_pr = tc.child("tcPr");
                let covered = tc.flag("hMerge") == Some(true) || tc.flag("vMerge") == Some(true);
                let explicit = tc_pr.and_then(|p| self.fill(p));
                let fill = match explicit {
                    Some(fill) => fill,
                    None if styled => Some(if header {
                        accent
                    } else if band_row && (r - usize::from(first_row)) % 2 == 0 {
                        mix(accent, [255, 255, 255], 0.75)
                    } else {
                        mix(accent, [255, 255, 255], 0.88)
                    }),
                    None => None,
                };
                let default_color = if header && styled && explicit.is_none() {
                    Some([255, 255, 255])
                } else {
                    None
                };
                let body = tc.child("txBody");
                let mut text = match body {
                    Some(body) => {
                        let lists: Vec<&Node> = body.child("lstStyle").into_iter().collect();
                        let style = TextStyle {
                            lists,
                            bodies: body.child("bodyPr").into_iter().collect(),
                            default_color,
                            default_bold: header && styled,
                        };
                        self.text_frame(body, &style, scale)
                    }
                    None => TextFrame::default(),
                };
                let mar =
                    |k: &str, d: i64| emu_pt(tc_pr.and_then(|p| p.num(k)).unwrap_or(d)) * scale;
                text.insets = [
                    mar("marL", 91_440),
                    mar("marT", 45_720),
                    mar("marR", 91_440),
                    mar("marB", 45_720),
                ];
                text.anchor = match tc_pr.and_then(|p| p.attr("anchor")) {
                    Some("ctr") => Anchor::Middle,
                    Some("b") => Anchor::Bottom,
                    _ => Anchor::Top,
                };
                cells.push(TableCell {
                    text,
                    fill,
                    col_span: if covered {
                        0
                    } else {
                        tc.num("gridSpan").unwrap_or(1).max(1) as usize
                    },
                    row_span: if covered {
                        0
                    } else {
                        tc.num("rowSpan").unwrap_or(1).max(1) as usize
                    },
                });
            }
            rows.push(cells);
        }
        TableElement {
            rect,
            col_widths,
            row_heights,
            rows,
            border: Some(Stroke {
                color: if styled { [255, 255, 255] } else { [0, 0, 0] },
                width_pt: 1.0 * scale,
            }),
        }
    }

    fn chart(
        &mut self,
        data: &Node,
        rect: PtRect,
        scope: Scope<'_>,
    ) -> Result<ChartElement, String> {
        let rid = data
            .child("chart")
            .and_then(|c| c.attr("id"))
            .ok_or("A chart without data was not shown")?;
        let path = scope
            .rels
            .get(rid)
            .filter(|r| !r.external)
            .and_then(|r| part_path(&r.target, scope.dir).ok())
            .ok_or("A chart with a missing part was not shown")?;
        let xml = read_optional_zip_string(&mut self.archive, &path)
            .ok()
            .flatten()
            .ok_or("A chart with a missing part was not shown")?;
        let tree = parse_tree(&xml).map_err(|e| format!("Chart: {e}"))?;
        let chart = tree.child("chart").ok_or("Chart: missing chart element")?;
        let plot = chart.child("plotArea").ok_or("Chart: missing plot area")?;
        let group = plot
            .children
            .iter()
            .find(|c| c.name.ends_with("Chart"))
            .ok_or("Chart: no supported chart type")?;
        let val = |n: &Node, name: &str| {
            n.child(name)
                .and_then(|c| c.attr("val"))
                .map(str::to_string)
        };
        let kind = match group.name.as_str() {
            "barChart" | "bar3DChart" => {
                if val(group, "barDir").as_deref() == Some("bar") {
                    ChartKind::Bar
                } else {
                    ChartKind::Column
                }
            }
            "lineChart" | "line3DChart" | "radarChart" | "stockChart" => ChartKind::Line,
            "areaChart" | "area3DChart" => ChartKind::Area,
            "pieChart" | "pie3DChart" | "ofPieChart" => ChartKind::Pie,
            "doughnutChart" => ChartKind::Doughnut,
            "scatterChart" | "bubbleChart" => ChartKind::Scatter,
            other => {
                self.warn(format!("Chart type “{other}” is drawn as columns"));
                ChartKind::Column
            }
        };
        let stacked = val(group, "grouping").is_some_and(|g| g.contains("tacked"));
        let vary = val(group, "varyColors").is_some_and(|v| v == "1" || v == "true")
            && matches!(kind, ChartKind::Pie | ChartKind::Doughnut);

        let mut categories: Vec<String> = Vec::new();
        let mut series = Vec::new();
        let mut index = 0usize;
        for grp in plot.children.iter().filter(|c| c.name.ends_with("Chart")) {
            for ser in grp.children_named("ser") {
                let name = ser
                    .child("tx")
                    .map(|tx| {
                        let mut v = Vec::new();
                        tx.find_all("v", &mut v);
                        v.first().map(|n| n.text.clone()).unwrap_or_default()
                    })
                    .unwrap_or_else(|| format!("Series {}", index + 1));
                let cats = ser.child("cat").or_else(|| ser.child("xVal"));
                if categories.is_empty() {
                    if let Some(cats) = cats {
                        categories = points(cats)
                            .into_iter()
                            .map(|p| p.unwrap_or_default())
                            .collect();
                    }
                }
                let values: Vec<Option<f64>> = ser
                    .child("val")
                    .or_else(|| ser.child("yVal"))
                    .map(|v| {
                        points(v)
                            .into_iter()
                            .map(|p| p.and_then(|s| s.trim().parse::<f64>().ok()))
                            .collect()
                    })
                    .unwrap_or_default();
                let x_values = if kind == ChartKind::Scatter {
                    ser.child("xVal")
                        .map(|v| {
                            points(v)
                                .into_iter()
                                .map(|p| p.and_then(|s| s.trim().parse::<f64>().ok()))
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let sp = ser.child("spPr");
                let color = sp
                    .and_then(|p| self.fill(p).flatten())
                    .or_else(|| {
                        sp.and_then(|p| p.child("ln"))
                            .and_then(|l| l.child("solidFill"))
                            .and_then(|f| self.color(f))
                    })
                    .unwrap_or_else(|| self.accent(index));
                let count: usize = values_len(&values);
                let mut point_colors: Vec<Rgb> = if vary {
                    (0..count).map(|i| self.accent(i)).collect()
                } else {
                    Vec::new()
                };
                for dpt in ser.children_named("dPt") {
                    let Some(i) = dpt.child("idx").and_then(|n| n.num("val")) else {
                        continue;
                    };
                    let Some(c) = dpt.child("spPr").and_then(|p| self.fill(p).flatten()) else {
                        continue;
                    };
                    let i = i as usize;
                    if i < MAX_CHART_POINTS {
                        if point_colors.len() <= i {
                            point_colors.resize(i + 1, color);
                        }
                        point_colors[i] = c;
                    }
                }
                series.push(ChartSeries {
                    name,
                    values,
                    x_values,
                    color,
                    point_colors,
                });
                index += 1;
            }
        }
        if series.is_empty() {
            return Err("A chart without data was not shown".into());
        }
        let auto_deleted = chart
            .child("autoTitleDeleted")
            .and_then(|n| n.flag("val"))
            .unwrap_or(false);
        let title = chart
            .child("title")
            .map(|t| t.all_text())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                (!auto_deleted && series.len() == 1 && chart.child("title").is_some())
                    .then(|| series[0].name.clone())
            });
        Ok(ChartElement {
            rect,
            kind,
            stacked,
            title,
            categories,
            series,
            show_legend: chart.child("legend").is_some(),
        })
    }

    /// Draw a SmartArt graphic from its cached drawing part.
    fn smartart(
        &mut self,
        data: &Node,
        emu: (f64, f64, f64, f64),
        transform: Transform,
        scope: Scope<'_>,
        out: &mut Vec<Element>,
    ) -> bool {
        // The data part names the drawing's relationship id in its extension list.
        let drawing_rel = data
            .child("relIds")
            .and_then(|ids| ids.attr("dm"))
            .and_then(|dm| scope.rels.get(dm))
            .and_then(|r| part_path(&r.target, scope.dir).ok())
            .and_then(|path| {
                read_optional_zip_string(&mut self.archive, &path)
                    .ok()
                    .flatten()
            })
            .and_then(|xml| parse_tree(&xml).ok())
            .and_then(|tree| {
                tree.find("dataModelExt")
                    .and_then(|e| e.attr("relId"))
                    .map(str::to_string)
            });
        let rel = drawing_rel
            .as_deref()
            .and_then(|id| scope.rels.get(id))
            .or_else(|| {
                let drawings: Vec<_> = scope
                    .rels
                    .values()
                    .filter(|r| r.kind.ends_with("/diagramDrawing"))
                    .collect();
                (drawings.len() == 1).then(|| drawings[0])
            });
        let Some(path) = rel
            .filter(|r| !r.external)
            .and_then(|r| part_path(&r.target, scope.dir).ok())
        else {
            return false;
        };
        let Some(part) = self.part(&path) else {
            return false;
        };
        let Some(sp_tree) = part.tree.find("spTree") else {
            return false;
        };
        let inner = transform.translate(emu.0, emu.1);
        let drawing_scope = Scope {
            dir: &part.dir,
            rels: &part.rels,
            inherited: scope.inherited,
            is_slide: true,
        };
        self.walk(sp_tree, inner, drawing_scope, out);
        true
    }
}

enum Background {
    Color(Rgb),
    Picture(Arc<Vec<u8>>),
}

fn values_len(values: &[Option<f64>]) -> usize {
    values.len().min(MAX_CHART_POINTS)
}

/// Cached point values of a chart data reference (`strRef`, `numRef`, literals).
fn points(source: &Node) -> Vec<Option<String>> {
    let cache = ["strRef", "numRef", "multiLvlStrRef"]
        .iter()
        .find_map(|r| source.child(r))
        .and_then(|r| r.children.iter().find(|c| c.name.ends_with("Cache")))
        .or_else(|| source.child("strLit"))
        .or_else(|| source.child("numLit"));
    let Some(cache) = cache else {
        return Vec::new();
    };
    // Multi-level categories: use the innermost level.
    let cache = cache.child("lvl").unwrap_or(cache);
    let count = cache
        .child("ptCount")
        .and_then(|c| c.num("val"))
        .map(|c| c.clamp(0, MAX_CHART_POINTS as i64) as usize);
    let pts: Vec<(usize, String)> = cache
        .children_named("pt")
        .filter_map(|pt| {
            let idx = pt.num("idx")? as usize;
            (idx < MAX_CHART_POINTS).then(|| {
                (
                    idx,
                    pt.child("v").map(|v| v.text.clone()).unwrap_or_default(),
                )
            })
        })
        .collect();
    let len = count.unwrap_or_else(|| pts.iter().map(|(i, _)| i + 1).max().unwrap_or(0));
    let mut out = vec![None; len];
    for (i, v) in pts {
        if i < len {
            out[i] = Some(v);
        }
    }
    out
}

fn normalize_bullet(ch: &str) -> String {
    // Symbol/Wingdings private-use bullets have no glyph in general fonts.
    match ch.chars().next() {
        Some('\u{F0A7}') | Some('§') => "▪".into(),
        Some('\u{F0D8}') | Some('Ø') => "➢".into(),
        Some('\u{F0FC}') | Some('ü') => "✓".into(),
        Some(c) if ('\u{F000}'..='\u{F0FF}').contains(&c) => "•".into(),
        Some(_) => ch.to_string(),
        None => "•".into(),
    }
}

fn to_roman(mut n: usize) -> String {
    let table = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, text) in table {
        while n >= value {
            out.push_str(text);
            n -= value;
        }
    }
    out
}

fn to_alpha(n: usize) -> String {
    let n = n.max(1) - 1;
    let letter = (b'a' + (n % 26) as u8) as char;
    letter.to_string().repeat(n / 26 + 1)
}

fn auto_number(kind: &str, n: usize) -> String {
    let body = if kind.starts_with("alphaLc") {
        to_alpha(n)
    } else if kind.starts_with("alphaUc") {
        to_alpha(n).to_uppercase()
    } else if kind.starts_with("romanLc") {
        to_roman(n)
    } else if kind.starts_with("romanUc") {
        to_roman(n).to_uppercase()
    } else {
        n.to_string()
    };
    if kind.ends_with("ParenBoth") {
        format!("({body})")
    } else if kind.ends_with("ParenR") {
        format!("{body})")
    } else if kind.ends_with("Plain") {
        body
    } else {
        format!("{body}.")
    }
}

fn notes_text(tree: &Node) -> String {
    let Some(sp_tree) = tree.path(&["cSld", "spTree"]) else {
        return String::new();
    };
    sp_tree
        .children
        .iter()
        .filter(|c| c.name == "sp")
        .filter(|sp| placeholder_of(sp).is_some_and(|(kind, _)| kind == "body"))
        .filter_map(|sp| sp.child("txBody"))
        .map(|body| {
            body.children_named("p")
                .map(|p| {
                    p.children
                        .iter()
                        .map(|part| match part.name.as_str() {
                            "r" | "fld" => {
                                part.child("t").map(|t| t.text.clone()).unwrap_or_default()
                            }
                            "br" => "\n".into(),
                            _ => String::new(),
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
