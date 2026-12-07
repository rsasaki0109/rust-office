//! Read-only viewer for Writer, Calc and Impress documents.
//!
//! The viewer reuses the same document models, importers and renderers as the
//! desktop application, but has no editing, saving, printing or PDF export. It
//! works on raw bytes so it can run in a browser without a filesystem.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::{Align2, Color32, FontId, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind, Vec2};
use office_calc::{col_to_letters, CellAddr, Workbook};
use office_core::{
    apply_named_paragraph_defaults, Block, DocPosition, Document, EditFocus, NamedParagraphStyle,
    Paragraph, Run, Selection, Table, TextStyle,
};
use office_format::DocumentFormat;
use office_impress::{Presentation, SLIDE_HEIGHT_PT, SLIDE_WIDTH_PT};
use office_render::{
    document_canvas_size, ensure_image_textures, layout_document, paint_document, SlideTextures,
};

/// File extensions the viewer can open, for the browser file picker.
pub const ACCEPTED_EXTENSIONS: &str = ".docx,.odt,.json,.xlsx,.xlsm,.xls,.ods,.csv,.tsv,.pptx";

const CANVAS_BG: Color32 = Color32::from_rgb(0xE8, 0xEA, 0xED);
const GRID_LINE: Color32 = Color32::from_rgb(0xD0, 0xD4, 0xDA);
const HEADER_BG: Color32 = Color32::from_rgb(0xF1, 0xF3, 0xF4);
const HEADER_W: f32 = 48.0;
const HEADER_H: f32 = 22.0;

/// A file delivered to the viewer (from a picker, drag-and-drop or URL fetch).
pub struct IncomingFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Shared mailbox so asynchronous browser callbacks can hand data to the app.
#[derive(Clone, Default)]
pub struct Inbox {
    files: Arc<Mutex<Vec<Result<IncomingFile, String>>>>,
    font: Arc<Mutex<Option<Vec<u8>>>>,
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Inbox {
    pub fn push_file(&self, file: Result<IncomingFile, String>) {
        self.files.lock().unwrap().push(file);
        self.repaint();
    }

    pub fn push_font(&self, bytes: Vec<u8>) {
        *self.font.lock().unwrap() = Some(bytes);
        self.repaint();
    }

    fn repaint(&self) {
        if let Some(ctx) = self.ctx.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }
}

enum Content {
    Welcome,
    Writer {
        document: Box<Document>,
        textures: HashMap<String, egui::TextureHandle>,
    },
    Calc(Box<Workbook>),
    Impress {
        presentation: Box<Presentation>,
        main: SlideTextures,
        thumbs: Vec<SlideTextures>,
    },
}

pub struct ViewerApp {
    inbox: Inbox,
    content: Content,
    file_name: String,
    error: Option<String>,
    /// Content that could not be shown for the open file.
    notices: Vec<String>,
    zoom: f32,
    loading: bool,
    /// Opens the platform file picker; `None` where unsupported.
    picker: Option<Box<dyn Fn(Inbox)>>,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, inbox: Inbox) -> Self {
        *inbox.ctx.lock().unwrap() = Some(cc.egui_ctx.clone());
        cc.egui_ctx.set_theme(egui::Theme::Light);
        Self {
            inbox,
            content: Content::Welcome,
            file_name: String::new(),
            error: None,
            notices: Vec::new(),
            zoom: 1.0,
            loading: false,
            picker: None,
        }
    }

    pub fn with_picker(mut self, picker: impl Fn(Inbox) + 'static) -> Self {
        self.picker = Some(Box::new(picker));
        self
    }

    /// Mark that a file is being fetched (shows a spinner until it arrives).
    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn open_bytes(&mut self, name: &str, bytes: Vec<u8>) {
        match load(name, bytes) {
            Ok((content, notices)) => {
                self.content = content;
                self.file_name = name.to_string();
                self.error = None;
                self.notices = notices;
            }
            Err(err) => self.error = Some(format!("{name}: {err}")),
        }
    }

    fn drain_inbox(&mut self, ctx: &egui::Context) {
        if let Some(font) = self.inbox.font.lock().unwrap().take() {
            install_cjk_font(ctx, font);
        }
        let files: Vec<_> = self.inbox.files.lock().unwrap().drain(..).collect();
        for file in files {
            self.loading = false;
            match file {
                Ok(file) => self.open_bytes(&file.name, file.bytes),
                Err(err) => self.error = Some(err),
            }
        }
        let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        for file in dropped {
            let name = file
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.read_dropped(name, file);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_dropped(&mut self, name: String, file: egui::DroppedFileHandle) {
        match file.bytes() {
            Ok(bytes) => self.open_bytes(&name, bytes),
            Err(err) => self.error = Some(format!("{name}: {err}")),
        }
    }

    /// Browsers only read files asynchronously: deliver through the inbox.
    #[cfg(target_arch = "wasm32")]
    fn read_dropped(&mut self, name: String, file: egui::DroppedFileHandle) {
        let inbox = self.inbox.clone();
        self.loading = true;
        wasm_bindgen_futures::spawn_local(async move {
            let result = file
                .bytes_async()
                .await
                .map(|bytes| IncomingFile {
                    name: name.clone(),
                    bytes,
                })
                .map_err(|err| format!("{name}: {err}"));
            inbox.push_file(result);
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("rust-office viewer");
            ui.separator();
            if let Some(picker) = &self.picker {
                if ui.button("Open file…").clicked() {
                    picker(self.inbox.clone());
                }
            }
            ui.menu_button("Samples", |ui| {
                if ui.button("Writer document").clicked() {
                    self.content = sample_writer();
                    self.file_name = "sample (Writer)".into();
                    self.error = None;
                    self.notices.clear();
                    ui.close();
                }
                if ui.button("Calc workbook").clicked() {
                    self.content = Content::Calc(Box::new(sample_workbook()));
                    self.file_name = "sample (Calc)".into();
                    self.error = None;
                    self.notices.clear();
                    ui.close();
                }
                if ui.button("Impress presentation").clicked() {
                    self.content = impress_content(Presentation::demo());
                    self.file_name = "sample (Impress)".into();
                    self.error = None;
                    self.notices.clear();
                    ui.close();
                }
            });
            ui.separator();
            ui.label("Zoom");
            ui.add(
                egui::Slider::new(&mut self.zoom, 0.5..=2.0)
                    .step_by(0.1)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            );
            if !self.file_name.is_empty() {
                ui.separator();
                ui.label(&self.file_name);
            }
            if self.loading {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.hyperlink_to("GitHub", "https://github.com/rsasaki0109/rust-office");
            });
        });
        if let Some(err) = &self.error {
            ui.colored_label(Color32::from_rgb(0xC0, 0x30, 0x30), format!("⚠ {err}"));
        }
        if !self.notices.is_empty() {
            egui::CollapsingHeader::new(format!(
                "Some content is not shown ({})",
                self.notices.len()
            ))
            .id_salt("viewer_notices")
            .show(ui, |ui| {
                for notice in &self.notices {
                    ui.weak(notice);
                }
            });
        }
    }
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_inbox(&ctx);

        egui::Panel::top("viewer_toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(4.0);
        });

        let zoom = self.zoom;
        let has_picker = self.picker.is_some();
        match &mut self.content {
            Content::Welcome => {
                egui::CentralPanel::default().show(ui, |ui| welcome(ui, has_picker));
            }
            Content::Writer { document, textures } => {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(CANVAS_BG))
                    .show(ui, |ui| writer_view(ui, document, textures, zoom));
            }
            Content::Calc(workbook) => calc_view(ui, workbook, zoom),
            Content::Impress {
                presentation,
                main,
                thumbs,
            } => impress_view(ui, presentation, main, thumbs),
        }
        drop_overlay(&ctx);
    }
}

/// Dim the page and show a hint while a file is dragged over the window.
fn drop_overlay(ctx: &egui::Context) {
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    if !hovering {
        return;
    }
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("viewer_drop_overlay"),
    ));
    painter.rect_filled(screen, 0.0, Color32::from_black_alpha(150));
    let target = screen.shrink(32.0);
    painter.rect_stroke(
        target,
        16.0,
        Stroke::new(3.0, Color32::WHITE),
        StrokeKind::Inside,
    );
    painter.text(
        target.center() - Vec2::new(0.0, 20.0),
        Align2::CENTER_CENTER,
        "Drop to open",
        FontId::proportional(32.0),
        Color32::WHITE,
    );
    painter.text(
        target.center() + Vec2::new(0.0, 20.0),
        Align2::CENTER_CENTER,
        ".docx .odt · .xlsx .ods .csv · .pptx",
        FontId::proportional(20.0),
        Color32::from_gray(220),
    );
}

fn welcome(ui: &mut egui::Ui, has_picker: bool) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.2);
        ui.heading("rust-office viewer");
        ui.add_space(8.0);
        ui.label("View Writer, Calc and Impress documents in your browser.");
        ui.label("Files are opened locally and never uploaded.");
        ui.add_space(12.0);
        ui.label(
            egui::RichText::new("Drag and drop a file anywhere on this page")
                .size(18.0)
                .strong(),
        );
        if has_picker {
            ui.label("or use “Open file…” in the toolbar.");
        }
        ui.label("Or try one of the Samples from the toolbar.");
        ui.add_space(12.0);
        ui.weak("Supported: .docx .odt .roffice.json · .xlsx .xlsm .xls .ods .csv · .pptx");
    });
}

// ---------------------------------------------------------------- loading

/// Decode a file; the list holds notes about content that is not shown.
fn load(name: &str, bytes: Vec<u8>) -> Result<(Content, Vec<String>), String> {
    let content = match load_content(name, bytes)? {
        Loaded::Plain(content) => (content, Vec::new()),
        Loaded::WithNotices(content, notices) => (content, notices),
    };
    Ok(content)
}

enum Loaded {
    Plain(Content),
    WithNotices(Content, Vec<String>),
}

fn load_content(name: &str, bytes: Vec<u8>) -> Result<Loaded, String> {
    let lower = name.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    let writer = |format: &dyn DocumentFormat, bytes: &[u8]| {
        format
            .load_from_reader(&mut std::io::Cursor::new(bytes))
            .map(|document| Content::Writer {
                document: Box::new(document),
                textures: HashMap::new(),
            })
            .map_err(|e| e.to_string())
    };
    let content = match ext {
        "docx" => writer(&office_format::DocxFormat, &bytes),
        "odt" => writer(&office_format::OdtFormat, &bytes),
        "json" => writer(&office_format::JsonFormat, &bytes),
        "xlsx" | "xlsm" | "xls" | "ods" => office_calc::load_xlsx_bytes(bytes)
            .map(|wb| Content::Calc(Box::new(wb)))
            .map_err(|e| e.to_string()),
        "csv" | "tsv" => {
            let text =
                String::from_utf8(bytes).map_err(|_| "CSV is not valid UTF-8".to_string())?;
            office_calc::load_csv_str(&text)
                .map(|wb| Content::Calc(Box::new(wb)))
                .map_err(|e| e.to_string())
        }
        "pptx" => {
            // The editor's lossless importer first; when it refuses content it
            // cannot round-trip, fall back to the best-effort viewing reader.
            return match office_impress::load_pptx_bytes(&bytes) {
                Ok(presentation) => Ok(Loaded::Plain(impress_content(presentation))),
                Err(_) => office_impress::load_pptx_bytes_for_viewing(&bytes)
                    .map(|viewed| {
                        Loaded::WithNotices(impress_content(viewed.presentation), viewed.warnings)
                    })
                    .map_err(|e| e.to_string()),
            };
        }
        _ => Err(format!("unsupported file type .{ext}")),
    };
    content.map(Loaded::Plain)
}

fn impress_content(mut presentation: Presentation) -> Content {
    if presentation.slides.is_empty() {
        presentation.slides.push(office_impress::Slide::blank());
    }
    presentation.active = presentation.active.min(presentation.slides.len() - 1);
    let thumbs = (0..presentation.slides.len())
        .map(|_| SlideTextures::default())
        .collect();
    Content::Impress {
        presentation: Box::new(presentation),
        main: SlideTextures::default(),
        thumbs,
    }
}

/// Add a CJK fallback font (fetched at runtime on the web) after the defaults.
pub fn install_cjk_font(ctx: &egui::Context, bytes: Vec<u8>) {
    let mut fonts = egui::FontDefinitions::default();
    let name = "cjk_fallback".to_owned();
    fonts
        .font_data
        .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push(name.clone());
    }
    ctx.set_fonts(fonts);
}

// ---------------------------------------------------------------- Writer

fn writer_view(
    ui: &mut egui::Ui,
    document: &Document,
    textures: &mut HashMap<String, egui::TextureHandle>,
    zoom: f32,
) {
    let margin = 24.0;
    ScrollArea::both()
        .auto_shrink([false, false])
        .id_salt("viewer_doc_scroll")
        .show(ui, |ui| {
            let probe = layout_document(ui, document, Pos2::ZERO, zoom);
            let canvas = document_canvas_size(&probe);
            let desired = Vec2::new(
                (canvas.x + margin * 2.0).max(ui.available_width()),
                canvas.y + margin * 2.0,
            );
            let (response, _painter) = ui.allocate_painter(desired, Sense::hover());
            let origin = Pos2::new(
                response.rect.left() + ((response.rect.width() - canvas.x) * 0.5).max(margin),
                response.rect.top() + margin,
            );
            let layout = layout_document(ui, document, origin, zoom);
            ensure_image_textures(ui.ctx(), document, textures);
            let ids: HashMap<String, egui::TextureId> =
                textures.iter().map(|(k, v)| (k.clone(), v.id())).collect();
            let caret = DocPosition::zero();
            paint_document(
                ui,
                &layout,
                Selection::caret(caret),
                caret,
                false,
                EditFocus::Body,
                &ids,
            );
        });
}

// ---------------------------------------------------------------- Calc

fn calc_view(ui: &mut egui::Ui, workbook: &mut Workbook, zoom: f32) {
    egui::Panel::bottom("viewer_sheet_tabs").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for index in 0..workbook.sheets.len() {
                let selected = workbook.active == index;
                if ui
                    .selectable_label(selected, &workbook.sheets[index].name)
                    .clicked()
                {
                    workbook.active = index;
                }
            }
        });
    });

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(Color32::WHITE))
        .show(ui, |ui| {
            let sheet_index = workbook.active;
            let sheet = &workbook.sheets[sheet_index];
            // Show at least the used area plus a little slack.
            let (mut rows, mut cols) = (sheet.rows, sheet.cols);
            for (addr, _) in sheet.occupied() {
                rows = rows.max(addr.row + 1);
                cols = cols.max(addr.col + 1);
            }
            let col_x: Vec<f32> = std::iter::once(0.0)
                .chain((0..cols).scan(0.0, |x, c| {
                    *x += sheet.column_width(c) as f32 * zoom;
                    Some(*x)
                }))
                .collect();
            let row_y: Vec<f32> = std::iter::once(0.0)
                .chain((0..rows).scan(0.0, |y, r| {
                    *y += sheet.row_height(r) as f32 * zoom;
                    Some(*y)
                }))
                .collect();
            let head_w = HEADER_W * zoom;
            let head_h = HEADER_H * zoom;
            let total = Vec2::new(
                head_w + col_x.last().copied().unwrap_or(0.0),
                head_h + row_y.last().copied().unwrap_or(0.0),
            );
            let font = FontId::proportional(13.0 * zoom);
            let header_font = FontId::proportional(12.0 * zoom);

            ScrollArea::both()
                .auto_shrink([false, false])
                .id_salt(("viewer_calc_scroll", sheet_index))
                .show_viewport(ui, |ui, viewport| {
                    let (rect, _) = ui.allocate_exact_size(total, Sense::hover());
                    let painter = ui.painter_at(ui.clip_rect());
                    let origin = rect.min;
                    let body = origin + Vec2::new(head_w, head_h);

                    let visible = |edges: &[f32], lo: f32, hi: f32| {
                        let first = edges.partition_point(|&e| e < lo).saturating_sub(1);
                        let last = edges.partition_point(|&e| e <= hi).min(edges.len() - 1);
                        first..last
                    };
                    let vis_cols = visible(&col_x, viewport.min.x - head_w, viewport.max.x);
                    let vis_rows = visible(&row_y, viewport.min.y - head_h, viewport.max.y);

                    // Cells.
                    for r in vis_rows.clone() {
                        for c in vis_cols.clone() {
                            let cell = Rect::from_min_max(
                                body + Vec2::new(col_x[c], row_y[r]),
                                body + Vec2::new(col_x[c + 1], row_y[r + 1]),
                            );
                            painter.rect_stroke(
                                cell,
                                0.0,
                                Stroke::new(1.0, GRID_LINE),
                                StrokeKind::Inside,
                            );
                            let addr = CellAddr::new(c as u32, r as u32);
                            if sheet.get(addr).is_none() {
                                continue;
                            }
                            let text = workbook.display(sheet_index, addr);
                            if text.is_empty() {
                                continue;
                            }
                            let format = sheet.format(addr);
                            let numeric = matches!(
                                workbook.evaluate(sheet_index, addr),
                                office_calc::Value::Number(_)
                            );
                            let mut job = egui::text::LayoutJob::single_section(
                                text,
                                egui::TextFormat {
                                    font_id: font.clone(),
                                    color: Color32::from_gray(20),
                                    italics: format.italic,
                                    ..Default::default()
                                },
                            );
                            job.wrap.max_width = f32::INFINITY;
                            let galley = ui.fonts_mut(|f| f.layout_job(job));
                            let pad = 4.0 * zoom;
                            let y = cell.center().y - galley.size().y * 0.5;
                            let x = if numeric {
                                cell.right() - pad - galley.size().x
                            } else {
                                cell.left() + pad
                            };
                            let clip = painter.with_clip_rect(cell.intersect(painter.clip_rect()));
                            clip.galley(Pos2::new(x, y), galley.clone(), Color32::BLACK);
                            if format.bold {
                                clip.galley(Pos2::new(x + 0.6, y), galley, Color32::BLACK);
                            }
                        }
                    }

                    // Sticky headers drawn at the viewport edge.
                    let top = ui.clip_rect().top();
                    let left = ui.clip_rect().left();
                    for c in vis_cols.clone() {
                        let cell = Rect::from_min_max(
                            Pos2::new(body.x + col_x[c], top),
                            Pos2::new(body.x + col_x[c + 1], top + head_h),
                        );
                        header_cell(&painter, cell, &col_to_letters(c as u32), &header_font);
                    }
                    for r in vis_rows.clone() {
                        let cell = Rect::from_min_max(
                            Pos2::new(left, body.y + row_y[r]),
                            Pos2::new(left + head_w, body.y + row_y[r + 1]),
                        );
                        header_cell(&painter, cell, &(r + 1).to_string(), &header_font);
                    }
                    header_cell(
                        &painter,
                        Rect::from_min_size(Pos2::new(left, top), Vec2::new(head_w, head_h)),
                        "",
                        &header_font,
                    );
                });
        });
}

fn header_cell(painter: &egui::Painter, rect: Rect, text: &str, font: &FontId) {
    painter.rect_filled(rect, 0.0, HEADER_BG);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, GRID_LINE), StrokeKind::Inside);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        font.clone(),
        Color32::from_gray(80),
    );
}

// ---------------------------------------------------------------- Impress

fn impress_view(
    ui: &mut egui::Ui,
    presentation: &mut Presentation,
    main: &mut SlideTextures,
    thumbs: &mut [SlideTextures],
) {
    let count = presentation.slides.len();
    let (prev, next) = ui.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowLeft)
                || i.key_pressed(egui::Key::ArrowUp)
                || i.key_pressed(egui::Key::PageUp),
            i.key_pressed(egui::Key::ArrowRight)
                || i.key_pressed(egui::Key::ArrowDown)
                || i.key_pressed(egui::Key::PageDown)
                || i.key_pressed(egui::Key::Space),
        )
    });
    if prev && presentation.active > 0 {
        presentation.active -= 1;
    }
    if next && presentation.active + 1 < count {
        presentation.active += 1;
    }
    let aspect = SLIDE_HEIGHT_PT / SLIDE_WIDTH_PT;

    egui::Panel::left("viewer_slide_list")
        .resizable(true)
        .default_size(200.0)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, thumb) in thumbs.iter_mut().enumerate() {
                        let width = ui.available_width() - 8.0;
                        ui.label(format!("{}", index + 1));
                        let (rect, response) = ui
                            .allocate_exact_size(Vec2::new(width, width * aspect), Sense::click());
                        if ui.is_rect_visible(rect) {
                            let _ = thumb.paint(
                                ui,
                                rect,
                                &presentation.slides[index],
                                &presentation.theme,
                            );
                            let stroke = if index == presentation.active {
                                Stroke::new(3.0, Color32::from_rgb(0x1A, 0x73, 0xE8))
                            } else {
                                Stroke::new(1.0, GRID_LINE)
                            };
                            ui.painter()
                                .rect_stroke(rect, 2.0, stroke, StrokeKind::Outside);
                        }
                        if response.clicked() {
                            presentation.active = index;
                        }
                        ui.add_space(6.0);
                    }
                });
        });

    egui::Panel::bottom("viewer_slide_nav").show(ui, |ui| {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(presentation.active > 0, egui::Button::new("◀ Prev"))
                .clicked()
            {
                presentation.active -= 1;
            }
            ui.label(format!("Slide {} / {}", presentation.active + 1, count));
            if ui
                .add_enabled(presentation.active + 1 < count, egui::Button::new("Next ▶"))
                .clicked()
            {
                presentation.active += 1;
            }
        });
        let notes = &presentation.slides[presentation.active].notes;
        if !notes.trim().is_empty() {
            ui.separator();
            ui.weak("Speaker notes");
            ui.label(notes);
        }
    });

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(CANVAS_BG))
        .show(ui, |ui| {
            let avail = ui.available_rect_before_wrap().shrink(24.0);
            let width = avail.width().min(avail.height() / aspect).max(10.0);
            let rect = Rect::from_center_size(avail.center(), Vec2::new(width, width * aspect));
            ui.painter().rect_filled(
                rect.translate(Vec2::new(0.0, 3.0)),
                0.0,
                Color32::from_black_alpha(40),
            );
            if let Err(err) = main.paint(
                ui,
                rect,
                &presentation.slides[presentation.active],
                &presentation.theme,
            ) {
                ui.colored_label(Color32::RED, err);
            }
        });
}

// ---------------------------------------------------------------- samples

fn styled_paragraph(text: &str, named: NamedParagraphStyle) -> Paragraph {
    let mut paragraph = Paragraph::from_text(text);
    apply_named_paragraph_defaults(&mut paragraph.style, named);
    paragraph.style.named = named;
    let style = named.builtin_text();
    for run in &mut paragraph.runs {
        run.style = style.clone();
    }
    paragraph
}

fn sample_writer() -> Content {
    let mut document = Document::new();
    document.title = "rust-office sample".into();
    let bold = TextStyle {
        bold: true,
        ..TextStyle::default()
    };
    let mut intro = Paragraph::from_text("rust-office is a native office suite written in ");
    intro.runs.push(Run::new("Rust", bold.clone()));
    intro.runs.push(Run::plain(
        ". This page renders documents with the same layout engine as the desktop Writer, compiled to WebAssembly.",
    ));
    let mut bullets = Vec::new();
    for text in [
        "Writer — DOCX / ODT documents",
        "Calc — XLSX / ODS / CSV workbooks",
        "Impress — PPTX presentations",
    ] {
        let mut p = Paragraph::from_text(text);
        p.style.list = Some(office_core::ListStyle::bullet());
        bullets.push(Block::Paragraph(p));
    }
    let mut table = Table::new(3, 3);
    let cells = [
        ["App", "Format", "Status"],
        ["Writer", ".docx .odt", "MVP"],
        ["Calc", ".xlsx .csv", "MVP"],
    ];
    for (r, row) in cells.iter().enumerate() {
        for (c, text) in row.iter().enumerate() {
            let mut p = Paragraph::from_text(*text);
            if r == 0 {
                p.runs[0].style = bold.clone();
            }
            table.rows[r].cells[c].paragraphs = vec![p];
        }
    }
    let mut blocks = vec![
        Block::Paragraph(styled_paragraph(
            "rust-office viewer",
            NamedParagraphStyle::Heading1,
        )),
        Block::Paragraph(intro),
        Block::Paragraph(styled_paragraph(
            "What it opens",
            NamedParagraphStyle::Heading2,
        )),
    ];
    blocks.extend(bullets);
    blocks.push(Block::Paragraph(styled_paragraph(
        "Feature matrix",
        NamedParagraphStyle::Heading2,
    )));
    blocks.push(Block::Table(table));
    blocks.push(Block::Paragraph(Paragraph::from_text(
        "日本語のテキストも表示できます(フォント読み込み後)。",
    )));
    blocks.push(Block::Paragraph(Paragraph::from_text(
        "Open your own file with “Open file…” or drag and drop it onto the page. Nothing leaves your browser.",
    )));
    document.sections[0].blocks = blocks;
    Content::Writer {
        document: Box::new(document),
        textures: HashMap::new(),
    }
}

fn sample_workbook() -> Workbook {
    let mut workbook = Workbook::new();
    workbook.sheets[0].name = "Sales".into();
    let rows: [[&str; 4]; 6] = [
        ["Region", "Q1", "Q2", "Total"],
        ["North", "120", "135", "=SUM(B2:C2)"],
        ["South", "98", "110", "=SUM(B3:C3)"],
        ["East", "143", "151", "=SUM(B4:C4)"],
        ["West", "87", "102", "=SUM(B5:C5)"],
        ["Total", "=SUM(B2:B5)", "=SUM(C2:C5)", "=SUM(D2:D5)"],
    ];
    for (r, row) in rows.iter().enumerate() {
        for (c, raw) in row.iter().enumerate() {
            workbook.set_cell(CellAddr::new(c as u32, r as u32), *raw);
        }
    }
    let header = office_calc::CellRange {
        start: CellAddr::new(0, 0),
        end: CellAddr::new(3, 0),
    };
    let _ = workbook.format_range(header, office_calc::FormatChange::Bold(true));
    workbook.add_sheet("Summary");
    workbook.set_cell(CellAddr::new(0, 0), "Average per region");
    workbook.set_cell(CellAddr::new(1, 0), "=AVERAGE(Sales!D2:D5)");
    workbook.set_cell(CellAddr::new(0, 1), "Best quarter total");
    workbook.set_cell(CellAddr::new(1, 1), "=MAX(Sales!B6:C6)");
    workbook.active = 0;
    workbook
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_build() {
        assert!(matches!(sample_writer(), Content::Writer { .. }));
        let wb = sample_workbook();
        assert_eq!(wb.display(0, CellAddr::new(3, 5)), "946");
        assert!(matches!(
            impress_content(Presentation::demo()),
            Content::Impress { .. }
        ));
    }

    #[test]
    fn rejects_unknown_extension() {
        assert!(load("notes.txt", Vec::new()).is_err());
    }

    #[test]
    fn loads_csv_bytes() {
        let (content, _) = load("data.csv", b"a,b\n1,2\n".to_vec()).unwrap();
        assert!(matches!(content, Content::Calc(_)));
    }
}
