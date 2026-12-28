//! Finding and ordering the files in a folder.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

// The derived order is the gallery order: GIFs, then videos, then images.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Gif,
    Video,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
}

#[derive(Default)]
pub struct Folder {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub parent: Option<PathBuf>,
    pub siblings: Vec<PathBuf>,
    pub children: Vec<PathBuf>,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "gif" => Kind::Gif,
        "mp4" | "m4v" | "mpg4" => Kind::Video,
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "webp" | "bmp" | "ico" | "tif"
        | "tiff" | "avif" | "svg" => Kind::Image,
        _ => return None,
    })
}

/// Case-insensitive comparison that treats digit runs as numbers, so img2 < img10.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (n, m) = (digits(&mut x), digits(&mut y));
                let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(&m));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

fn digits(it: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut s = String::new();
    while let Some(c) = it.next_if(|c| c.is_ascii_digit()) {
        s.push(c);
    }
    s.trim_start_matches('0').to_owned()
}

fn collect(dir: &Path, recursive: bool, out: &mut Vec<Entry>) -> std::io::Result<()> {
    for item in fs::read_dir(dir)?.flatten() {
        let Ok(ty) = item.file_type() else { continue };
        let path = item.path();
        if ty.is_dir() {
            if recursive {
                // An unreadable subfolder should not hide everything else.
                let _ = collect(&path, true, out);
            }
        } else if let Some(kind) = kind_of(&path)
            // Links to files are followed. Links to folders are not, so there are no loops.
            && (ty.is_file() || path.is_file())
        {
            let name = item.file_name().to_string_lossy().into_owned();
            out.push(Entry { name, path, kind });
        }
    }
    Ok(())
}

fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|i| i.file_type().is_ok_and(|t| t.is_dir()))
        .map(|i| i.path())
        .collect();
    v.sort_by(|a, b| natural_cmp(&label(a), &label(b)));
    v
}

pub fn label(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

pub fn scan(path: &Path, recursive: bool) -> Result<Folder, String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    collect(&path, recursive, &mut entries).map_err(|e| format!("{}: {e}", path.display()))?;
    entries.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| natural_cmp(&a.name, &b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    let parent = path.parent().map(Path::to_path_buf);
    Ok(Folder {
        siblings: parent.as_deref().map(subfolders).unwrap_or_default(),
        children: subfolders(&path),
        parent,
        entries,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_value() {
        let mut v = ["img10", "IMG2", "img1", "a", "img02b"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "img1", "IMG2", "img02b", "img10"]);
    }

    #[test]
    fn scans_in_gallery_order() {
        let d = std::env::temp_dir().join(format!("ivr-scan-{}", std::process::id()));
        fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["b.jpg", "a10.WEBP", "a2.webp", "v.mp4", "z.gif", "notes.txt", "sub/c.png"] {
            fs::write(d.join(f), b"").unwrap();
        }
        let names = |r| {
            let f = scan(&d, r).unwrap();
            f.entries.into_iter().map(|e| e.name).collect::<Vec<_>>()
        };
        assert_eq!(names(false), ["z.gif", "v.mp4", "a2.webp", "a10.WEBP", "b.jpg"]);
        assert_eq!(names(true).last().unwrap(), "c.png");
        assert!(scan(&d.join("missing"), false).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
