//! Reads which way up a video is from the MP4 file itself.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// Clockwise degrees to turn the picture for display: 0, 90, 180 or 270.
pub fn rotation(path: &Path) -> u32 {
    File::open(path).ok().and_then(|mut f| find(&mut f).ok().flatten()).unwrap_or(0)
}

fn find(f: &mut (impl Read + Seek)) -> io::Result<Option<u32>> {
    let end = f.seek(SeekFrom::End(0))?;
    let Some(moov) = child(f, 0..end, b"moov")? else { return Ok(None) };
    let mut from = moov.start;
    while let Some(trak) = child(f, from..moov.end, b"trak")? {
        from = trak.end;
        let Some(mdia) = child(f, trak.clone(), b"mdia")? else { continue };
        let Some(hdlr) = child(f, mdia, b"hdlr")? else { continue };
        if &bytes::<12>(f, hdlr.start)?[8..] != b"vide" {
            continue;
        }
        let Some(tkhd) = child(f, trak, b"tkhd")? else { continue };
        // Version 1 has longer dates before the display matrix.
        let skip = if bytes::<1>(f, tkhd.start)?[0] == 1 { 52 } else { 40 };
        let m = bytes::<8>(f, tkhd.start + skip)?;
        let a = i32::from_be_bytes([m[0], m[1], m[2], m[3]]) as f64;
        let b = i32::from_be_bytes([m[4], m[5], m[6], m[7]]) as f64;
        let degrees = b.atan2(a).to_degrees().round() as i32;
        return Ok(Some(((degrees + 360 + 45) / 90 * 90 % 360) as u32));
    }
    Ok(None)
}

fn bytes<const N: usize>(f: &mut (impl Read + Seek), at: u64) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

/// The contents of the first box of this kind.
fn child(
    f: &mut (impl Read + Seek),
    within: std::ops::Range<u64>,
    kind: &[u8; 4],
) -> io::Result<Option<std::ops::Range<u64>>> {
    let mut at = within.start;
    while at + 8 <= within.end {
        let h = bytes::<8>(f, at)?;
        let (mut size, mut head) = (u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64, 8);
        if size == 1 {
            size = u64::from_be_bytes(bytes::<8>(f, at + 8)?);
            head = 16;
        } else if size == 0 {
            size = within.end - at;
        }
        // Damaged sizes must not send this backwards or outside.
        let Some(end) = at.checked_add(size).filter(|e| size >= head && *e <= within.end) else {
            return Ok(None);
        };
        if &h[4..] == kind {
            return Ok(Some(at + head..end));
        }
        at = end;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes(), kind, body].concat()
    }

    fn track(handler: &[u8; 4], a: i32, b: i32) -> Vec<u8> {
        let mut tkhd = vec![0; 84];
        tkhd[40..44].copy_from_slice(&(a << 16).to_be_bytes());
        tkhd[44..48].copy_from_slice(&(b << 16).to_be_bytes());
        let hdlr = [&[0; 8], &handler[..], &[0; 12]].concat();
        let mdia = boxed(b"mdia", &boxed(b"hdlr", &hdlr));
        boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat())
    }

    #[test]
    fn reads_the_video_tracks_turn() {
        for (a, b, want) in [(1, 0, 0), (0, 1, 90), (-1, 0, 180), (0, -1, 270)] {
            let moov = boxed(b"moov", &[track(b"soun", 0, 1), track(b"vide", a, b)].concat());
            let file = [boxed(b"ftyp", b"isom"), boxed(b"mdat", &[7; 50]), moov].concat();
            assert_eq!(find(&mut io::Cursor::new(&file)).unwrap(), Some(want));
            // Cut-off files are errors or None, never a crash.
            for n in 0..file.len() {
                let _ = find(&mut io::Cursor::new(&file[..n]));
            }
        }
    }
}
