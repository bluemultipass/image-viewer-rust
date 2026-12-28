//! The main window: folder sidebar, path bar and gallery.

use crate::decode::{self, Pixels};
use crate::scan::{self, Entry, Folder, Kind, label};
use crate::thumbs::Thumbs;
use crate::video::GetProc;
use crate::viewer::Viewer;
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontFamily, FontId, Key, Rect, RichText,
    Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use eframe::glow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
const GRAY_100: Color32 = rgb(0xf3f4f6);
const GRAY_200: Color32 = rgb(0xe5e7eb);
const GRAY_300: Color32 = rgb(0xd1d5db);
const GRAY_700: Color32 = rgb(0x374151);
const GRAY_800: Color32 = rgb(0x1f2937);
const BLUE_500: Color32 = rgb(0x3b82f6);
const BLUE_600: Color32 = rgb(0x2563eb);
const BLUE_700: Color32 = rgb(0x1d4ed8);
const RED_600: Color32 = rgb(0xdc2626);

const IMAGE: f32 = 256.0;
const PAD: f32 = 9.0;
const NAME_H: f32 = 36.0;
const BUTTON_H: f32 = 36.0;
const CARD: Vec2 =
    vec2(IMAGE + 2.0 * PAD, PAD + IMAGE + 8.0 + NAME_H + 8.0 + BUTTON_H + PAD);
const GAP: f32 = 16.0;
/// Thumbnails kept in memory. At 256 px they take up to 256 KB each.
const KEEP: usize = 600;

enum Thumb {
    Ready(TextureHandle),
    Failed,
}

pub fn color_image(p: &Pixels) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([p.width, p.height], &p.rgba)
}

/// An animation decoded a few frames ahead by its own thread, which stops when this is dropped.
pub struct Animation {
    frames: Receiver<(Pixels, Duration)>,
    texture: Option<TextureHandle>,
    next: Instant,
}

impl Animation {
    pub fn new(ctx: &egui::Context, path: &Path, max: u32) -> Self {
        let (tx, frames) = sync_channel(2);
        let (path, ctx) = (path.to_owned(), ctx.clone());
        thread::spawn(move || {
            decode::animate(&path, max, |p, d| {
                let ok = tx.send((p, d)).is_ok();
                ctx.request_repaint();
                ok
            });
        });
        Self { frames, texture: None, next: Instant::now() }
    }

    /// The current frame, or None if there is none yet or the file isn't animated.
    pub fn frame(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        let now = Instant::now();
        if now >= self.next
            && let Ok((p, delay)) = self.frames.try_recv()
        {
            let img = color_image(&p);
            match &mut self.texture {
                Some(t) => t.set(img, TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("anim", img, TextureOptions::LINEAR)),
            }
            // Keeps time without trying to catch up after a stall.
            self.next = (self.next + delay).max(now);
        }
        if self.texture.is_some() {
            ctx.request_repaint_after(self.next.saturating_duration_since(now));
        }
        self.texture.as_ref()
    }
}

struct Paths {
    folder_file: PathBuf,
    cache: PathBuf,
}

impl Paths {
    fn new() -> Self {
        let home = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
        let base = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("image-viewer-rust")
        };
        Self {
            folder_file: base("XDG_CONFIG_HOME", ".config").join("folder"),
            cache: base("XDG_CACHE_HOME", ".cache").join("thumbnails"),
        }
    }
}

type Scanned = (u64, Result<Folder, String>);

pub struct App {
    paths: Paths,
    input: String,
    recursive: bool,
    show_nav: bool,
    folder: Folder,
    entries: Arc<Vec<Entry>>,
    generation: u64,
    loading: bool,
    error: Option<String>,
    scans: (Sender<Scanned>, Receiver<Scanned>),
    thumbs: Thumbs,
    textures: HashMap<usize, Thumb>,
    animations: HashMap<usize, Animation>,
    thumb_px: u32,
    scroll_to: Option<f32>,
    viewer: Option<Viewer>,
    muted: bool,
    volume: f32,
    /// The result of the last press of Clear cache.
    cleared: Option<(Instant, String)>,
    gl: Option<Arc<glow::Context>>,
    get_proc: Option<GetProc>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, arg: Option<PathBuf>, cache: bool) -> Self {
        style(&cc.egui_ctx);
        let paths = Paths::new();
        let ctx = cc.egui_ctx.clone();
        let mut app = Self {
            thumbs: Thumbs::new(cache.then(|| paths.cache.clone()), move || ctx.request_repaint()),
            paths,
            input: String::new(),
            recursive: false,
            show_nav: true,
            folder: Folder::default(),
            entries: Arc::default(),
            generation: 0,
            loading: false,
            error: None,
            scans: channel(),
            textures: HashMap::new(),
            animations: HashMap::new(),
            thumb_px: 256,
            scroll_to: None,
            viewer: None,
            muted: true,
            volume: 100.0,
            cleared: None,
            gl: cc.gl.clone(),
            get_proc: cc.get_proc_address.clone(),
        };
        let saved = || std::fs::read_to_string(&app.paths.folder_file).ok().map(PathBuf::from);
        let start = arg.and_then(|a| std::path::absolute(a).ok()).or_else(saved);
        if let Some(p) = start {
            app.open(&cc.egui_ctx, &p);
        }
        app
    }

    fn open(&mut self, ctx: &egui::Context, path: &Path) {
        self.input = path.display().to_string();
        self.generation += 1;
        self.loading = true;
        self.error = None;
        let (tx, ctx, path) = (self.scans.0.clone(), ctx.clone(), path.to_owned());
        let (generation, recursive) = (self.generation, self.recursive);
        thread::spawn(move || {
            let _ = tx.send((generation, scan::scan(&path, recursive)));
            ctx.request_repaint();
        });
    }

    fn open_input(&mut self, ctx: &egui::Context) {
        let text = self.input.trim();
        if text.is_empty() {
            self.error = Some("Please enter a folder path.".into());
            return;
        }
        let path = match (text.strip_prefix('~'), std::env::home_dir()) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                home.join(rest.trim_start_matches('/'))
            }
            _ => PathBuf::from(text),
        };
        self.open(ctx, &path);
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok((generation, result)) = self.scans.1.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.loading = false;
            self.textures.clear();
            self.animations.clear();
            self.scroll_to = Some(0.0);
            match result {
                Ok(mut folder) => {
                    self.entries = Arc::new(std::mem::take(&mut folder.entries));
                    if let Some(dir) = self.paths.folder_file.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(
                        &self.paths.folder_file,
                        folder.path.to_string_lossy().as_bytes(),
                    );
                    self.folder = folder;
                }
                Err(e) => {
                    self.error = Some(e);
                    self.entries = Arc::default();
                    self.folder = Folder::default();
                }
            }
            self.thumbs.set_folder(self.generation, self.entries.clone(), self.thumb_px);
        }
        // Uploads are spread over frames so that a burst of results never stalls scrolling.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(4) {
            let Some(d) = self.thumbs.finished() else { return };
            if d.generation == self.generation {
                let t = d.pixels.map_or(Thumb::Failed, |p| {
                    Thumb::Ready(ctx.load_texture("thumb", color_image(&p), TextureOptions::LINEAR))
                });
                self.textures.insert(d.index, t);
            }
        }
        ctx.request_repaint();
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let link = |ui: &mut egui::Ui, p: &Path, bullet: bool, go: &mut Option<PathBuf>| {
            ui.horizontal(|ui| {
                if bullet {
                    ui.add_space(6.0);
                    let (r, _) = ui.allocate_exact_size(vec2(6.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 2.5, GRAY_800);
                }
                let l = egui::Link::new(RichText::new(label(p)).color(BLUE_600));
                let r = ui
                    .with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        ui.add(l)
                    })
                    .inner;
                if r.on_hover_text(p.display().to_string()).clicked() {
                    *go = Some(p.to_owned());
                }
            });
        };
        let head = |ui: &mut egui::Ui, t: &str, size: f32| {
            ui.add(egui::Label::new(RichText::new(t).font(bold(size)).color(Color32::BLACK)));
        };
        if self.thumbs.has_cache() {
            egui::Panel::bottom("cache")
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().inner_margin(egui::Margin { top: 12, ..Default::default() }))
                .show(ui, |ui| self.cache_button(ui));
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.folder.path.as_os_str().is_empty() {
                return;
            }
            head(ui, "Folder Navigation", 17.0);
            ui.add_space(10.0);
            if let Some(p) = &self.folder.parent {
                head(ui, "Parent Folder:", 15.0);
                link(ui, p, false, &mut go);
                ui.add_space(10.0);
            }
            head(ui, "Current Folder:", 15.0);
            ui.add(
                egui::Label::new(
                    RichText::new(label(&self.folder.path)).font(bold(15.0)).color(GRAY_800),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            for p in &self.folder.children {
                link(ui, p, true, &mut go);
            }
            if !self.folder.siblings.is_empty() {
                ui.add_space(10.0);
                head(ui, "Sibling Folders:", 15.0);
                for p in &self.folder.siblings {
                    link(ui, p, true, &mut go);
                }
            }
        });
        if let Some(p) = go {
            self.open(ui.ctx(), &p);
        }
    }

    fn cache_button(&mut self, ui: &mut egui::Ui) {
        const SHOWN: Duration = Duration::from_secs(4);
        if let Some((at, text)) = &self.cleared {
            if at.elapsed() < SHOWN {
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(GRAY_700)).wrap());
                ui.ctx().request_repaint_after(SHOWN - at.elapsed());
            } else {
                self.cleared = None;
            }
        }
        let clicked = ui
            .vertical_centered_justified(|ui| button(ui, "Clear cache", GRAY_300, GRAY_800))
            .inner
            .on_hover_text("Delete all saved thumbnails. Your files are not touched.")
            .clicked();
        if clicked {
            let text = match self.thumbs.clear_cache() {
                Ok(()) => "Cache cleared".to_owned(),
                Err(e) => format!("Could not clear the cache: {e}"),
            };
            self.cleared = Some((Instant::now(), text));
            ui.ctx().request_repaint();
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Local Image Viewer").font(bold(24.0)).color(BLUE_700));
        });
        ui.add_space(12.0);
        // Centred using the width measured on the previous frame.
        let id = ui.scope_id().with("bar-width");
        let last: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(780.0);
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - last) / 2.0).max(0.0));
            let r = ui
                .scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let width = (ui.available_width() - 410.0).clamp(120.0, 384.0);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.input)
                            .hint_text("Enter absolute folder path")
                            .margin(vec2(8.0, 9.0))
                            .desired_width(width),
                    );
                    let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if button(ui, "Load Folder", BLUE_600, Color32::WHITE).clicked() || entered {
                        self.open_input(ui.ctx());
                    }
                    if ui.checkbox(&mut self.recursive, "Include subfolders").changed()
                        && !self.input.trim().is_empty()
                    {
                        self.open_input(ui.ctx());
                    }
                    let t = if self.show_nav { "Hide Folders" } else { "Show Folders" };
                    if button(ui, t, GRAY_300, GRAY_800).clicked() {
                        self.show_nav = !self.show_nav;
                    }
                })
                .response
                .rect
                .width();
            if (r - last).abs() > 0.5 {
                ui.data_mut(|d| d.insert_temp(id, r));
                ui.ctx().request_repaint();
            }
        });
        ui.add_space(12.0);
    }

    fn gallery(&mut self, ui: &mut egui::Ui) {
        if self.entries.is_empty() {
            if !self.loading && self.error.is_none() && !self.folder.path.as_os_str().is_empty() {
                ui.vertical_centered(|ui| ui.label("No images or videos in this folder."));
            }
            return;
        }
        let page = ui.available_height() - 40.0;
        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt("gallery");
        if let Some(y) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(y);
        }
        let keys = !ui.ctx().egui_wants_keyboard_input() && self.viewer.is_none();
        let mut clicked = None;
        let out = area.show_viewport(ui, |ui, view| {
            let width = ui.available_width();
            let cols = (((width + GAP) / (CARD.x + GAP)) as usize).max(1);
            let rows = self.entries.len().div_ceil(cols);
            let row_h = CARD.y + GAP;
            ui.set_height(rows as f32 * row_h);
            let origin = ui.max_rect().min;
            let first = (view.min.y / row_h).max(0.0) as usize;
            let last = ((view.max.y / row_h).ceil().max(0.0) as usize).min(rows);
            for row in first..last {
                let range = row * cols..((row + 1) * cols).min(self.entries.len());
                let used = range.len() as f32 * (CARD.x + GAP) - GAP;
                let left = origin.x + ((width - used) / 2.0).max(0.0);
                for (col, i) in range.enumerate() {
                    let min = pos2(
                        left + col as f32 * (CARD.x + GAP),
                        origin.y + row as f32 * row_h,
                    );
                    if self.card(ui, i, Rect::from_min_size(min, CARD)) {
                        clicked = Some(i);
                    }
                }
            }
            self.schedule(first * cols..(last * cols).min(self.entries.len()), cols);
        });
        if keys {
            let y = out.state.clamped_offset().y;
            let end = (out.content_size.y - out.inner_rect.height()).max(0.0);
            self.scroll_to = ui.input(|i| {
                if i.key_pressed(Key::Home) {
                    Some(0.0)
                } else if i.key_pressed(Key::End) {
                    Some(end)
                } else if i.key_pressed(Key::PageDown) || i.key_pressed(Key::Space) {
                    Some((y + page).min(end))
                } else if i.key_pressed(Key::PageUp) {
                    Some((y - page).max(0.0))
                } else {
                    None
                }
            });
            if self.scroll_to.is_some() {
                ui.ctx().request_repaint();
            }
        }
        if let Some(i) = clicked {
            self.viewer = Some(Viewer::new(self.entries.clone(), i));
        }
    }

    /// Asks for the visible thumbnails, then two screens either side, and forgets far ones.
    fn schedule(&mut self, visible: std::ops::Range<usize>, cols: usize) {
        let ahead = visible.len().max(cols) * 2;
        let after = visible.end..(visible.end + ahead).min(self.entries.len());
        let before = visible.start.saturating_sub(ahead)..visible.start;
        let wanted = visible
            .clone()
            .chain(after)
            .chain(before.rev())
            .filter(|i| !self.textures.contains_key(i))
            .collect();
        self.thumbs.want(wanted);
        self.animations.retain(|i, _| visible.contains(i));
        if self.textures.len() > KEEP {
            let mid = (visible.start + visible.end) / 2;
            let mut far: Vec<usize> = self.textures.keys().copied().collect();
            far.sort_by_key(|i| i.abs_diff(mid));
            for i in far.into_iter().skip(KEEP.max(5 * ahead / 2) * 3 / 4) {
                self.textures.remove(&i);
            }
        }
    }

    fn card(&mut self, ui: &mut egui::Ui, i: usize, rect: Rect) -> bool {
        let e = &self.entries[i];
        let id = ui.scope_id().with(("card", i));
        let p = ui.painter();
        let shadow = egui::Shadow { offset: [0, 3], blur: 7, spread: 0, color: Color32::from_black_alpha(35) };
        p.add(shadow.as_shape(rect, 4));
        p.rect(rect, 4, Color32::WHITE, Stroke::new(1.0, GRAY_200), StrokeKind::Inside);

        let area = Rect::from_min_size(rect.min + vec2(PAD, PAD), Vec2::splat(IMAGE));
        let thumb = self.textures.get(&i);
        if e.kind != Kind::Video && decode::may_animate(&e.path) && thumb.is_some() {
            self.animations
                .entry(i)
                .or_insert_with(|| Animation::new(ui.ctx(), &e.path, self.thumb_px));
        }
        let moving = self.animations.get_mut(&i).and_then(|a| a.frame(ui.ctx()));
        let texture = moving.or(match thumb {
            Some(Thumb::Ready(t)) => Some(t),
            _ => None,
        });
        if let Some(t) = texture {
            // Thumbnails are in screen pixels. Small images are not enlarged.
            let size = t.resolution_vec2() / (self.thumb_px as f32 / IMAGE);
            let r = Rect::from_center_size(area.center(), size * (IMAGE / size.max_elem()).min(1.0));
            p.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else if matches!(thumb, Some(Thumb::Failed)) {
            let t = if e.kind == Kind::Video { "No preview" } else { "Can't read this image" };
            p.text(area.center(), Align2::CENTER_CENTER, t, FontId::proportional(14.0), GRAY_700);
        } else {
            p.rect_filled(area, 4, GRAY_100);
        }
        if e.kind == Kind::Video && !matches!(thumb, Some(Thumb::Failed)) {
            play_badge(p, area.center());
        }

        let name = {
            let mut job = egui::text::LayoutJob::simple(
                e.name.clone(),
                FontId::proportional(14.0),
                GRAY_700,
                IMAGE,
            );
            job.halign = egui::Align::Center;
            job.wrap.max_rows = 2;
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let name_rect =
            Rect::from_min_size(pos2(area.min.x, area.max.y + 8.0), vec2(IMAGE, NAME_H));
        let elided = name.elided;
        p.galley(name_rect.center_top(), name, GRAY_700);
        if elided {
            ui.interact(name_rect, id.with("name"), Sense::hover()).on_hover_text(&e.name);
        }

        let open = Rect::from_center_size(
            pos2(rect.center().x, rect.max.y - PAD - BUTTON_H / 2.0),
            vec2(72.0, BUTTON_H),
        );
        let r = ui.interact(open, id.with("open"), Sense::click());
        let fill = if r.hovered() { BLUE_600 } else { BLUE_500 };
        ui.painter().rect_filled(open, 8, fill);
        ui.painter().text(open.center(), Align2::CENTER_CENTER, "Open", bold(15.0), Color32::WHITE);
        if r.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Show in file manager")
            .clicked()
        {
            show_in_folder(&e.path);
        }

        let r = ui
            .interact(area, id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        r.context_menu(|ui| file_menu(ui, e));
        r.clicked()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let px = (IMAGE * ctx.pixels_per_point()).ceil() as u32;
        // Two sizes only, so that moving between monitors doesn't multiply the cache.
        let px = if px <= 256 { 256 } else { 512 };
        if px != self.thumb_px {
            self.thumb_px = px;
            self.textures.clear();
            self.animations.clear();
            self.thumbs.set_folder(self.generation, self.entries.clone(), px);
        }
        self.receive(&ctx);

        if let Some(v) = &mut self.viewer {
            let still = match self.textures.get(&v.index()) {
                Some(Thumb::Ready(t)) => Some(t.clone()),
                _ => None,
            };
            let gl = self.gl.as_ref().zip(self.get_proc.as_ref());
            if !v.show(ui, frame, gl, still, &mut self.muted, &mut self.volume) {
                self.viewer.take().unwrap().close(self.gl.as_deref());
            }
            return;
        }

        if self.show_nav {
            egui::Panel::left("nav")
                .exact_size(200.0)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(GRAY_200)
                        .inner_margin(16)
                        .stroke(Stroke::new(1.0, GRAY_300)),
                )
                .show(ui, |ui| self.sidebar(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(GRAY_100).inner_margin(16))
            .show(ui, |ui| {
                self.header(ui);
                if self.loading {
                    ui.vertical_centered(|ui| ui.label("Loading..."));
                }
                if let Some(e) = &self.error {
                    ui.vertical_centered(|ui| ui.label(RichText::new(e).color(RED_600)));
                }
                self.gallery(ui);
            });
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(v) = self.viewer.take() {
            v.close(gl);
        }
    }
}

fn button(ui: &mut egui::Ui, text: &str, fill: Color32, color: Color32) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).color(color))
        .fill(fill)
        .stroke(Stroke::NONE)
        .corner_radius(4)
        .min_size(vec2(0.0, 38.0));
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn play_badge(p: &egui::Painter, c: egui::Pos2) {
    p.circle_filled(c, 26.0, Color32::from_black_alpha(150));
    let tri = vec![c + vec2(-8.0, -12.0), c + vec2(13.0, 0.0), c + vec2(-8.0, 12.0)];
    p.add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
}

pub fn file_menu(ui: &mut egui::Ui, e: &Entry) {
    if e.kind != Kind::Video && ui.button("Copy image").clicked() {
        let (ctx, path) = (ui.ctx().clone(), e.path.clone());
        thread::spawn(move || {
            if let Ok(p) = decode::load(&path, 16384) {
                ctx.copy_image(color_image(&p));
                ctx.request_repaint();
            }
        });
        ui.close();
    }
    if ui.button("Copy file path").clicked() {
        ui.copy_text(e.path.display().to_string());
        ui.close();
    }
    if ui.button("Open in default app").clicked() {
        run(Command::new("xdg-open").arg(&e.path));
        ui.close();
    }
    if ui.button("Show in file manager").clicked() {
        show_in_folder(&e.path);
        ui.close();
    }
}

/// Starts a helper and collects it in the background, so it doesn't linger as a zombie.
fn run(cmd: &mut Command) {
    if let Ok(mut c) = cmd.spawn() {
        thread::spawn(move || c.wait());
    }
}

/// Opens the file manager with the file selected, or just its folder if that isn't supported.
fn show_in_folder(path: &Path) {
    let uri = file_uri(path);
    let path = path.to_owned();
    thread::spawn(move || {
        let ok = Command::new("dbus-send")
            .args(["--session", "--print-reply", "--reply-timeout=5000"])
            .args(["--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1"])
            .arg("org.freedesktop.FileManager1.ShowItems")
            .args([format!("array:string:{uri}"), "string:".into()])
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok && let Some(dir) = path.parent() {
            let _ = Command::new("xdg-open").arg(dir).status();
        }
    });
}

fn file_uri(path: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            // Also covers commas, which dbus-send would treat as separators.
            let _ = write!(s, "%{b:02X}");
        }
    }
    s
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn style(ctx: &egui::Context) {
    // Uses Ubuntu's own font when it is there, and the built-in one otherwise.
    let mut fonts = egui::FontDefinitions::default();
    let base = fonts.families[&FontFamily::Proportional].clone();
    let mut add = |family: FontFamily, weight: f32, files: &[&str]| {
        let mut list = base.clone();
        if let Some(data) = files.iter().find_map(|f| std::fs::read(f).ok()) {
            let name = format!("{family}");
            let mut data = egui::FontData::from_owned(data);
            // Ubuntu 24.04 has one adjustable file, which starts out very light.
            data.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
            fonts.font_data.insert(name.clone(), Arc::new(data));
            list.insert(0, name);
        }
        fonts.families.insert(family, list);
    };
    add(FontFamily::Proportional, 400.0, &[
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        "/usr/share/fonts/truetype/ubuntu/Ubuntu[wdth,wght].ttf",
    ]);
    add(FontFamily::Name("bold".into()), 700.0, &[
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
        "/usr/share/fonts/truetype/ubuntu/Ubuntu[wdth,wght].ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ]);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Light);
    // Closer to how far a browser moves per wheel click.
    ctx.options_mut(|o| o.input_options.line_scroll_speed = 60.0);
    ctx.global_style_mut(|s| {
        for (k, f) in &mut s.text_styles {
            if matches!(k, egui::TextStyle::Body | egui::TextStyle::Button) {
                f.size = 15.0;
            }
        }
        s.spacing.button_padding = vec2(10.0, 4.0);
        s.spacing.scroll = egui::style::ScrollStyle::solid();
        s.spacing.scroll.bar_width = 12.0;
        s.spacing.scroll.handle_min_length = 40.0;
        s.visuals.extreme_bg_color = Color32::WHITE;
        s.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, GRAY_300);
        s.visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn uris_are_escaped() {
        let u = super::file_uri(std::path::Path::new("/a b/ü,1.jpg"));
        assert_eq!(u, "file:///a%20b/%C3%BC%2C1.jpg");
    }
}
