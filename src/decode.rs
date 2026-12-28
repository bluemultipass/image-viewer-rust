//! Turning image files into pixels. The format is taken from the file's contents, not its
//! name, and every decoder is compiled in, so nothing depends on system image libraries.

use image::metadata::Orientation;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, RgbaImage, imageops};
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

#[derive(Clone)]
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl From<RgbaImage> for Pixels {
    fn from(i: RgbaImage) -> Self {
        Self { width: i.width() as usize, height: i.height() as usize, rgba: i.into_raw() }
    }
}

/// Largest size with the same shape that fits in `max` x `max`. Never enlarges.
pub fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    let s = (max as f64 / w.max(h).max(1) as f64).min(1.0);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

fn shrink(img: RgbaImage, max: u32) -> RgbaImage {
    let (w, h) = fit(img.width(), img.height(), max);
    if (w, h) == img.dimensions() { img } else { imageops::thumbnail(&img, w, h) }
}

pub fn load(path: &Path, max: u32) -> Result<Pixels, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    decode(&data, max).map(Into::into)
}

fn decode(data: &[u8], max: u32) -> Result<RgbaImage, String> {
    if is_avif(data) {
        return avif(data).map(|i| shrink(i, max));
    }
    match image::guess_format(data) {
        Ok(ImageFormat::WebP) => {
            if let Some(img) = webp(data, max) {
                return Ok(img);
            }
        }
        Ok(ImageFormat::Jpeg) => {
            if let Some(img) = jpeg(data, max) {
                return Ok(img);
            }
        }
        Ok(_) => {}
        Err(_) => return svg(data, max),
    }
    // Everything else, and unusual WebP/JPEG files that the fast paths turn down.
    let mut dec = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_decoder()
        .map_err(|e| e.to_string())?;
    let turn = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from(shrink(
        DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?.into_rgba8(),
        max,
    ));
    img.apply_orientation(turn);
    Ok(img.into_rgba8())
}

/// libwebp shrinks while it decodes, which saves memory and a separate resize.
fn webp(data: &[u8], max: u32) -> Option<RgbaImage> {
    use libwebp_sys::*;
    let turn = image::codecs::webp::WebPDecoder::new(Cursor::new(data))
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(Orientation::NoTransforms);
    // SAFETY: the config is initialised by libwebp, and it writes only to `buf`, whose
    // size and stride it is given.
    unsafe {
        let mut cfg: WebPDecoderConfig = std::mem::zeroed();
        if !WebPInitDecoderConfig(&mut cfg)
            || WebPGetFeatures(data.as_ptr(), data.len(), &mut cfg.input)
                != VP8StatusCode::VP8_STATUS_OK
            || cfg.input.has_animation != 0
        {
            return None;
        }
        let (sw, sh) = (cfg.input.width as u32, cfg.input.height as u32);
        let (w, h) = fit(sw, sh, max);
        if (w, h) != (sw, sh) {
            cfg.options.use_scaling = 1;
            cfg.options.scaled_width = w as i32;
            cfg.options.scaled_height = h as i32;
        }
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        cfg.output.colorspace = WEBP_CSP_MODE::MODE_RGBA;
        cfg.output.is_external_memory = 1;
        cfg.output.u.RGBA.rgba = buf.as_mut_ptr();
        cfg.output.u.RGBA.stride = w as i32 * 4;
        cfg.output.u.RGBA.size = buf.len();
        if WebPDecode(data.as_ptr(), data.len(), &mut cfg) != VP8StatusCode::VP8_STATUS_OK {
            return None;
        }
        let mut img = DynamicImage::from(RgbaImage::from_raw(w, h, buf)?);
        img.apply_orientation(turn);
        Some(img.into_rgba8())
    }
}

/// libjpeg can decode at 1/8, 1/4 or 1/2 size directly, which is much quicker for thumbnails.
fn jpeg(data: &[u8], max: u32) -> Option<RgbaImage> {
    let turn = image::codecs::jpeg::JpegDecoder::new(Cursor::new(data))
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(Orientation::NoTransforms);
    // mozjpeg reports broken files by unwinding.
    let img = std::panic::catch_unwind(|| {
        let mut d = mozjpeg::Decompress::new_mem(data).ok()?;
        let longest = d.width().max(d.height());
        let scale = [1u8, 2, 4].into_iter().find(|s| longest * *s as usize / 8 >= max as usize);
        d.scale(scale.unwrap_or(8));
        let mut d = d.rgba().ok()?;
        let (w, h) = (d.width() as u32, d.height() as u32);
        let px: Vec<[u8; 4]> = d.read_scanlines().ok()?;
        d.finish().ok()?;
        RgbaImage::from_raw(w, h, px.into_flattened())
    })
    .ok()??;
    let mut img = DynamicImage::from(shrink(img, max));
    img.apply_orientation(turn);
    Some(img.into_rgba8())
}

fn is_avif(d: &[u8]) -> bool {
    d.len() > 12 && &d[4..8] == b"ftyp" && {
        let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize;
        d[8..n.clamp(12, d.len())].chunks(4).any(|c| c == b"avif" || c == b"avis")
    }
}

fn avif(data: &[u8]) -> Result<RgbaImage, String> {
    use avif_decode::Image::*;
    let img = avif_decode::Decoder::from_avif(data)
        .and_then(|d| d.to_image())
        .map_err(|e| e.to_string())?;
    let hi = |v: u16| (v >> 8) as u8;
    let (w, h, px): (usize, usize, Vec<u8>) = match img {
        Rgb8(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [p.r, p.g, p.b, 255]).collect()),
        Rgba8(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [p.r, p.g, p.b, p.a]).collect()),
        Rgb16(i) => (
            i.width(),
            i.height(),
            i.pixels().flat_map(|p| [hi(p.r), hi(p.g), hi(p.b), 255]).collect(),
        ),
        Rgba16(i) => (
            i.width(),
            i.height(),
            i.pixels().flat_map(|p| [hi(p.r), hi(p.g), hi(p.b), hi(p.a)]).collect(),
        ),
        Gray8(i) => (
            i.width(),
            i.height(),
            i.pixels().flat_map(|p| { let v = p.value(); [v, v, v, 255] }).collect(),
        ),
        Gray16(i) => (
            i.width(),
            i.height(),
            i.pixels().flat_map(|p| { let v = hi(p.value()); [v, v, v, 255] }).collect(),
        ),
    };
    RgbaImage::from_raw(w as u32, h as u32, px).ok_or_else(|| "bad AVIF size".into())
}

fn svg(data: &[u8], max: u32) -> Result<RgbaImage, String> {
    use resvg::{tiny_skia, usvg};
    use std::sync::LazyLock;
    static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(|| {
        usvg::FontdbResolver::new(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            db
        })
    });
    let head = &data[..data.len().min(4096)];
    if !head.starts_with(&[0x1f, 0x8b]) && !head.windows(4).any(|w| w == b"<svg") {
        return Err("not a supported image".into());
    }
    let fonts = usvg::Resolvers { font: &*FONTS, ..Default::default() };
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &fonts).map_err(|e| e.to_string())?;
    let size = tree.size();
    // Vector art can be enlarged without blurring.
    let s = max as f32 / size.width().max(size.height());
    let (w, h) = ((size.width() * s).ceil() as u32, (size.height() * s).ceil() as u32);
    let mut map = tiny_skia::Pixmap::new(w.max(1), h.max(1)).ok_or("bad SVG size")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut map.as_mut());
    let (w, h) = (map.width(), map.height());
    RgbaImage::from_raw(w, h, map.take_demultiplied()).ok_or_else(|| "bad SVG size".into())
}

/// Calls `emit` with each frame, looping, until it returns false. Returns at once for a file
/// that isn't animated. Frames are decoded as they are needed, so long GIFs stay cheap.
pub fn animate(path: &Path, max: u32, mut emit: impl FnMut(Pixels, Duration) -> bool) {
    let Ok(data) = std::fs::read(path) else { return };
    loop {
        let c = Cursor::new(&data[..]);
        let frames = match image::guess_format(&data) {
            Ok(ImageFormat::Gif) => {
                let Ok(d) = image::codecs::gif::GifDecoder::new(c) else { return };
                d.into_frames()
            }
            Ok(ImageFormat::WebP) => match image::codecs::webp::WebPDecoder::new(c) {
                Ok(d) if d.has_animation() => d.into_frames(),
                _ => return,
            },
            Ok(ImageFormat::Png) => match image::codecs::png::PngDecoder::new(c) {
                Ok(d) if d.is_apng().unwrap_or(false) => match d.apng() {
                    Ok(d) => d.into_frames(),
                    Err(_) => return,
                },
                _ => return,
            },
            _ => return,
        };
        let mut count = 0;
        for f in frames {
            let Ok(f) = f else { break };
            let (n, d) = f.delay().numer_denom_ms();
            // Browsers treat delays of 10 ms or less as 100 ms.
            let ms = n / d.max(1);
            let delay = Duration::from_millis(if ms <= 10 { 100 } else { ms as u64 });
            count += 1;
            if !emit(shrink(f.into_buffer(), max).into(), delay) {
                return;
            }
        }
        if count < 2 {
            return;
        }
    }
}

pub fn may_animate(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["gif", "webp", "png", "apng"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Small lossy WebP used for the thumbnail cache.
pub fn encode_webp(p: &Pixels) -> Option<Vec<u8>> {
    use libwebp_sys::*;
    // SAFETY: the picture is set up by libwebp, imports exactly width*height RGBA pixels, and
    // both the picture and the writer's memory are freed before returning.
    unsafe {
        let mut cfg: WebPConfig = std::mem::zeroed();
        let mut pic: WebPPicture = std::mem::zeroed();
        if !WebPInitConfig(&mut cfg) || !WebPPictureInit(&mut pic) {
            return None;
        }
        cfg.quality = 82.0;
        cfg.method = 1;
        cfg.alpha_compression = 1;
        pic.width = p.width as i32;
        pic.height = p.height as i32;
        let mut mem: WebPMemoryWriter = std::mem::zeroed();
        WebPMemoryWriterInit(&mut mem);
        pic.writer = Some(WebPMemoryWrite);
        pic.custom_ptr = (&raw mut mem).cast();
        let ok = WebPPictureImportRGBA(&mut pic, p.rgba.as_ptr(), p.width as i32 * 4) != 0
            && WebPEncode(&cfg, &mut pic) != 0;
        let out = ok.then(|| std::slice::from_raw_parts(mem.mem, mem.size).to_vec());
        WebPPictureFree(&mut pic);
        WebPMemoryWriterClear(&mut mem);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RgbaImage {
        RgbaImage::from_fn(640, 320, |x, _| {
            image::Rgba(if x < 320 { [220, 20, 20, 255] } else { [20, 20, 220, 255] })
        })
    }

    fn check(data: &[u8]) {
        let i = decode(data, 256).unwrap();
        assert_eq!(i.dimensions(), (256, 128));
        assert!(i.get_pixel(20, 60)[0] > 180 && i.get_pixel(20, 60)[2] < 60);
        assert!(i.get_pixel(230, 60)[2] > 180 && i.get_pixel(230, 60)[0] < 60);
    }

    #[test]
    fn decodes_and_shrinks_each_format() {
        let img = DynamicImage::from(sample());
        for f in [ImageFormat::Png, ImageFormat::Gif, ImageFormat::Bmp, ImageFormat::Tiff] {
            let mut c = Cursor::new(Vec::new());
            img.write_to(&mut c, f).unwrap();
            check(c.get_ref());
        }
        let mut c = Cursor::new(Vec::new());
        img.to_rgb8().write_to(&mut c, ImageFormat::Jpeg).unwrap();
        check(c.get_ref());
        check(&encode_webp(&sample().into()).unwrap());
        check(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="rgb(220,20,20)"/><rect x="10" width="10" height="10" fill="rgb(20,20,220)"/></svg>"#);
    }

    #[test]
    fn broken_files_are_errors() {
        assert!(decode(b"", 256).is_err());
        assert!(decode(b"hello there", 256).is_err());
        let mut w = encode_webp(&sample().into()).unwrap();
        w.truncate(40);
        assert!(decode(&w, 256).is_err());
        assert!(decode(&[0xff, 0xd8, 0xff, 0xe0, 1, 2, 3], 256).is_err());
    }
}
