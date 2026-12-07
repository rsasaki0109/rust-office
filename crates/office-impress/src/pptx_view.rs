//! Best-effort PPTX reader for read-only viewing.
//!
//! [`crate::load_pptx_bytes`] refuses decks whose content the editor could not
//! save back without loss. A viewer has no such constraint, so this reader
//! keeps what it can show — positioned text, filled rectangles/ellipses,
//! pictures, table text, backgrounds and speaker notes — and reports what it
//! skipped instead of failing. Package size and ZIP limits are still enforced.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use zip::ZipArchive;

use crate::model::{Presentation, Slide, SLIDE_HEIGHT_PT};
use crate::objects::{Bounds, ObjectKind, ShapeKind, SlideObject};
use crate::pptx::PptxError;
use crate::pptx_read::{
    parse_relationships, parse_slide_ids, part_path, read_optional_zip_string, read_zip_string,
    Relationship,
};
use crate::theme::Theme;

const MAX_NODES: usize = 400_000;
const MAX_DEPTH: usize = 256;
const MAX_OBJECTS_PER_SLIDE: usize = 2_000;
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const EMU_PER_PT: f64 = 12_700.0;

/// A presentation decoded for viewing, plus notes about content that was skipped.
pub struct ViewedPresentation {
    pub presentation: Presentation,
    pub warnings: Vec<String>,
}

/// Load a PPTX for display. Unsupported objects are skipped and reported in
/// [`ViewedPresentation::warnings`] rather than rejecting the whole file.
pub fn load_pptx_bytes_for_viewing(bytes: &[u8]) -> Result<ViewedPresentation, PptxError> {
    crate::pptx_limits::package_size(bytes.len() as u64)?;
    crate::pptx_limits::directory(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    crate::pptx_limits::archive(&mut archive)?;

    let manifest = read_zip_string(&mut archive, "ppt/presentation.xml")?;
    let ids = parse_slide_ids(&manifest)?;
    crate::pptx_limits::ModelBudget::slide_count(ids.len())?;
    let manifest_tree = parse_tree(&manifest)?;
    let (slide_w, slide_h) = manifest_tree
        .find("sldSz")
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

    let mut ctx = Context {
        archive,
        size: (slide_w.max(1) as f64, slide_h.max(1) as f64),
        images: HashMap::new(),
        image_bytes: 0,
        warnings: Vec::new(),
        parts: HashMap::new(),
        colors: HashMap::new(),
    };
    ctx.colors = ctx.theme_colors();

    let mut slides = Vec::new();
    for (number, id) in ids.iter().enumerate() {
        let Some(rel) = rels.get(id).filter(|r| !r.external) else {
            ctx.warn(format!("slide {}: missing slide relationship", number + 1));
            slides.push(Slide::blank());
            continue;
        };
        let slide = part_path(&rel.target, "ppt")
            .and_then(|path| ctx.slide(&path))
            .unwrap_or_else(|err| {
                ctx.warn(format!("slide {}: {err}", number + 1));
                Slide::blank()
            });
        slides.push(slide);
    }
    if slides.is_empty() {
        slides.push(Slide::blank());
    }

    let mut presentation = Presentation::new();
    presentation.title = String::new();
    presentation.theme = Theme::light();
    presentation.theme.name = "Imported".into();
    presentation.slides = slides;
    presentation.active = 0;
    presentation.mark_clean();
    let mut warnings = ctx.warnings;
    warnings.sort();
    warnings.dedup();
    Ok(ViewedPresentation {
        presentation,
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
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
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
    loop {
        let event = reader
            .read_event()
            .map_err(|err| PptxError::Parse(err.to_string()))?;
        match event {
            Event::Start(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() > MAX_DEPTH {
                    return Err(PptxError::Parse(
                        "XML part is too complex to display".into(),
                    ));
                }
                stack.push(start_node(&e)?);
            }
            Event::Empty(e) => {
                count += 1;
                if count > MAX_NODES {
                    return Err(PptxError::Parse(
                        "XML part is too complex to display".into(),
                    ));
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

// ------------------------------------------------------------------ placeholders

#[derive(Clone)]
struct Placeholder {
    kind: String,
    idx: Option<String>,
    rect: Option<(f64, f64, f64, f64)>,
    font_pt: Option<f32>,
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

fn collect_placeholders(tree: &Node) -> Vec<Placeholder> {
    let mut out = Vec::new();
    let Some(sp_tree) = tree.path(&["cSld", "spTree"]) else {
        return out;
    };
    for shape in sp_tree.children.iter().filter(|c| c.name == "sp") {
        let Some((kind, idx)) = placeholder_of(shape) else {
            continue;
        };
        let rect = shape.path(&["spPr", "xfrm"]).and_then(xfrm_rect);
        let font_pt = shape
            .child("txBody")
            .and_then(|b| b.find("defRPr").or_else(|| b.find("rPr")))
            .and_then(|r| r.num("sz"))
            .map(|sz| sz as f32 / 100.0);
        out.push(Placeholder {
            kind,
            idx,
            rect,
            font_pt,
        });
    }
    out
}

fn match_placeholder<'a>(
    list: &'a [Placeholder],
    kind: &str,
    idx: Option<&str>,
) -> Option<&'a Placeholder> {
    let same_kind = |p: &&Placeholder| p.kind == kind || (is_title(&p.kind) && is_title(kind));
    idx.and_then(|idx| {
        list.iter()
            .find(|p| p.idx.as_deref() == Some(idx) && same_kind(p))
    })
    .or_else(|| list.iter().find(same_kind))
    .or_else(|| idx.and_then(|idx| list.iter().find(|p| p.idx.as_deref() == Some(idx))))
}

/// Inherited placeholder geometry/size: slide layout first, then slide master.
#[derive(Default)]
struct Inherited {
    layout: Vec<Placeholder>,
    master: Vec<Placeholder>,
    master_title_pt: Option<f32>,
    master_body_pt: Option<f32>,
    background: Option<[u8; 3]>,
}

impl Inherited {
    fn rect(&self, kind: &str, idx: Option<&str>) -> Option<(f64, f64, f64, f64)> {
        match_placeholder(&self.layout, kind, idx)
            .and_then(|p| p.rect)
            .or_else(|| match_placeholder(&self.master, kind, idx).and_then(|p| p.rect))
    }

    fn font_pt(&self, kind: &str, idx: Option<&str>) -> Option<f32> {
        match_placeholder(&self.layout, kind, idx)
            .and_then(|p| p.font_pt)
            .or_else(|| match_placeholder(&self.master, kind, idx).and_then(|p| p.font_pt))
            .or(if is_title(kind) {
                self.master_title_pt
            } else {
                self.master_body_pt
            })
    }
}

// ------------------------------------------------------------------ reader

struct Context<R> {
    archive: ZipArchive<R>,
    /// Slide size in EMU.
    size: (f64, f64),
    images: HashMap<String, Arc<Vec<u8>>>,
    image_bytes: u64,
    warnings: Vec<String>,
    parts: HashMap<String, Arc<Inherited>>,
    colors: HashMap<String, [u8; 3]>,
}

fn rels_path(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((dir, file)) => (dir.to_string(), format!("{dir}/_rels/{file}.rels")),
        None => (String::new(), format!("_rels/{path}.rels")),
    }
}

fn related<'a>(rels: &'a HashMap<String, Relationship>, suffix: &str) -> Option<&'a Relationship> {
    rels.values()
        .find(|r| !r.external && r.kind.ends_with(suffix))
}

impl<R: Read + Seek> Context<R> {
    fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }

    fn rels(&mut self, path: &str) -> Result<(String, HashMap<String, Relationship>), PptxError> {
        let (dir, rels) = rels_path(path);
        let rels = match read_optional_zip_string(&mut self.archive, &rels)? {
            Some(xml) => parse_relationships(&xml)?,
            None => HashMap::new(),
        };
        Ok((dir, rels))
    }

    fn theme_colors(&mut self) -> HashMap<String, [u8; 3]> {
        let mut colors = HashMap::new();
        let Ok(Some(xml)) = read_optional_zip_string(&mut self.archive, "ppt/theme/theme1.xml")
        else {
            return colors;
        };
        let Ok(tree) = parse_tree(&xml) else {
            return colors;
        };
        if let Some(scheme) = tree.find("clrScheme") {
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

    /// Resolve the colour of an `a:solidFill`-like node.
    fn color(&self, fill: &Node) -> Option<[u8; 3]> {
        if let Some(c) = fill.child("srgbClr") {
            return c.attr("val").and_then(hex_rgb);
        }
        if let Some(c) = fill.child("schemeClr") {
            return c.attr("val").and_then(|v| self.colors.get(v).copied());
        }
        if let Some(c) = fill.child("sysClr") {
            return c.attr("lastClr").and_then(hex_rgb);
        }
        if let Some(c) = fill.child("prstClr") {
            return match c.attr("val")? {
                "black" => Some([0, 0, 0]),
                "white" => Some([255, 255, 255]),
                "red" => Some([255, 0, 0]),
                "green" => Some([0, 128, 0]),
                "blue" => Some([0, 0, 255]),
                "gray" | "grey" => Some([128, 128, 128]),
                _ => None,
            };
        }
        None
    }

    fn background(&self, tree: &Node) -> Option<[u8; 3]> {
        let bg = tree.path(&["cSld", "bg"])?;
        if let Some(fill) = bg.path(&["bgPr", "solidFill"]) {
            return self.color(fill);
        }
        bg.child("bgRef").and_then(|r| self.color(r))
    }

    /// Layout and master placeholders for a slide layout part (cached).
    fn inherited(&mut self, layout_path: &str) -> Arc<Inherited> {
        if let Some(found) = self.parts.get(layout_path) {
            return found.clone();
        }
        let mut inherited = Inherited::default();
        if let Ok(Some(xml)) = read_optional_zip_string(&mut self.archive, layout_path) {
            if let Ok(layout) = parse_tree(&xml) {
                inherited.layout = collect_placeholders(&layout);
                inherited.background = self.background(&layout);
            }
            let master = self.rels(layout_path).ok().and_then(|(dir, rels)| {
                related(&rels, "/slideMaster").and_then(|r| part_path(&r.target, &dir).ok())
            });
            if let Some(master) = master {
                if let Ok(Some(xml)) = read_optional_zip_string(&mut self.archive, &master) {
                    if let Ok(tree) = parse_tree(&xml) {
                        inherited.master = collect_placeholders(&tree);
                        inherited.background =
                            inherited.background.or_else(|| self.background(&tree));
                        let size = |style: &str| {
                            tree.path(&["txStyles", style])
                                .and_then(|s| s.find("defRPr"))
                                .and_then(|r| r.num("sz"))
                                .map(|sz| sz as f32 / 100.0)
                        };
                        inherited.master_title_pt = size("titleStyle");
                        inherited.master_body_pt = size("bodyStyle");
                    }
                }
            }
        }
        let inherited = Arc::new(inherited);
        self.parts
            .insert(layout_path.to_string(), inherited.clone());
        inherited
    }

    fn slide(&mut self, path: &str) -> Result<Slide, PptxError> {
        let xml = read_zip_string(&mut self.archive, path)?;
        let tree = parse_tree(&xml)?;
        let (dir, rels) = self.rels(path)?;
        let inherited =
            match related(&rels, "/slideLayout").and_then(|r| part_path(&r.target, &dir).ok()) {
                Some(layout) => self.inherited(&layout),
                None => Arc::new(Inherited::default()),
            };

        let mut slide = Slide::blank();
        if let Some(color) = self.background(&tree).or(inherited.background) {
            slide.objects.push(SlideObject {
                bounds: Bounds {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                },
                kind: ObjectKind::Shape {
                    shape: ShapeKind::Rectangle,
                    fill: color,
                },
            });
        }
        if let Some(sp_tree) = tree.path(&["cSld", "spTree"]) {
            let mut scope = SlideScope {
                dir: &dir,
                rels: &rels,
                inherited: &inherited,
                objects: &mut slide.objects,
            };
            self.walk(sp_tree, Transform::IDENTITY, &mut scope);
        }
        if slide.objects.len() > MAX_OBJECTS_PER_SLIDE {
            slide.objects.truncate(MAX_OBJECTS_PER_SLIDE);
            self.warn(format!("{path}: too many objects; some were not shown"));
        }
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

    fn walk(&mut self, group: &Node, transform: Transform, scope: &mut SlideScope<'_>) {
        for child in &group.children {
            match child.name.as_str() {
                "sp" => self.shape(child, transform, scope),
                "pic" => self.picture(child, transform, scope),
                "grpSp" => {
                    let inner = child
                        .path(&["grpSpPr", "xfrm"])
                        .map_or(transform, |x| transform.group(x));
                    self.walk(child, inner, scope);
                }
                "graphicFrame" => self.frame(child, transform, scope),
                "AlternateContent" => {
                    // Prefer the fallback rendering, which uses plain DrawingML.
                    if let Some(choice) = child.child("Fallback").or_else(|| child.child("Choice"))
                    {
                        self.walk(choice, transform, scope);
                    }
                }
                "cxnSp" => self.warn("Connector lines are not shown"),
                "contentPart" => self.warn("Ink/content parts are not shown"),
                _ => {}
            }
        }
    }

    fn bounds(&self, rect: (f64, f64, f64, f64), transform: Transform) -> Option<Bounds> {
        let (x, y, w, h) = rect;
        let (x0, y0) = transform.apply(x, y);
        let (x1, y1) = transform.apply(x + w, y + h);
        let (sw, sh) = self.size;
        let mut b = Bounds {
            x: (x0.min(x1) / sw) as f32,
            y: (y0.min(y1) / sh) as f32,
            w: ((x1 - x0).abs() / sw) as f32,
            h: ((y1 - y0).abs() / sh) as f32,
        };
        // Entirely off-slide objects are not visible.
        if b.x >= 1.0 || b.y >= 1.0 || b.x + b.w <= 0.0 || b.y + b.h <= 0.0 {
            return None;
        }
        // Clip to the slide, keeping the visible part where it is.
        let (right, bottom) = ((b.x + b.w).min(1.0), (b.y + b.h).min(1.0));
        b.x = b.x.max(0.0);
        b.y = b.y.max(0.0);
        b.w = right - b.x;
        b.h = bottom - b.y;
        b.constrain();
        Some(b)
    }

    /// Font scale from slide points to the 540 pt-high canvas the renderer uses.
    fn font_scale(&self) -> f32 {
        (SLIDE_HEIGHT_PT as f64 / (self.size.1 / EMU_PER_PT)) as f32
    }

    fn shape(&mut self, shape: &Node, transform: Transform, scope: &mut SlideScope<'_>) {
        let placeholder = placeholder_of(shape);
        let rect = shape
            .path(&["spPr", "xfrm"])
            .and_then(xfrm_rect)
            .or_else(|| {
                placeholder
                    .as_ref()
                    .and_then(|(kind, idx)| scope.inherited.rect(kind, idx.as_deref()))
            });
        let Some(rect) = rect else {
            if shape
                .child("txBody")
                .is_some_and(|b| !body_text(b, false).trim().is_empty())
            {
                self.warn("A text box without a position was not shown");
            }
            return;
        };
        let Some(bounds) = self.bounds(rect, transform) else {
            return;
        };

        let props = shape.child("spPr");
        let geometry = props
            .and_then(|p| p.child("prstGeom"))
            .and_then(|g| g.attr("prst"))
            .unwrap_or("rect");
        let fill = props.and_then(|p| {
            if p.child("noFill").is_some() {
                return None;
            }
            p.child("solidFill")
                .and_then(|f| self.color(f))
                .or_else(|| {
                    // Theme style reference for shapes drawn with the default style.
                    if p.child("solidFill").is_none() && p.child("gradFill").is_none() {
                        shape
                            .path(&["style", "fillRef"])
                            .filter(|r| r.attr("idx").is_some_and(|i| i != "0"))
                            .and_then(|r| self.color(r))
                    } else {
                        p.child("gradFill")
                            .and_then(|g| g.find("gs"))
                            .and_then(|gs| self.color(gs))
                    }
                })
        });
        if let Some(fill) = fill {
            let kind = match geometry {
                "ellipse" | "circle" => ShapeKind::Ellipse,
                "rect"
                | "roundRect"
                | "snip1Rect"
                | "snip2SameRect"
                | "round1Rect"
                | "round2SameRect"
                | "flowChartProcess"
                | "flowChartAlternateProcess" => ShapeKind::Rectangle,
                other => {
                    self.warn(format!("Shape “{other}” is drawn as a rectangle"));
                    ShapeKind::Rectangle
                }
            };
            scope.objects.push(SlideObject {
                bounds,
                kind: ObjectKind::Shape { shape: kind, fill },
            });
        }

        let Some(body) = shape.child("txBody") else {
            return;
        };
        let (kind, idx) = placeholder.clone().unwrap_or_default();
        let bullets = placeholder.is_some() && matches!(kind.as_str(), "body" | "obj");
        let text = body_text(body, bullets);
        if text.trim().is_empty() {
            return;
        }
        let run = body.find("rPr").or_else(|| body.find("endParaRPr"));
        let font_pt = run
            .and_then(|r| r.num("sz"))
            .map(|sz| sz as f32 / 100.0)
            .or_else(|| {
                body.path(&["lstStyle"])
                    .and_then(|s| s.find("defRPr"))
                    .and_then(|r| r.num("sz"))
                    .map(|sz| sz as f32 / 100.0)
            })
            .or_else(|| {
                placeholder
                    .as_ref()
                    .and_then(|_| scope.inherited.font_pt(&kind, idx.as_deref()))
            })
            .unwrap_or(if is_title(&kind) { 40.0 } else { 18.0 });
        let color = run
            .and_then(|r| r.child("solidFill"))
            .and_then(|f| self.color(f))
            .or_else(|| {
                shape
                    .path(&["style", "fontRef"])
                    .and_then(|r| self.color(r))
            })
            .or_else(|| self.colors.get("tx1").copied())
            .unwrap_or([30, 30, 30]);
        let font_pt = (font_pt * self.font_scale()).clamp(1.0, 200.0);
        scope.objects.push(SlideObject {
            bounds: inset(bounds, body, self.size),
            kind: ObjectKind::Text {
                text,
                font_pt,
                color,
            },
        });
    }

    fn picture(&mut self, pic: &Node, transform: Transform, scope: &mut SlideScope<'_>) {
        let Some(rect) = pic.path(&["spPr", "xfrm"]).and_then(xfrm_rect).or_else(|| {
            placeholder_of(pic).and_then(|(kind, idx)| scope.inherited.rect(&kind, idx.as_deref()))
        }) else {
            return;
        };
        let Some(bounds) = self.bounds(rect, transform) else {
            return;
        };
        let Some(rid) = pic
            .path(&["blipFill", "blip"])
            .and_then(|b| b.attr("embed"))
        else {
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
        match self.image(&target) {
            Ok(data) => scope.objects.push(SlideObject {
                bounds,
                kind: ObjectKind::Image { data },
            }),
            Err(err) => self.warn(format!("{target}: {err}")),
        }
    }

    fn image(&mut self, target: &str) -> Result<Arc<Vec<u8>>, String> {
        if let Some(data) = self.images.get(target) {
            return Ok(data.clone());
        }
        let file = self
            .archive
            .by_name(target)
            .map_err(|e| format!("cannot read picture: {e}"))?;
        if file.size() > MAX_IMAGE_BYTES {
            return Err("picture exceeds the 8 MiB limit".into());
        }
        if self.image_bytes + file.size() > MAX_TOTAL_IMAGE_BYTES {
            return Err("pictures exceed the 64 MiB total limit".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read picture: {e}"))?;
        crate::decode_image(&bytes).map_err(|e| format!("picture format not supported ({e})"))?;
        self.image_bytes += bytes.len() as u64;
        let data = Arc::new(bytes);
        self.images.insert(target.to_string(), data.clone());
        Ok(data)
    }

    fn frame(&mut self, frame: &Node, transform: Transform, scope: &mut SlideScope<'_>) {
        let Some(table) = frame.find("tbl") else {
            self.warn("Charts, diagrams and other embedded objects are not shown");
            return;
        };
        let Some(bounds) = frame
            .child("xfrm")
            .and_then(xfrm_rect)
            .and_then(|r| self.bounds(r, transform))
        else {
            return;
        };
        let rows: Vec<String> = table
            .children
            .iter()
            .filter(|r| r.name == "tr")
            .map(|row| {
                row.children
                    .iter()
                    .filter(|c| c.name == "tc")
                    .map(|cell| {
                        cell.child("txBody")
                            .map_or(String::new(), |b| body_text(b, false).replace('\n', " "))
                    })
                    .collect::<Vec<_>>()
                    .join("  |  ")
            })
            .collect();
        let font_pt = table
            .find("rPr")
            .and_then(|r| r.num("sz"))
            .map_or(14.0, |sz| sz as f32 / 100.0);
        self.warn("Tables are shown as plain text");
        scope.objects.push(SlideObject {
            bounds,
            kind: ObjectKind::Text {
                text: rows.join("\n"),
                font_pt: (font_pt * self.font_scale()).clamp(1.0, 200.0),
                color: self.colors.get("tx1").copied().unwrap_or([30, 30, 30]),
            },
        });
    }
}

struct SlideScope<'a> {
    dir: &'a str,
    rels: &'a HashMap<String, Relationship>,
    inherited: &'a Inherited,
    objects: &'a mut Vec<SlideObject>,
}

/// Apply the text body's insets (default 0.1" left/right, 0.05" top/bottom).
fn inset(bounds: Bounds, body: &Node, size: (f64, f64)) -> Bounds {
    let pr = body.child("bodyPr");
    let get = |key: &str, default: i64| pr.and_then(|p| p.num(key)).unwrap_or(default) as f64;
    let (l, r) = (get("lIns", 91_440) / size.0, get("rIns", 91_440) / size.0);
    let (t, b) = (get("tIns", 45_720) / size.1, get("bIns", 45_720) / size.1);
    let mut out = bounds;
    let w = bounds.w as f64 - l - r;
    let h = bounds.h as f64 - t - b;
    if w > 0.01 && h > 0.01 {
        out.x = (bounds.x as f64 + l) as f32;
        out.y = (bounds.y as f64 + t) as f32;
        out.w = w as f32;
        out.h = h as f32;
    }
    out.constrain();
    out
}

fn body_text(body: &Node, bullets: bool) -> String {
    let mut lines = Vec::new();
    for paragraph in body.children.iter().filter(|c| c.name == "p") {
        let mut line = String::new();
        for part in &paragraph.children {
            match part.name.as_str() {
                "r" | "fld" => {
                    if let Some(t) = part.child("t") {
                        line.push_str(&t.text);
                    }
                }
                "br" => line.push('\n'),
                _ => {}
            }
        }
        let props = paragraph.child("pPr");
        let no_bullet = props.is_some_and(|p| p.child("buNone").is_some());
        let explicit = props
            .and_then(|p| p.child("buChar"))
            .and_then(|b| b.attr("char"));
        let level = props.and_then(|p| p.num("lvl")).unwrap_or(0).clamp(0, 8) as usize;
        if !line.trim().is_empty() && (explicit.is_some() || (bullets && !no_bullet)) {
            let marker = explicit.unwrap_or("•");
            line = format!("{}{marker} {line}", "    ".repeat(level));
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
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
        .map(|b| body_text(b, false))
        .collect::<Vec<_>>()
        .join("\n")
}

fn hex_rgb(value: &str) -> Option<[u8; 3]> {
    if value.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(value, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const P: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;

    fn png() -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 10, 10, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn deck(slide: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::FileOptions::default();
        let mut add = |name: &str, data: &[u8]| {
            zip.start_file(name, options).unwrap();
            zip.write_all(data).unwrap();
        };
        add(
            "ppt/presentation.xml",
            format!(r#"<p:presentation {P}><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#).as_bytes(),
        );
        add(
            "ppt/_rels/presentation.xml.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
        );
        add(
            "ppt/slides/_rels/slide1.xml.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/></Relationships>"#,
        );
        add("ppt/slides/slide1.xml", slide.as_bytes());
        for (name, data) in extra {
            add(name, data);
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn pictures_text_shapes_and_tables_are_kept_for_viewing() {
        let slide = format!(
            r#"<p:sld {P}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>
            <p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
              <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12192000" cy="1000000"/></a:xfrm></p:spPr>
              <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="4400"/><a:t>Hello &amp; welcome</a:t></a:r></a:p></p:txBody></p:sp>
            <p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
              <p:blipFill><a:blip r:embed="rId2"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>
              <p:spPr><a:xfrm><a:off x="6096000" y="3429000"/><a:ext cx="3048000" cy="1714500"/></a:xfrm></p:spPr></p:pic>
            <p:grpSp><p:nvGrpSpPr/><p:grpSpPr><a:xfrm><a:off x="1000000" y="1000000"/><a:ext cx="2000000" cy="2000000"/><a:chOff x="0" y="0"/><a:chExt cx="1000000" cy="1000000"/></a:xfrm></p:grpSpPr>
              <p:sp><p:nvSpPr><p:cNvPr id="4" name="Oval"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
                <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="500000" cy="500000"/></a:xfrm><a:prstGeom prst="ellipse"/><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></p:spPr></p:sp></p:grpSp>
            <p:graphicFrame><p:nvGraphicFramePr/><p:xfrm><a:off x="0" y="5000000"/><a:ext cx="4000000" cy="1000000"/></p:xfrm>
              <a:graphic><a:graphicData><a:tbl><a:tr><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>A1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>B1</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>
            </p:spTree></p:cSld></p:sld>"#
        );
        let png = png();
        let bytes = deck(&slide, &[("ppt/media/image1.png", &png)]);
        assert!(
            crate::load_pptx_bytes(&bytes).is_err(),
            "strict reader rejects pictures"
        );

        let viewed = load_pptx_bytes_for_viewing(&bytes).unwrap();
        let objects = &viewed.presentation.slides[0].objects;
        assert!(objects.iter().any(|o| matches!(&o.kind,
            ObjectKind::Text { text, font_pt, .. } if text == "Hello & welcome" && (*font_pt - 44.0).abs() < 0.01)));
        let image = objects
            .iter()
            .find(|o| matches!(o.kind, ObjectKind::Image { .. }))
            .expect("picture kept");
        assert!((image.bounds.x - 0.5).abs() < 1e-3 && (image.bounds.y - 0.5).abs() < 1e-3);
        let oval = objects
            .iter()
            .find(|o| {
                matches!(
                    o.kind,
                    ObjectKind::Shape {
                        shape: ShapeKind::Ellipse,
                        fill: [255, 0, 0]
                    }
                )
            })
            .expect("grouped ellipse kept");
        // Group scales children by 2 and offsets by 1,000,000 EMU.
        assert!((oval.bounds.x - 1_000_000.0 / 12_192_000.0).abs() < 1e-4);
        assert!((oval.bounds.w - 1_000_000.0 / 12_192_000.0).abs() < 1e-4);
        assert!(objects.iter().any(|o| matches!(&o.kind,
            ObjectKind::Text { text, .. } if text == "A1  |  B1")));
        assert!(objects.iter().all(|o| o.validate().is_ok()));
    }

    #[test]
    fn broken_pictures_are_skipped_with_a_warning() {
        let slide = format!(
            r#"<p:sld {P}><p:cSld><p:spTree>
            <p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
              <p:blipFill><a:blip r:embed="rId2"/></p:blipFill>
              <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr></p:pic>
            </p:spTree></p:cSld></p:sld>"#
        );
        let bytes = deck(&slide, &[("ppt/media/image1.png", b"not an image")]);
        let viewed = load_pptx_bytes_for_viewing(&bytes).unwrap();
        assert!(viewed.presentation.slides[0].objects.is_empty());
        assert!(!viewed.warnings.is_empty());
    }
}
