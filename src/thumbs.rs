//! Thumbnails: a worker pool that makes what is on screen. With the optional disk cache, it also
//! prepares the rest of the folder in the background.

use crate::decode::{self, Pixels};
use crate::helper::Helper;
use crate::scan::{Entry, Kind};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;

const CACHE_LIMIT: u64 = 1 << 30;

pub struct Done {
    pub generation: u64,
    pub index: usize,
    /// None when the file could not be read.
    pub pixels: Option<Pixels>,
}

#[derive(Default)]
struct State {
    generation: u64,
    entries: Arc<Vec<Entry>>,
    size: u32,
    /// Needed on screen, most urgent first.
    wanted: Vec<usize>,
    /// Being decoded for display. Kept until the UI has the result.
    busy: HashSet<usize>,
    /// Files whose cache entry has yet to be checked. Images and videos are separate because
    /// videos have their own thread.
    warm_images: VecDeque<usize>,
    warm_videos: VecDeque<usize>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// None when the cache is off.
    cache: Option<PathBuf>,
}

pub struct Thumbs {
    shared: Arc<Shared>,
    done: Receiver<Done>,
}

struct Job {
    generation: u64,
    index: usize,
    entry: Entry,
    size: u32,
    warm: bool,
}

impl Thumbs {
    pub fn new(cache: Option<PathBuf>, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let shared =
            Arc::new(Shared { state: Mutex::default(), wake: Condvar::new(), cache: cache.clone() });
        let (tx, done) = channel();
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(repaint);
        let cores = thread::available_parallelism().map_or(2, |n| n.get());
        for n in 0..cores.max(2) {
            let (s, t, r) = (shared.clone(), tx.clone(), repaint.clone());
            // Only half of them do background work, to leave room for other programs.
            let background = n < (cores / 2).max(1);
            thread::spawn(move || worker(&s, &t, &*r, false, background));
        }
        for n in 0..cores.clamp(2, 4) {
            let (s, t, r) = (shared.clone(), tx.clone(), repaint.clone());
            thread::spawn(move || worker(&s, &t, &*r, true, n == 0));
        }
        if let Some(cache) = cache {
            thread::spawn(move || prune(&cache, CACHE_LIMIT));
        }
        Self { shared, done }
    }

    pub fn set_folder(&self, generation: u64, entries: Arc<Vec<Entry>>, size: u32) {
        let mut s = self.shared.state.lock().unwrap();
        // Without a cache there is nowhere to keep thumbnails that aren't needed yet.
        let warm = if self.shared.cache.is_some() { entries.len() } else { 0 };
        let (videos, images) = (0..warm).partition(|&i| entries[i].kind == Kind::Video);
        *s = State {
            generation,
            size,
            warm_images: images,
            warm_videos: videos,
            entries,
            ..Default::default()
        };
        self.shared.wake.notify_all();
    }

    /// Replaces the list of thumbnails that the screen is waiting for.
    pub fn want(&self, wanted: Vec<usize>) {
        let mut s = self.shared.state.lock().unwrap();
        if s.wanted != wanted {
            s.wanted = wanted;
            self.shared.wake.notify_all();
        }
    }

    pub fn has_cache(&self) -> bool {
        self.shared.cache.is_some()
    }

    /// Deletes every saved thumbnail. Background work stops too, so that it doesn't fill the
    /// cache straight back up. It starts again when a folder is next loaded.
    pub fn clear_cache(&self) -> std::io::Result<()> {
        let Some(cache) = &self.shared.cache else { return Ok(()) };
        {
            let mut s = self.shared.state.lock().unwrap();
            s.warm_images.clear();
            s.warm_videos.clear();
        }
        // A worker may be saving a thumbnail at this moment, so try more than once.
        let mut result = Ok(());
        for _ in 0..3 {
            result = match fs::remove_dir_all(cache) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => return Ok(()),
            };
        }
        result
    }

    pub fn finished(&self) -> Option<Done> {
        let d = self.done.try_recv().ok()?;
        let mut s = self.shared.state.lock().unwrap();
        if s.generation == d.generation {
            s.busy.remove(&d.index);
            s.wanted.retain(|&i| i != d.index);
        }
        Some(d)
    }
}

fn next_job(shared: &Shared, videos: bool, background: bool) -> Job {
    let mut s = shared.state.lock().unwrap();
    loop {
        let mine = |i: &usize| (s.entries[*i].kind == Kind::Video) == videos;
        let urgent = s.wanted.iter().copied().find(|i| mine(i) && !s.busy.contains(i));
        let warm = urgent.is_none();
        let index = if urgent.is_some() {
            urgent
        } else if !background {
            None
        } else if videos {
            s.warm_videos.pop_front()
        } else {
            s.warm_images.pop_front()
        };
        if let Some(index) = index {
            if !warm {
                s.busy.insert(index);
            }
            let entry = s.entries[index].clone();
            return Job { generation: s.generation, index, entry, size: s.size, warm };
        }
        s = shared.wake.wait(s).unwrap();
    }
}

fn worker(
    shared: &Shared,
    tx: &Sender<Done>,
    repaint: &(dyn Fn() + Send + Sync),
    videos: bool,
    background: bool,
) {
    // Lets the window and video playback go first, so thumbnails don't cause stutter.
    // SAFETY: a plain system call. On Linux, 0 means only the calling thread.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
    let mut helper = Helper::default();
    loop {
        let job = next_job(shared, videos, background);
        // A damaged file must not take the worker down with it.
        let pixels = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            thumbnail(shared.cache.as_deref(), &mut helper, &job.entry, job.size, job.warm)
        }))
        .ok()
        .flatten();
        if !job.warm {
            let _ = tx.send(Done { generation: job.generation, index: job.index, pixels });
            repaint();
        }
    }
}

/// When only warming the cache, an existing entry is left alone and None is returned.
fn thumbnail(
    cache: Option<&Path>,
    helper: &mut Helper,
    e: &Entry,
    size: u32,
    warm: bool,
) -> Option<Pixels> {
    let file = cache.and_then(|c| Some(c.join(cache_name(&e.path, size)?)));
    if let Some(file) = &file {
        if warm {
            if file.exists() {
                return None;
            }
        } else if let Ok(p) = decode::load(file, size) {
            return Some(p);
        }
    }
    let px = match e.kind {
        Kind::Video => helper.still(&e.path, size)?,
        _ => decode::load(&e.path, size).ok()?,
    };
    if let Some(file) = file
        && let Some(data) = decode::encode_webp(&px)
    {
        // Written under another name first, so a half-written file is never read.
        let tmp = file.with_extension(format!("{:?}.tmp", thread::current().id()));
        let _ = fs::create_dir_all(file.parent()?);
        if fs::write(&tmp, data).is_err() || fs::rename(&tmp, &file).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
    Some(px)
}

/// Changes whenever the file is edited or replaced, so stale thumbnails are never shown.
fn cache_name(path: &Path, size: u32) -> Option<PathBuf> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let m = fs::metadata(path).ok()?;
    let nanos = m.modified().ok()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    // 128-bit FNV-1a.
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    let parts: [&[u8]; 4] = [
        path.as_os_str().as_bytes(),
        &nanos.to_le_bytes(),
        &m.size().to_le_bytes(),
        &size.to_le_bytes(),
    ];
    for b in parts.concat() {
        h = (h ^ b as u128).wrapping_mul(0x0000000001000000000000000000013b);
    }
    let hex = format!("{h:032x}");
    Some(Path::new(&hex[..2]).join(format!("{}.webp", &hex[2..])))
}

/// Deletes the oldest thumbnails once the cache is over its limit.
fn prune(cache: &Path, limit: u64) {
    let mut files: Vec<_> = fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| fs::read_dir(d.path()).ok())
        .flatten()
        .flatten()
        .filter_map(|f| {
            let m = f.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), f.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= limit {
        return;
    }
    files.sort();
    for (_, len, path) in files {
        if total <= limit / 4 * 3 {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn wanted_first_then_cached_for_the_whole_folder() {
        let d = std::env::temp_dir().join(format!("ivr-thumbs-{}", std::process::id()));
        let cache = d.join("cache");
        fs::create_dir_all(&d).unwrap();
        for i in 0..30 {
            image::RgbImage::from_pixel(600, 300, image::Rgb([i * 8, 0, 0]))
                .save(d.join(format!("{i}.png")))
                .unwrap();
        }
        fs::write(d.join("30.jpg"), b"not an image").unwrap();
        let entries = Arc::new(crate::scan::scan(&d, false).unwrap().entries);
        assert_eq!(entries.len(), 31);
        let t = Thumbs::new(Some(cache.clone()), || {});
        t.set_folder(1, entries, 256);
        t.want(vec![30, 25]);
        let start = Instant::now();
        let mut got = Vec::new();
        let count = || {
            fs::read_dir(&cache)
                .into_iter()
                .flatten()
                .flatten()
                .flat_map(|x| fs::read_dir(x.path()).unwrap().flatten())
                .filter(|f| f.path().extension().is_some_and(|e| e == "webp"))
                .count()
        };
        while got.len() < 2 || count() < 30 {
            got.extend(t.finished());
            assert!(start.elapsed() < Duration::from_secs(30), "{} {}", got.len(), count());
            thread::sleep(Duration::from_millis(5));
        }
        got.sort_by_key(|g| g.index);
        assert_eq!(got[0].pixels.as_ref().unwrap().width, 256);
        assert!(got[1].pixels.is_none());
        prune(&cache, 1);
        assert_eq!(count(), 0);

        t.set_folder(2, crate::scan::scan(&d, false).unwrap().entries.into(), 256);
        t.clear_cache().unwrap();
        assert!(!cache.exists() || count() <= 8);

        // Off: thumbnails still arrive, and nothing is saved.
        fs::remove_dir_all(&cache).ok();
        let off = Thumbs::new(None, || {});
        off.set_folder(1, crate::scan::scan(&d, false).unwrap().entries.into(), 256);
        off.want(vec![3]);
        let px = loop {
            if let Some(r) = off.finished() {
                break r.pixels;
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(px.unwrap().width, 256);
        assert!(off.shared.state.lock().unwrap().warm_images.is_empty());
        fs::remove_dir_all(&d).unwrap();
    }
}
