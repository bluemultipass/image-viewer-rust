//! The full-window viewer for images, animations and videos.

use crate::app::{Animation, bold, color_image, file_menu, play_badge};
use crate::decode::{self, Pixels};
use crate::scan::{Entry, Kind};
use crate::video::{GetProc, Player};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Rect, Sense, Stroke, TextureHandle, TextureOptions, Vec2,
    pos2, vec2,
};
use eframe::glow::{self, HasContext};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

const FULL: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
type Loaded = (usize, u32, Result<Pixels, String>);

enum Slot {
    /// The size being loaded, and an older version to show until then.
    Loading(u32, Option<TextureHandle>),
    Ready(u32, TextureHandle),
    Failed(u32, String),
}

struct Video {
    player: Player,
    target: Option<Target>,
}

struct Target {
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    id: egui::TextureId,
    size: (i32, i32),
}

pub struct Viewer {
    entries: Arc<Vec<Entry>>,
    index: usize,
    images: HashMap<usize, Slot>,
    loads: (Sender<Loaded>, Receiver<Loaded>),
    animation: Option<Animation>,
    video: Option<Result<Video, String>>,
    /// Holding an arrow key skips quickly, so loading waits for a moment of rest.
    arrived: f64,
    active: f64,
}

impl Viewer {
    pub fn new(entries: Arc<Vec<Entry>>, index: usize) -> Self {
        Self {
            entries,
            index,
            images: HashMap::new(),
            loads: channel(),
            animation: None,
            video: None,
            arrived: f64::NEG_INFINITY,
            active: f64::NEG_INFINITY,
        }
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn close(mut self, gl: Option<&glow::Context>) {
        self.stop_video(gl);
    }

    fn stop_video(&mut self, gl: Option<&glow::Context>) {
        if let Some(Ok(v)) = self.video.take()
            && let (Some(t), Some(gl)) = (v.target, gl)
        {
            // SAFETY: made with this context. egui owns the texture and frees it at exit; until
            // then it is shrunk to nothing.
            unsafe {
                gl.delete_framebuffer(t.fbo);
                gl.bind_texture(glow::TEXTURE_2D, Some(t.texture));
                allocate(gl, 1, 1);
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
        }
    }

    fn step(&mut self, by: isize, now: f64, gl: Option<&glow::Context>) {
        let n = self.entries.len() as isize;
        if n > 1 {
            self.index = (self.index as isize + by).rem_euclid(n) as usize;
            self.animation = None;
            self.stop_video(gl);
            self.arrived = now;
        }
    }

    fn want_image(&mut self, ctx: &egui::Context, i: usize, max: u32) {
        if self.entries[i].kind == Kind::Video {
            return;
        }
        let old = match self.images.get(&i) {
            Some(Slot::Loading(m, _) | Slot::Ready(m, _) | Slot::Failed(m, _)) if *m == max => {
                return;
            }
            Some(Slot::Ready(_, t) | Slot::Loading(_, Some(t))) => Some(t.clone()),
            _ => None,
        };
        self.images.insert(i, Slot::Loading(max, old));
        let (tx, ctx, path) = (self.loads.0.clone(), ctx.clone(), self.entries[i].path.clone());
        thread::spawn(move || {
            let r = std::panic::catch_unwind(|| decode::load(&path, max))
                .unwrap_or_else(|_| Err("damaged file".into()));
            let _ = tx.send((i, max, r));
            ctx.request_repaint();
        });
    }

    fn load(&mut self, ctx: &egui::Context, now: f64, screen: Vec2) {
        while let Ok((i, max, r)) = self.loads.1.try_recv() {
            if matches!(self.images.get(&i), Some(Slot::Loading(m, _)) if *m == max) {
                let s = match r {
                    Ok(p) => Slot::Ready(
                        max,
                        ctx.load_texture("full", color_image(&p), TextureOptions::LINEAR),
                    ),
                    Err(e) => Slot::Failed(max, e),
                };
                self.images.insert(i, s);
            }
        }
        let rest = 0.12 - (now - self.arrived);
        if rest > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(rest));
            return;
        }
        // Sharp at the window's size. Rounding up avoids reloading during a resize.
        let limit = ctx.input(|i| i.max_texture_side) as u32;
        let px = (screen.max_elem() * ctx.pixels_per_point()) as u32;
        let max = (px.div_ceil(512) * 512).min(limit);
        let n = self.entries.len();
        let near = [self.index, (self.index + 1) % n, (self.index + n - 1) % n];
        self.images.retain(|i, _| near.contains(i));
        self.want_image(ctx, self.index, max);
        // The neighbours wait their turn, so the image on screen gets the whole machine.
        if !matches!(self.images.get(&self.index), Some(Slot::Loading(..))) {
            self.want_image(ctx, near[1], max);
            self.want_image(ctx, near[2], max);
        }
    }

    /// Draws the viewer. Returns false when it should close.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        gl: Option<(&Arc<glow::Context>, &GetProc)>,
        still: Option<TextureHandle>,
        muted: &mut bool,
        volume: &mut f32,
    ) -> bool {
        let ctx = ui.ctx().clone();
        let screen = ui.max_rect();
        let now = ctx.input(|i| i.time);
        let raw_gl = gl.map(|g| &**g.0);
        let menu_open = egui::Popup::is_any_open(&ctx);

        let (esc, left, right, space, mute, full) = ctx.input(|i| {
            let k = |k| i.key_pressed(k);
            (
                k(Key::Escape),
                k(Key::ArrowLeft),
                k(Key::ArrowRight),
                k(Key::Space),
                k(Key::M),
                k(Key::F) || k(Key::F11),
            )
        });
        if full {
            let on = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!on));
        }
        if esc && !menu_open {
            if ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            return false;
        }
        if left {
            self.step(-1, now, raw_gl);
        }
        if right {
            self.step(1, now, raw_gl);
        }
        if ctx.input(|i| i.pointer.is_moving() || i.pointer.any_down()) {
            self.active = now;
        }

        ui.painter().rect_filled(screen, 0, Color32::BLACK);
        let back = ui.interact(screen, ui.scope_id().with("viewer"), Sense::click());
        self.load(&ctx, now, screen.size());
        let entry = self.entries[self.index].clone();
        back.context_menu(|ui| file_menu(ui, &entry));

        if entry.kind == Kind::Video {
            if self.video.is_none() && now - self.arrived >= 0.12 {
                self.video = Some(match gl {
                    Some((gl, proc)) => {
                        let c = ctx.clone();
                        Player::new(
                            &entry.path,
                            *muted,
                            *volume,
                            software_drawing(gl),
                            proc,
                            move || c.request_repaint(),
                        )
                            .map(|player| Video { player, target: None })
                    }
                    None => Err("Video needs OpenGL".into()),
                });
            }
            self.draw_video(ui, frame, raw_gl, screen, still.as_ref());
        } else {
            self.draw_image(ui, &entry, screen, still.as_ref());
        }

        // Everything below sits on top of the picture.
        let mut open = true;
        let mut turn = 0;
        if self.entries.len() > 1 {
            for (by, x) in [(-1, screen.min.x + 32.0), (1, screen.max.x - 32.0)] {
                let r = Rect::from_center_size(pos2(x, screen.center().y), vec2(56.0, 96.0));
                let hit = ui
                    .interact(r, ui.scope_id().with(("arrow", by)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let c = if hit.hovered() { Color32::WHITE } else { Color32::from_white_alpha(170) };
                let (m, d) = (r.center(), by as f32 * 9.0);
                let line = [m + vec2(-d, -18.0), m + vec2(d, 0.0), m + vec2(-d, 18.0)];
                for (w, c) in [(8.0, Color32::from_black_alpha(110)), (4.0, c)] {
                    ui.painter().line(line.to_vec(), Stroke::new(w, c));
                }
                if hit.clicked() {
                    turn = by;
                }
            }
        }
        let r = Rect::from_center_size(screen.right_top() + vec2(-32.0, 32.0), Vec2::splat(40.0));
        let hit = ui
            .interact(r, ui.scope_id().with("close"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        for (w, c) in [(7.0, Color32::from_black_alpha(110)), (3.0, Color32::WHITE)] {
            let (a, s) = (r.shrink(12.0), Stroke::new(w, c));
            ui.painter().line_segment([a.left_top(), a.right_bottom()], s);
            ui.painter().line_segment([a.right_top(), a.left_bottom()], s);
        }
        if hit.clicked() {
            open = false;
        }
        let count = format!("{} / {}   {}", self.index + 1, self.entries.len(), entry.name);
        outlined(ui.painter(), screen.left_top() + vec2(20.0, 20.0), &count);

        if let Some(Ok(v)) = &self.video {
            let p = &v.player;
            if space || (back.clicked() && !menu_open) {
                p.set_paused(!p.paused());
            }
            if mute {
                *muted = !*muted;
                p.set_muted(*muted);
            }
            let shown = p.paused() || now - self.active < 2.5;
            if shown {
                controls(ui, p, screen, muted, volume);
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if turn != 0 {
            self.step(turn, now, raw_gl);
            ctx.request_repaint();
        }
        open
    }

    fn draw_image(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        screen: Rect,
        still: Option<&TextureHandle>,
    ) {
        let ctx = ui.ctx().clone();
        let slot = self.images.get(&self.index);
        if matches!(slot, Some(Slot::Ready(..))) && decode::may_animate(&entry.path) {
            let max = ctx.input(|i| i.max_texture_side).min(4096) as u32;
            self.animation.get_or_insert_with(|| Animation::new(&ctx, &entry.path, max));
        }
        let ppp = ctx.pixels_per_point();
        let slot = self.images.get(&self.index);
        let sharp = match slot {
            Some(Slot::Ready(_, t) | Slot::Loading(_, Some(t))) => Some(t),
            _ => None,
        };
        let sharp = self.animation.as_mut().and_then(|a| a.frame(&ctx)).or(sharp);
        if let Some(t) = sharp {
            let size = t.resolution_vec2() / ppp;
            let s = (screen.size() / size).min_elem().min(1.0);
            let r = Rect::from_center_size(screen.center(), size * s);
            ui.painter().image(t.id(), r, FULL, Color32::WHITE);
        } else if let Some(Slot::Failed(_, e)) = slot {
            let t = format!("Can't show {}: {e}", entry.name);
            let f = FontId::proportional(16.0);
            ui.painter().text(screen.center(), Align2::CENTER_CENTER, t, f, Color32::WHITE);
        } else if let Some(t) = still {
            // The thumbnail stands in until the real image is ready.
            let size = t.resolution_vec2();
            // A thumbnail below full size means the original was small, and is shown as it is.
            let s = if size.max_elem() >= 256.0 {
                (screen.size() / size).min_elem()
            } else {
                1.0 / ppp
            };
            let r = Rect::from_center_size(screen.center(), size * s);
            ui.painter().image(t.id(), r, FULL, Color32::WHITE);
        }
    }

    fn draw_video(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        gl: Option<&glow::Context>,
        screen: Rect,
        still: Option<&TextureHandle>,
    ) {
        let p = ui.painter();
        let message = |t: &str| {
            let f = FontId::proportional(16.0);
            p.text(screen.center(), Align2::CENTER_CENTER, t, f, Color32::WHITE);
        };
        let v = match (&mut self.video, gl) {
            (Some(Ok(v)), Some(gl)) => Some((v, gl)),
            (Some(Err(e)), _) => return message(e),
            _ => None,
        };
        if let Some((v, gl)) = v {
            let fresh = v.player.poll();
            if v.player.failed {
                return message("This video can't be played");
            }
            // The target fills the window, and mpv centres the picture in it.
            let ppp = ui.ctx().pixels_per_point();
            let room = screen.size() * ppp;
            let size = ((room.x as i32).max(1), (room.y as i32).max(1));
            let resized = v.target.as_ref().is_some_and(|t| t.size != size);
            if fresh || resized {
                if v.target.as_ref().is_none_or(|t| t.size != size) {
                    prepare(&mut v.target, frame, gl, size);
                }
                if let Some(t) = &v.target {
                    // mpv expects these to be off, and egui turns on what it needs itself.
                    // SAFETY: plain calls on the current context.
                    unsafe {
                        for state in [glow::BLEND, glow::SCISSOR_TEST, glow::CULL_FACE, glow::DEPTH_TEST]
                        {
                            gl.disable(state);
                        }
                    }
                    v.player.draw(t.fbo.0.get(), size.0, size.1);
                }
            }
            if let Some(t) = &v.target {
                p.image(t.id, screen, FULL, Color32::WHITE);
                return;
            }
        }
        if let Some(t) = still {
            let s = (screen.size() / t.resolution_vec2()).min_elem().min(1.0);
            let r = Rect::from_center_size(screen.center(), t.resolution_vec2() * s);
            p.image(t.id(), r, FULL, Color32::WHITE);
        }
        play_badge(p, screen.center());
    }
}

/// True when there is no graphics card, and the CPU does the drawing.
fn software_drawing(gl: &glow::Context) -> bool {
    // SAFETY: a plain query on the current context.
    let name = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
    ["llvmpipe", "softpipe", "swrast"].iter().any(|s| name.contains(s))
}

/// Allocates the bound texture.
unsafe fn allocate(gl: &glow::Context, w: i32, h: i32) {
    // SAFETY: no pixel data is passed, so nothing is read.
    unsafe {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
    }
}

/// Creates or resizes the texture that mpv draws into.
fn prepare(
    target: &mut Option<Target>,
    frame: &mut eframe::Frame,
    gl: &glow::Context,
    size: (i32, i32),
) {
    // SAFETY: called on the UI thread, where eframe has made this context current.
    unsafe {
        if target.is_none() {
            let (Ok(texture), Ok(fbo)) = (gl.create_texture(), gl.create_framebuffer()) else {
                return;
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            allocate(gl, size.0, size.1);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let id = frame.register_native_glow_texture(texture);
            *target = Some(Target { fbo, texture, id, size });
        } else if let Some(t) = target {
            gl.bind_texture(glow::TEXTURE_2D, Some(t.texture));
            allocate(gl, size.0, size.1);
            t.size = size;
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

fn outlined(p: &egui::Painter, at: egui::Pos2, text: &str) {
    let f = FontId::proportional(15.0);
    p.text(at + vec2(1.0, 1.0), Align2::LEFT_TOP, text, f.clone(), Color32::from_black_alpha(200));
    p.text(at, Align2::LEFT_TOP, text, f, Color32::WHITE);
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn controls(ui: &mut egui::Ui, p: &Player, screen: Rect, muted: &mut bool, volume: &mut f32) {
    let width = (screen.width() - 160.0).clamp(300.0, 900.0);
    let bar = Rect::from_center_size(pos2(screen.center().x, screen.max.y - 44.0), vec2(width, 48.0));
    ui.painter().rect_filled(bar, 8, Color32::from_black_alpha(190));
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bar.shrink2(vec2(14.0, 6.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // Swallows clicks between the controls, so they don't pause the video.
    ui.interact(bar, ui.scope_id().with("bar"), Sense::click());
    let v = &mut ui.style_mut().visuals;
    v.override_text_color = Some(Color32::WHITE);
    v.widgets.inactive.bg_fill = Color32::from_white_alpha(70);
    v.selection.bg_fill = Color32::from_rgb(0x3b, 0x82, 0xf6);
    v.slider_trailing_fill = true;

    let (r, hit) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let c = r.center();
    if p.paused() {
        let t = vec![c + vec2(-6.0, -9.0), c + vec2(9.0, 0.0), c + vec2(-6.0, 9.0)];
        ui.painter().add(egui::Shape::convex_polygon(t, Color32::WHITE, Stroke::NONE));
    } else {
        for x in [-5.0, 5.0] {
            let b = Rect::from_center_size(c + vec2(x, 0.0), vec2(5.0, 18.0));
            ui.painter().rect_filled(b, 1, Color32::WHITE);
        }
    }
    if hit.on_hover_text("Play or pause (Space)").clicked() {
        p.set_paused(!p.paused());
    }

    let (mut at, length) = (p.position(), p.duration());
    let time = |ui: &mut egui::Ui, t: f64| ui.label(egui::RichText::new(clock(t)).font(bold(13.0)));
    time(&mut ui, at);
    ui.spacing_mut().slider_width = (ui.available_width() - 230.0).max(60.0);
    let seek = ui.add(egui::Slider::new(&mut at, 0.0..=length.max(0.1)).show_value(false));
    if seek.changed() {
        p.seek(at);
    }
    time(&mut ui, length);

    let text = if *muted { "Unmute" } else { "Mute" };
    let b = egui::Button::new(text).fill(Color32::from_white_alpha(30)).min_size(vec2(64.0, 28.0));
    if ui.add(b).on_hover_text("M").clicked() {
        *muted = !*muted;
        p.set_muted(*muted);
    }
    ui.spacing_mut().slider_width = 70.0;
    if ui.add(egui::Slider::new(volume, 0.0..=100.0).show_value(false)).changed() {
        p.set_volume(*volume);
        *muted = *volume <= 0.0;
        p.set_muted(*muted);
    }
}
