//! Video through libmpv, loaded when it is first needed. If it is missing, only video stops
//! working. The parts of the API used here are the same in libmpv 1 and 2.

use crate::decode::{Pixels, fit};
use crate::mp4;
use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

type Handle = *mut c_void;

#[repr(C)]
struct Event {
    id: c_int,
    error: c_int,
    userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct Param {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct GlInit {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ctx: *mut c_void,
    /// Only read by libmpv 1.
    extra_exts: *const c_char,
}

#[repr(C)]
struct GlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

const P_API_TYPE: c_int = 1;
const P_GL_INIT: c_int = 2;
const P_GL_FBO: c_int = 3;
const P_FLIP_Y: c_int = 4;
const P_BLOCK_FOR_TARGET_TIME: c_int = 12;
const P_SW_SIZE: c_int = 17;
const P_SW_FORMAT: c_int = 18;
const P_SW_STRIDE: c_int = 19;
const P_SW_POINTER: c_int = 20;

const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const UPDATE_FRAME: u64 = 1;

macro_rules! api {
    ($($name:ident: fn($($t:ty),*) $(-> $r:ty)?;)*) => {
        struct Api { $($name: unsafe extern "C" fn($($t),*) $(-> $r)?,)* _lib: Library }
        impl Api {
            fn load() -> Result<Self, String> {
                let mut last = String::new();
                for name in ["libmpv.so.1", "libmpv.so.2"] {
                    // SAFETY: libmpv has no unusual load-time side effects, and each type below
                    // matches the declaration in mpv/client.h or mpv/render.h.
                    unsafe {
                        match Library::new(name) {
                            Ok(lib) => return Ok(Self {
                                $($name: *lib
                                    .get(concat!("mpv_", stringify!($name), "\0").as_bytes())
                                    .map_err(|e| e.to_string())?,)*
                                _lib: lib,
                            }),
                            Err(e) => last = e.to_string(),
                        }
                    }
                }
                Err(last)
            }
        }
    };
}

api! {
    create: fn() -> Handle;
    initialize: fn(Handle) -> c_int;
    terminate_destroy: fn(Handle);
    set_option_string: fn(Handle, *const c_char, *const c_char) -> c_int;
    set_property_string: fn(Handle, *const c_char, *const c_char) -> c_int;
    get_property: fn(Handle, *const c_char, c_int, *mut c_void) -> c_int;
    command: fn(Handle, *mut *const c_char) -> c_int;
    wait_event: fn(Handle, f64) -> *mut Event;
    render_context_create: fn(*mut Handle, Handle, *mut Param) -> c_int;
    render_context_set_update_callback:
        fn(Handle, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void);
    render_context_update: fn(Handle) -> u64;
    render_context_render: fn(Handle, *mut Param) -> c_int;
    render_context_free: fn(Handle);
}

static API: LazyLock<Result<Api, String>> = LazyLock::new(Api::load);

fn api() -> Result<&'static Api, String> {
    API.as_ref().map_err(|e| format!("Video needs libmpv, which could not be loaded: {e}"))
}

fn param<T>(kind: c_int, data: *const T) -> Param {
    Param { kind, data: data as *mut c_void }
}

const END: Param = Param { kind: 0, data: null_mut() };

struct Mpv {
    api: &'static Api,
    h: Handle,
    render: Handle,
}

impl Mpv {
    fn new(options: &[(&CStr, &CStr)]) -> Result<Self, String> {
        let api = api()?;
        // SAFETY: plain calls on a handle that this struct owns.
        unsafe {
            let h = (api.create)();
            if h.is_null() {
                return Err("Could not start mpv".into());
            }
            let m = Self { api, h, render: null_mut() };
            let common = [
                (c"vo", c"libmpv"),
                (c"config", c"no"),
                (c"load-scripts", c"no"),
                (c"ytdl", c"no"),
                (c"osc", c"no"),
                (c"terminal", c"no"),
                (c"input-default-bindings", c"no"),
                (c"keep-open", c"yes"),
                // Shrinks to fit, but never enlarges.
                (c"video-unscaled", c"downscale-big"),
            ];
            for (k, v) in common.iter().chain(options) {
                (api.set_option_string)(h, k.as_ptr(), v.as_ptr());
            }
            if (api.initialize)(h) < 0 {
                return Err("Could not start mpv".into());
            }
            Ok(m)
        }
    }

    fn command(&self, args: &[&CStr]) -> bool {
        let mut v: Vec<_> = args.iter().map(|a| a.as_ptr()).chain([null()]).collect();
        // SAFETY: a null-terminated array of valid strings, which mpv copies.
        unsafe { (self.api.command)(self.h, v.as_mut_ptr()) >= 0 }
    }

    fn open(&self, path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        // An absolute path can't be mistaken for an option or a URL.
        CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|p| path.is_absolute() && self.command(&[c"loadfile", &p]))
    }

    fn set(&self, name: &CStr, value: &str) {
        if let Ok(v) = CString::new(value) {
            // SAFETY: both strings are valid for the call.
            unsafe { (self.api.set_property_string)(self.h, name.as_ptr(), v.as_ptr()) };
        }
    }

    fn number(&self, name: &CStr) -> Option<f64> {
        let mut v = 0f64;
        // SAFETY: FORMAT_DOUBLE writes one f64.
        let r = unsafe {
            (self.api.get_property)(self.h, name.as_ptr(), FORMAT_DOUBLE, (&raw mut v).cast())
        };
        (r >= 0).then_some(v)
    }

    fn flag(&self, name: &CStr) -> bool {
        let mut v: c_int = 0;
        // SAFETY: FORMAT_FLAG writes one int.
        let r = unsafe {
            (self.api.get_property)(self.h, name.as_ptr(), FORMAT_FLAG, (&raw mut v).cast())
        };
        r >= 0 && v != 0
    }

    fn event(&self, wait: f64) -> (c_int, c_int) {
        // SAFETY: mpv returns a valid event that lives until the next call. For END_FILE, the
        // data starts with two ints, reason and error, in both versions.
        unsafe {
            let e = &*(self.api.wait_event)(self.h, wait);
            let failed = e.id == EVENT_END_FILE && !e.data.is_null() && *e.data.cast::<c_int>() == 4;
            (e.id, failed as c_int)
        }
    }

    fn create_render(&mut self, params: &mut [Param]) -> Result<(), String> {
        // SAFETY: params ends with END and its pointers outlive the call.
        let r =
            unsafe { (self.api.render_context_create)(&mut self.render, self.h, params.as_mut_ptr()) };
        if r < 0 { Err(format!("Could not start video drawing ({r})")) } else { Ok(()) }
    }

    fn frame_ready(&self) -> bool {
        // SAFETY: the render context exists for as long as self.
        unsafe { (self.api.render_context_update)(self.render) & UPDATE_FRAME != 0 }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: each is freed once, and the render context goes first as mpv requires.
        unsafe {
            if !self.render.is_null() {
                (self.api.render_context_free)(self.render);
            }
            (self.api.terminate_destroy)(self.h);
        }
    }
}

/// Takes still frames, one video after another.
pub struct Grabber(Mpv);

impl Grabber {
    pub fn new() -> Result<Self, String> {
        let mut m = Mpv::new(&[
            (c"pause", c"yes"),
            (c"start", c"10%"),
            (c"aid", c"no"),
            (c"sid", c"no"),
            (c"hwdec", c"no"),
            (c"hr-seek", c"no"),
            (c"cache", c"no"),
            // mpv's software drawing can't turn a picture, and stops the whole process if asked to.
            (c"video-rotate", c"no"),
            (c"vd-lavc-threads", c"1"),
            (c"vd-lavc-skiploopfilter", c"all"),
        ])?;
        m.create_render(&mut [param(P_API_TYPE, c"sw".as_ptr()), END])?;
        Ok(Self(m))
    }

    /// One frame from a little way into the video.
    pub fn still(&self, path: &Path, max: u32) -> Option<Pixels> {
        while self.0.event(0.0).0 != EVENT_NONE {}
        if !self.0.open(path) {
            return None;
        }
        let p = self.wait(max, Duration::from_secs(8))?;
        let p = self.avoid_blank(p, max);
        let turn = mp4::rotation(path);
        if turn == 0 {
            return Some(p);
        }
        let i = image::RgbaImage::from_raw(p.width as u32, p.height as u32, p.rgba)?;
        Some(match turn {
            90 => image::imageops::rotate90(&i).into(),
            180 => image::imageops::rotate180(&i).into(),
            _ => image::imageops::rotate270(&i).into(),
        })
    }

    /// Many videos fade in from black, so looks further in when there is nothing to see.
    fn avoid_blank(&self, first: Pixels, max: u32) -> Pixels {
        for how in [c"absolute-percent+keyframes", c"absolute-percent+exact"] {
            if !is_blank(&first) {
                break;
            }
            while self.0.event(0.0).0 != EVENT_NONE {}
            if !self.0.command(&[c"seek", c"40", how]) {
                break;
            }
            if let Some(p) = self.wait(max, Duration::from_secs(3))
                && !is_blank(&p)
            {
                return p;
            }
        }
        first
    }

    fn wait(&self, max: u32, limit: Duration) -> Option<Pixels> {
        let m = &self.0;
        let end = Instant::now() + limit;
        let (mut started, mut drawn) = (false, None);
        while Instant::now() < end {
            match m.event(0.002) {
                (EVENT_PLAYBACK_RESTART, _) => started = true,
                (EVENT_END_FILE, 1) | (EVENT_SHUTDOWN, _) => return None,
                _ => {}
            }
            // mpv stops until its frame is drawn, and gives up after 0.2 s. Asking it anything
            // else first, even the video's size, would wait for that.
            if m.frame_ready() {
                drawn = self.draw(max);
            }
            if started && let Some(square) = drawn.take() {
                return self.crop(square, max);
            }
        }
        None
    }

    /// Draws the frame in the middle of a square.
    fn draw(&self, max: u32) -> Option<Vec<u8>> {
        let size = [max as c_int; 2];
        let stride = max as usize * 4;
        let mut rgba = vec![0u8; stride * max as usize];
        let block: c_int = 0;
        let mut params = [
            param(P_BLOCK_FOR_TARGET_TIME, &block),
            param(P_SW_SIZE, size.as_ptr()),
            param(P_SW_FORMAT, c"rgb0".as_ptr()),
            param(P_SW_STRIDE, &stride),
            param(P_SW_POINTER, rgba.as_mut_ptr()),
            END,
        ];
        // SAFETY: the buffer holds `max` rows of `stride` bytes.
        let r = unsafe { (self.0.api.render_context_render)(self.0.render, params.as_mut_ptr()) };
        (r >= 0).then_some(rgba)
    }

    /// Cuts off the bars around the picture.
    fn crop(&self, square: Vec<u8>, max: u32) -> Option<Pixels> {
        let (w, h) = (self.0.number(c"dwidth")? as u32, self.0.number(c"dheight")? as u32);
        if w == 0 || h == 0 {
            return None;
        }
        let (w, h) = fit(w, h, max);
        let mut img = image::RgbaImage::from_raw(max, max, square)?;
        let mut img = image::imageops::crop(&mut img, (max - w) / 2, (max - h) / 2, w, h).to_image();
        img.pixels_mut().for_each(|p| p[3] = 255);
        Some(img.into())
    }
}

/// True when nearly every pixel has about the same brightness, such as a black frame.
fn is_blank(p: &Pixels) -> bool {
    let mut count = [0usize; 256];
    for c in p.rgba.chunks_exact(4) {
        count[(c[0] as usize + 2 * c[1] as usize + c[2] as usize) / 4] += 1;
    }
    let total = p.width * p.height;
    count.windows(16).any(|w| w.iter().sum::<usize>() * 100 >= total * 99)
}

pub type GetProc = std::sync::Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

unsafe extern "C" fn get_proc(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: ctx is the &GetProc passed in Player::new, alive during that call.
    unsafe { (*ctx.cast::<GetProc>())(CStr::from_ptr(name)) as *mut c_void }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    // SAFETY: ctx is the boxed closure owned by the Player.
    unsafe { (*ctx.cast::<Box<dyn Fn() + Send + Sync>>())() }
}

/// Plays one video, drawing into an OpenGL framebuffer. Must be created, drawn and dropped
/// with the same OpenGL context current.
pub struct Player {
    // Dropped before `_wake`, which mpv may call until then.
    m: Mpv,
    _wake: Box<Box<dyn Fn() + Send + Sync>>,
    pub failed: bool,
}

impl Player {
    pub fn new(
        path: &Path,
        muted: bool,
        volume: f32,
        simple: bool,
        get_proc_address: &GetProc,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let mut m = Mpv::new(&[
            (c"loop-file", c"inf"),
            // Decodes on the graphics card when it can, and falls back to the CPU.
            (c"hwdec", c"auto-copy-safe"),
            // With the software graphics in Ubuntu 24.04, mpv's normal drawing often leaves the
            // picture black, in mpv itself too. The simple kind works, and is quicker there.
            (c"gpu-dumb-mode", if simple { c"yes" } else { c"auto" }),
        ])?;
        let init = GlInit {
            get_proc_address: get_proc,
            ctx: get_proc_address as *const GetProc as *mut c_void,
            extra_exts: null(),
        };
        m.create_render(&mut [
            param(P_API_TYPE, c"opengl".as_ptr()),
            param(P_GL_INIT, &init),
            END,
        ])?;
        let wake: Box<Box<dyn Fn() + Send + Sync>> = Box::new(Box::new(wake));
        // SAFETY: the inner box has a stable address and outlives the render context.
        unsafe {
            (m.api.render_context_set_update_callback)(
                m.render,
                Some(on_update),
                (&raw const *wake) as *mut c_void,
            );
        }
        let p = Self { m, _wake: wake, failed: false };
        p.set_muted(muted);
        p.set_volume(volume);
        if !p.m.open(path) {
            return Err("Could not open the video".into());
        }
        Ok(p)
    }

    /// Handles pending events. Returns true when there is a new frame to draw.
    pub fn poll(&mut self) -> bool {
        loop {
            match self.m.event(0.0) {
                (EVENT_NONE, _) => break,
                (_, 1) => self.failed = true,
                _ => {}
            }
        }
        self.m.frame_ready()
    }

    /// Draw a new frame before asking anything else of the player, which would wait for it.
    pub fn draw(&self, fbo: u32, w: i32, h: i32) {
        let target = GlFbo { fbo: fbo as c_int, w, h, internal_format: 0 };
        let (flip, block): (c_int, c_int) = (0, 0);
        let mut params = [
            param(P_GL_FBO, &target),
            param(P_FLIP_Y, &flip),
            param(P_BLOCK_FOR_TARGET_TIME, &block),
            END,
        ];
        // SAFETY: the caller has the right context current, and the pointers are live.
        unsafe { (self.m.api.render_context_render)(self.m.render, params.as_mut_ptr()) };
    }

    pub fn position(&self) -> f64 {
        self.m.number(c"time-pos").unwrap_or(0.0)
    }

    pub fn duration(&self) -> f64 {
        self.m.number(c"duration").unwrap_or(0.0)
    }

    pub fn paused(&self) -> bool {
        self.m.flag(c"pause")
    }

    pub fn set_paused(&self, p: bool) {
        self.m.set(c"pause", if p { "yes" } else { "no" });
    }

    pub fn seek(&self, to: f64) {
        self.m.set(c"time-pos", &format!("{to:.3}"));
    }

    pub fn set_muted(&self, m: bool) {
        self.m.set(c"mute", if m { "yes" } else { "no" });
    }

    pub fn set_volume(&self, v: f32) {
        self.m.set(c"volume", &format!("{v:.0}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_frames_are_noticed() {
        let mut p = Pixels { width: 100, height: 100, rgba: vec![8; 40_000] };
        assert!(is_blank(&p));
        p.rgba[..4_000].fill(200);
        assert!(!is_blank(&p));
    }

    /// Prints the time and size for each video in $VIDS.
    #[test]
    #[ignore]
    fn probe() {
        let g = Grabber::new().unwrap();
        let mut v: Vec<_> = std::fs::read_dir(std::env::var("VIDS").unwrap())
            .unwrap()
            .flatten()
            .map(|f| f.path())
            .collect();
        v.sort();
        for p in v {
            let t = Instant::now();
            let s = g.still(&p, 256).map(|s| (s.width, s.height, is_blank(&s)));
            println!("{:?} {} ms {s:?}", p.file_name().unwrap(), t.elapsed().as_millis());
        }
    }
}
