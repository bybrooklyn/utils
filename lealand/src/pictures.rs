//! Pictures for the viewer, the fullscreen preview and markdown: read on threads of their own
//! (ImageMagick for anything that isn't a PNG small enough already), kept in memory, and read
//! ahead, so stepping through a folder of photos never waits. Animated GIFs and WebPs come as
//! their frames. Also where a picture goes on screen for a zoom and pan.

use ratatui::layout::Rect;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
};

/// A picture read for showing: its frames as PNG (one for a still picture) with how long each
/// shows, the size they were decoded at, and the picture's own size.
pub struct Pic {
    pub frames: Vec<(Arc<Vec<u8>>, u32)>, // PNG, and milliseconds before the next frame
    pub w: u32,
    pub h: u32,
    pub full: (u32, u32),
    pub boxed: (u32, u32), // the most it was allowed to be, in pixels
    pub vector: bool,      // an SVG, drawn for the space it's given rather than at a size of its own
}

impl Pic {
    fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.0.len()).sum()
    }
}

struct Job {
    path: PathBuf,
    boxed: (u32, u32),
}

struct Queue {
    jobs: VecDeque<Job>,
}

/// Reads pictures on two threads, the one wanted now first and the ones read ahead after, and
/// keeps the newest of them up to 256 MB.
pub struct Store {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    rx: mpsc::Receiver<(PathBuf, (u32, u32), Option<Pic>)>,
    cache: HashMap<PathBuf, Arc<Pic>>,
    order: VecDeque<PathBuf>, // least recently used first
    pending: HashMap<PathBuf, (u32, u32)>,
    pub failed: HashSet<PathBuf>,
}

const KEEP: usize = 256 << 20;

impl Store {
    pub fn new() -> Self {
        let shared = Arc::new((Mutex::new(Queue { jobs: VecDeque::new() }), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        for _ in 0..2 {
            let (s, tx) = (shared.clone(), tx.clone());
            thread::spawn(move || {
                loop {
                    let job = {
                        let (m, cv) = &*s;
                        let mut q = m.lock().unwrap();
                        loop {
                            if let Some(j) = q.jobs.pop_front() {
                                break j;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };
                    let pic = load(&job.path, job.boxed);
                    if tx.send((job.path, job.boxed, pic)).is_err() {
                        return;
                    }
                }
            });
        }
        Store { shared, rx, cache: HashMap::new(), order: VecDeque::new(), pending: HashMap::new(), failed: HashSet::new() }
    }

    /// The picture, if it has been read at least `boxed` big (or as big as it is). Asks for it,
    /// first in line when `now`, otherwise after what's already waiting.
    pub fn want(&mut self, path: &Path, boxed: (u32, u32), now: bool) -> Option<Arc<Pic>> {
        let have = self.cache.get(path).cloned();
        let enough = have.as_ref().is_some_and(|p| covers(p, boxed));
        if let Some(p) = &have {
            self.order.retain(|x| x != path);
            self.order.push_back(path.to_path_buf());
            if enough {
                return Some(p.clone());
            }
        }
        if self.failed.contains(path) {
            return have;
        }
        let asked = self.pending.get(path).is_some_and(|b| b.0 >= boxed.0 && b.1 >= boxed.1);
        let (m, cv) = &*self.shared;
        let mut q = m.lock().unwrap();
        if asked {
            // already waiting: move it to the front if it's wanted now
            if now && let Some(i) = q.jobs.iter().position(|j| j.path == path) {
                let j = q.jobs.remove(i).unwrap();
                q.jobs.push_front(j);
            }
            return have;
        }
        q.jobs.retain(|j| j.path != path);
        let job = Job { path: path.to_path_buf(), boxed };
        if now { q.jobs.push_front(job) } else { q.jobs.push_back(job) }
        // reading ahead never piles up: only the newest few stay waiting
        while q.jobs.len() > 8 {
            if let Some(j) = q.jobs.pop_back() {
                self.pending.remove(&j.path);
            }
        }
        self.pending.insert(path.to_path_buf(), boxed);
        cv.notify_one();
        have
    }

    /// The picture as it is now, however big, without asking for anything.
    pub fn get(&self, path: &Path) -> Option<Arc<Pic>> {
        self.cache.get(path).cloned()
    }

    /// Takes in what the threads have read. True when something new came.
    pub fn pump(&mut self) -> bool {
        let mut any = false;
        while let Ok((path, boxed, pic)) = self.rx.try_recv() {
            if self.pending.get(&path) == Some(&boxed) {
                self.pending.remove(&path);
            }
            any = true;
            match pic {
                Some(p) => {
                    // a smaller read that comes late doesn't replace a bigger one
                    if self.cache.get(&path).is_some_and(|old| old.w * old.h > p.w * p.h) {
                        continue;
                    }
                    self.failed.remove(&path);
                    self.order.retain(|x| *x != path);
                    self.order.push_back(path.clone());
                    self.cache.insert(path, Arc::new(p));
                    let mut total: usize = self.cache.values().map(|p| p.bytes()).sum();
                    while total > KEEP && self.order.len() > 1 {
                        let Some(old) = self.order.pop_front() else { break };
                        total -= self.cache.remove(&old).map_or(0, |p| p.bytes());
                    }
                }
                None => {
                    self.failed.insert(path);
                }
            }
        }
        any
    }

    /// Whether a picture is still being read.
    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Forgets every picture, after something may have changed them.
    pub fn clear(&mut self) {
        self.cache.clear();
        self.order.clear();
        self.failed.clear();
    }

    /// Forgets a picture, after the file changed or went.
    pub fn forget(&mut self, path: &Path) {
        self.cache.remove(path);
        self.failed.remove(path);
        self.order.retain(|x| x != path);
    }
}

/// Whether `p` was read big enough for a `boxed` sized space: as big as the space, or as big as
/// the picture itself is.
fn covers(p: &Pic, boxed: (u32, u32)) -> bool {
    if p.vector {
        // drawn to fit a space: good for one about that size, or smaller
        return p.boxed.0 + 2 >= boxed.0 && p.boxed.1 + 2 >= boxed.1;
    }
    let needed = |own: u32, room: u32| own.min(room);
    let (nw, nh) = (needed(p.full.0, boxed.0), needed(p.full.1, boxed.1));
    // the shape decides which side is the limit; within a pixel or two is close enough
    (p.w + 2 >= nw || p.h + 2 >= nh) && (p.boxed.0 >= boxed.0.min(p.full.0) || p.boxed.1 >= boxed.1.min(p.full.1))
}

/// Reads a picture no bigger than `boxed`: a PNG that fits as it is, anything else through
/// ImageMagick (or sips on a Mac), and an animation as its frames.
pub fn load(path: &Path, boxed: (u32, u32)) -> Option<Pic> {
    if fs::metadata(path).ok()?.len() > 256 << 20 {
        return None;
    }
    let (bw, bh) = (boxed.0.max(16), boxed.1.max(16));
    let dims_here = dims(path);
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "gif" | "webp")
        && let Some(p) = animation(path, (bw, bh), dims_here)
    {
        return Some(p);
    }
    if ext == "svg"
        && let Some(p) = vector(path, (bw, bh), dims_here)
    {
        return Some(p);
    }
    let fits = dims_here.is_some_and(|(w, h)| w <= bw && h <= bh);
    let bytes = if ext == "png" && fits {
        fs::read(path).ok()?
    } else {
        let src = format!("{}[0]", path.display());
        let size = format!("{bw}x{bh}>");
        let out = Command::new("magick")
            .args([src.as_str(), "-auto-orient", "-resize", &size, "png:-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success());
        match out {
            Some(o) => o.stdout,
            None if cfg!(target_os = "macos") => sips(path, bw.max(bh))?,
            None => return None,
        }
    };
    let (w, h) = png_size(&bytes)?;
    let full = own_size(dims_here, (w, h));
    Some(Pic { frames: vec![(Arc::new(bytes), 0)], w, h, full, boxed: (bw, bh), vector: false })
}

/// An SVG drawn by librsvg to fill `boxed` keeping its shape, so a badge's letters are as sharp
/// as the cells it's shown in.
fn vector(path: &Path, boxed: (u32, u32), own: Option<(u32, u32)>) -> Option<Pic> {
    let (w, h) = own.unwrap_or(boxed);
    let k = (boxed.0 as f64 / w.max(1) as f64).min(boxed.1 as f64 / h.max(1) as f64);
    let (tw, th) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
    let out = Command::new("rsvg-convert")
        .args(["-w", &tw.to_string(), "-h", &th.to_string(), "--keep-aspect-ratio", "-f", "png"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let (pw, ph) = png_size(&out.stdout)?;
    Some(Pic { frames: vec![(Arc::new(out.stdout), 0)], w: pw, h: ph, full: own.unwrap_or((pw, ph)), boxed, vector: true })
}

/// The picture's own size: what its header says, turned round if ImageMagick turned it (a
/// photo taken on its side), or else the size it was read at.
fn own_size(header: Option<(u32, u32)>, read: (u32, u32)) -> (u32, u32) {
    match header {
        Some((w, h)) if (w > h) != (read.0 > read.1) && w != h && read.0 != read.1 => (h, w),
        Some(d) => d,
        None => read,
    }
}

/// An animated GIF or WebP as its frames (at most 300, at most 96 MB of them), each with how
/// long it shows; None when it's a still picture.
fn animation(path: &Path, boxed: (u32, u32), header: Option<(u32, u32)>) -> Option<Pic> {
    let out = Command::new("magick").args(["identify", "-format", "%T\n"]).arg(path).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let delays: Vec<u32> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().parse::<u32>().unwrap_or(10)).collect();
    if delays.len() < 2 {
        return None;
    }
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = env::temp_dir().join(format!("lealand-frames-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    fs::create_dir_all(&dir).ok()?;
    let src = format!("{}[0-299]", path.display());
    let size = format!("{}x{}>", boxed.0, boxed.1);
    let ok = Command::new("magick")
        .args([src.as_str(), "-coalesce", "-resize", &size])
        .arg(dir.join("f-%04d.png"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let mut files: Vec<PathBuf> = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    let mut frames = Vec::new();
    let mut total = 0;
    for (i, f) in files.iter().enumerate() {
        let Ok(b) = fs::read(f) else { continue };
        total += b.len();
        if total > 96 << 20 {
            break;
        }
        // browsers treat 0 and 1 (hundredths of a second) as 100 ms, so animations don't race
        let d = delays.get(i).copied().unwrap_or(10);
        frames.push((Arc::new(b), if d < 2 { 100 } else { d * 10 }));
    }
    let _ = fs::remove_dir_all(&dir);
    if !ok || frames.is_empty() {
        return None;
    }
    let (w, h) = png_size(&frames[0].0)?;
    Some(Pic { frames, w, h, full: own_size(header, (w, h)), boxed, vector: false })
}

/// macOS's own converter, for when ImageMagick isn't installed: to a PNG at most `max` pixels
/// on its longer side, through a file in the temp folder since sips can't write to a pipe.
fn sips(path: &Path, max: u32) -> Option<Vec<u8>> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let out = env::temp_dir().join(format!("lealand-{}-{}.png", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let ok = Command::new("sips")
        .args(["-s", "format", "png", "-Z", &max.to_string()])
        .arg(path)
        .arg("--out")
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let bytes = ok.then(|| fs::read(&out).ok()).flatten();
    let _ = fs::remove_file(&out);
    bytes
}

/// A picture's size in pixels: from its header, or ImageMagick's look at it for the kinds a
/// header can't be read for here (HEIC, AVIF, TIFF…).
pub fn size(path: &Path) -> Option<(u32, u32)> {
    dims(path).or_else(|| {
        let src = format!("{}[0]", path.display());
        let out = Command::new("magick").args(["identify", "-ping", "-format", "%w %h", src.as_str()]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut it = text.split_whitespace().map(|n| n.parse::<u32>().ok());
        Some((it.next()??, it.next()??))
    })
}

/// A PNG's width and height, from its header.
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[1..4] != b"PNG" {
        return None;
    }
    Some((u32::from_be_bytes(b[16..20].try_into().ok()?), u32::from_be_bytes(b[20..24].try_into().ok()?)))
}

/// A picture's size in pixels from the start of its file, without decoding it: PNG, GIF, JPEG,
/// WebP, BMP and SVG. None for anything else, or when the header doesn't say.
pub fn dims(path: &Path) -> Option<(u32, u32)> {
    let mut head = vec![0u8; 64 * 1024];
    let n = fs::File::open(path).ok()?.read(&mut head).ok()?;
    head.truncate(n);
    dims_of(&head)
}

pub fn dims_of(b: &[u8]) -> Option<(u32, u32)> {
    let le16 = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let be16 = |i: usize| Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let le24 = |i: usize| Some(b.get(i)?.to_owned() as u32 | (*b.get(i + 1)? as u32) << 8 | (*b.get(i + 2)? as u32) << 16);
    if let Some(d) = png_size(b) {
        return Some(d);
    }
    if b.starts_with(b"GIF8") {
        return Some((le16(6)?, le16(8)?));
    }
    if b.starts_with(b"BM") {
        let w = i32::from_le_bytes(b.get(18..22)?.try_into().ok()?);
        let h = i32::from_le_bytes(b.get(22..26)?.try_into().ok()?);
        return Some((w.unsigned_abs(), h.unsigned_abs()));
    }
    if b.len() >= 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return match &b[12..16] {
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            b"VP8L" => {
                let v = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
                Some(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1))
            }
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            _ => None,
        };
    }
    if b.starts_with(&[0xff, 0xd8]) {
        // the frame header: SOF0 to SOF15, apart from the markers that share those numbers
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xff {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if (0xc0..=0xcf).contains(&m) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
                return Some((be16(i + 7)?, be16(i + 5)?));
            }
            if m == 0xd8 || m == 0x01 || (0xd0..=0xd7).contains(&m) || m == 0xff {
                i += if m == 0xff { 1 } else { 2 };
                continue;
            }
            i += 2 + be16(i + 2)? as usize;
        }
        return None;
    }
    let text = String::from_utf8_lossy(b);
    let start = text.find("<svg")?;
    let tag = &text[start..start + text[start..].find('>')?];
    let attr = |name: &str| -> Option<String> {
        let at = tag.find(&format!(" {name}="))? + name.len() + 2;
        let q = tag[at..].chars().next()?;
        let rest = &tag[at + 1..];
        Some(rest[..rest.find(q)?].to_string())
    };
    let px = |v: String| v.trim().trim_end_matches("px").parse::<f64>().ok().filter(|n| *n > 0.0);
    if let (Some(w), Some(h)) = (attr("width").and_then(px), attr("height").and_then(px)) {
        return Some((w.round() as u32, h.round() as u32));
    }
    let vb: Vec<f64> = attr("viewBox")?.split([' ', ',']).filter_map(|x| x.parse().ok()).collect();
    (vb.len() == 4 && vb[2] > 0.0 && vb[3] > 0.0).then(|| (vb[2].round() as u32, vb[3].round() as u32))
}

/// Where a picture goes on screen and which part of it shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    /// the pixels of the decoded picture that show (x, y, width, height); None for all of them
    pub crop: Option<(u32, u32, u32, u32)>,
    /// screen pixels per pixel of the picture's own size
    pub scale: f64,
}

/// Lays a picture `full` pixels big out in `area` (cells `cell` pixels each). `zoom` is screen
/// pixels per picture pixel, None to fit it (made bigger to fill the area when `grow`), and
/// `center` the point of it in the middle of the screen, 0 to 1 each way. `decoded` is the size
/// it was read at, which is what a crop counts in. A picture smaller than the area is centred
/// when `centre`, or else put at the top left.
#[allow(clippy::too_many_arguments)]
pub fn geometry(area: Rect, cell: (f64, f64), full: (u32, u32), decoded: (u32, u32), zoom: Option<f64>, center: (f64, f64), grow: bool, centre: bool) -> Geo {
    let (fw, fh) = (full.0.max(1) as f64, full.1.max(1) as f64);
    let (aw, ah) = (area.width as f64 * cell.0, area.height as f64 * cell.1);
    let mut fit = (aw / fw).min(ah / fh);
    if !grow {
        fit = fit.min(1.0);
    }
    let scale = zoom.unwrap_or(fit);
    // the part of the picture that shows, in its own pixels
    let (vw, vh) = ((aw / scale).min(fw), (ah / scale).min(fh));
    let x0 = (center.0 * fw - vw / 2.0).clamp(0.0, fw - vw);
    let y0 = (center.1 * fh - vh / 2.0).clamp(0.0, fh - vh);
    let cols = ((vw * scale / cell.0).round() as u16).clamp(1, area.width.max(1));
    let rows = ((vh * scale / cell.1).round() as u16).clamp(1, area.height.max(1));
    let crop = (vw < fw - 0.5 || vh < fh - 0.5).then(|| {
        let k = decoded.0 as f64 / fw;
        ((x0 * k).round() as u32, (y0 * k).round() as u32, ((vw * k).round() as u32).max(1), ((vh * k).round() as u32).max(1))
    });
    let (x, y) = if centre { (area.x + (area.width - cols) / 2, area.y + (area.height - rows) / 2) } else { (area.x, area.y) };
    Geo { x, y, cols, rows, crop, scale }
}

/// The scale that fits a picture in an area, the way `geometry` works it out.
pub fn fit_scale(area: Rect, cell: (f64, f64), full: (u32, u32), grow: bool) -> f64 {
    let s = (area.width as f64 * cell.0 / full.0.max(1) as f64).min(area.height as f64 * cell.1 / full.1.max(1) as f64);
    if grow { s } else { s.min(1.0) }
}

/// Keeps the middle of a zoomed picture where some of it still fills the screen.
pub fn clamp_center(area: Rect, cell: (f64, f64), full: (u32, u32), scale: f64, c: (f64, f64)) -> (f64, f64) {
    let half = |a: f64, f: u32| ((a / scale) / f.max(1) as f64 / 2.0).min(0.5);
    let (hx, hy) = (half(area.width as f64 * cell.0, full.0), half(area.height as f64 * cell.1, full.1));
    (c.0.clamp(hx, 1.0 - hx), c.1.clamp(hy, 1.0 - hy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_headers() {
        let mut png = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend(640u32.to_be_bytes());
        png.extend(350u32.to_be_bytes());
        assert_eq!(dims_of(&png), Some((640, 350)));
        assert_eq!(dims_of(b"GIF89a\x40\x01\xf0\x00rest"), Some((320, 240)));
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 17, 8];
        jpeg.extend(480u16.to_be_bytes());
        jpeg.extend(640u16.to_be_bytes());
        jpeg.extend([0; 12]);
        assert_eq!(dims_of(&jpeg), Some((640, 480)));
        assert_eq!(dims_of(br#"<?xml?><svg xmlns="x" width="120px" height='20'>"#), Some((120, 20)));
        assert_eq!(dims_of(br#"<svg viewBox="0 0 90 20.4">"#), Some((90, 20)));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend([0x7f, 0x02, 0x00, 0xdf, 0x01, 0x00]); // 640 × 480
        assert_eq!(dims_of(&webp), Some((640, 480)));
        assert_eq!(dims_of(b"plain text"), None);
    }

    #[test]
    fn pictures_fit_zoom_and_pan() {
        let area = Rect { x: 2, y: 3, width: 100, height: 40 }; // 1000 × 800 pixels at 10 × 20
        let cell = (10.0, 20.0);
        // a small picture fills the height when it may grow, and stays its own size when not
        let g = geometry(area, cell, (200, 100), (200, 100), None, (0.5, 0.5), true, true);
        assert_eq!((g.cols, g.rows, g.crop), (100, 25, None));
        assert_eq!(g.y, 3 + (40 - 25) / 2);
        let g = geometry(area, cell, (200, 100), (200, 100), None, (0.5, 0.5), false, false);
        assert_eq!((g.x, g.y, g.cols, g.rows), (2, 3, 20, 5));
        // zoomed in on a big one: the middle quarter of it, cropped from the decoded copy
        let g = geometry(area, cell, (4000, 3200), (2000, 1600), Some(0.5), (0.5, 0.5), true, true);
        assert_eq!((g.cols, g.rows), (100, 40));
        assert_eq!(g.crop, Some((500, 400, 1000, 800)));
        // panned to the left edge, it stops there
        let g = geometry(area, cell, (4000, 3200), (2000, 1600), Some(0.5), (0.0, 0.5), true, true);
        assert_eq!(g.crop.unwrap().0, 0);
        assert_eq!(clamp_center(area, cell, (4000, 3200), 0.5, (0.0, 1.0)), (0.25, 0.75));
        assert!((fit_scale(area, cell, (4000, 3200), true) - 0.25).abs() < 1e-9);
    }

    #[test]
    fn big_enough_reads() {
        let pic = |w, h, full, boxed| Pic { frames: vec![], w, h, full, boxed, vector: false };
        // read to fit 1000 × 800: fine for that, not for twice that
        let p = pic(1000, 500, (4000, 2000), (1000, 800));
        assert!(covers(&p, (1000, 800)));
        assert!(!covers(&p, (2000, 1600)));
        // a small picture read whole is enough for any space
        let p = pic(200, 100, (200, 100), (1000, 800));
        assert!(covers(&p, (8000, 8000)));
        assert_eq!(own_size(Some((4000, 3000)), (750, 1000)), (3000, 4000));
        assert_eq!(own_size(Some((4000, 3000)), (1000, 750)), (4000, 3000));
    }
}
