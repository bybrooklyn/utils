//! Pictures on the web for markdown (shields badges, screenshots in a README): fetched with curl
//! on a few threads of their own, kept in ~/.cache/lealand/web for a day, and fetched again in
//! the background after that while the old copy shows. A link that fails isn't tried again for
//! an hour. lealand.toml's `web_pictures = false` turns all of it off.

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime},
};

const FRESH: Duration = Duration::from_secs(24 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
const KINDS: [&str; 6] = ["svg", "png", "jpg", "gif", "webp", "avif"];

pub struct Web {
    dir: PathBuf,
    tx: mpsc::Sender<String>,
    rx: mpsc::Receiver<String>,
    asked: HashMap<String, bool>, // links being fetched, and whether a copy was showing meanwhile
}

impl Web {
    pub fn new() -> Self {
        let dir = env::var_os("XDG_CACHE_HOME").map_or_else(|| crate::jump::home().join(".cache"), PathBuf::from).join("lealand/web");
        let (tx, jobs) = mpsc::channel::<String>();
        let (done, rx) = mpsc::channel();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..4 {
            let (jobs, done, dir) = (jobs.clone(), done.clone(), dir.clone());
            thread::spawn(move || {
                loop {
                    let Ok(url) = jobs.lock().unwrap().recv() else { return };
                    fetch(&dir, &url);
                    if done.send(url).is_err() {
                        return;
                    }
                }
            });
        }
        Web { dir, tx, rx, asked: HashMap::new() }
    }

    /// The copy of a picture on the web kept here, if there is one. It's fetched (again) in the
    /// background when there isn't, or when it's more than a day old.
    pub fn get(&mut self, url: &str) -> Option<PathBuf> {
        let (have, fresh) = match cached(&self.dir, url) {
            Some((p, age)) => (Some(p), age < FRESH),
            None => (None, false),
        };
        if !fresh && !self.asked.contains_key(url) && !failed_lately(&self.dir, url) {
            self.asked.insert(url.to_string(), have.is_some());
            let _ = self.tx.send(url.to_string());
        }
        have
    }

    /// The links whose pictures came in (or changed) since the last time.
    pub fn pump(&mut self) -> Vec<String> {
        let mut got = Vec::new();
        while let Ok(url) = self.rx.try_recv() {
            self.asked.remove(&url);
            got.push(url);
        }
        got
    }

    /// Whether anything is still being fetched.
    pub fn busy(&self) -> bool {
        !self.asked.is_empty()
    }
}

/// A short, stable name for a link: FNV-1a, in hex.
fn key(url: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The kept copy of `url` and how old it is.
fn cached(dir: &Path, url: &str) -> Option<(PathBuf, Duration)> {
    let k = key(url);
    KINDS.iter().find_map(|ext| {
        let p = dir.join(format!("{k}.{ext}"));
        let age = fs::metadata(&p).ok()?.modified().ok()?.elapsed().unwrap_or_default();
        Some((p, age))
    })
}

/// Whether fetching `url` failed less than an hour ago.
fn failed_lately(dir: &Path, url: &str) -> bool {
    let p = dir.join(format!("{}.fail", key(url)));
    fs::metadata(p).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age < RETRY)
}

/// What kind of picture some bytes are, by how they start.
fn kind(b: &[u8]) -> Option<&'static str> {
    let head = String::from_utf8_lossy(&b[..b.len().min(512)]).to_lowercase();
    if b.starts_with(b"\x89PNG") {
        Some("png")
    } else if b.starts_with(&[0xff, 0xd8]) {
        Some("jpg")
    } else if b.starts_with(b"GIF8") {
        Some("gif")
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("webp")
    } else if b.len() > 12 && &b[4..12] == b"ftypavif" {
        Some("avif")
    } else if head.contains("<svg") {
        Some("svg")
    } else {
        None
    }
}

/// Fetches `url` into `dir` as <key>.<kind>, replacing an older copy, or leaves a .fail note.
fn fetch(dir: &Path, url: &str) {
    let _ = fs::create_dir_all(dir);
    let k = key(url);
    let tmp = dir.join(format!("{k}.part-{}", std::process::id()));
    let ok = Command::new("curl")
        .args(["-fsSL", "--max-time", "10", "--max-filesize", "20M", "--proto", "=https,http", "-A", "lealand (a terminal markdown viewer)", "-o"])
        .arg(&tmp)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let what = ok.then(|| fs::read(&tmp).ok()).flatten().and_then(|b| kind(&b));
    match what {
        Some(ext) => {
            for other in KINDS {
                let _ = fs::remove_file(dir.join(format!("{k}.{other}")));
            }
            let _ = fs::rename(&tmp, dir.join(format!("{k}.{ext}")));
            let _ = fs::remove_file(dir.join(format!("{k}.fail")));
        }
        None => {
            let _ = fs::remove_file(&tmp);
            let _ = fs::write(dir.join(format!("{k}.fail")), "");
            // an old copy still shows; touch it so it isn't fetched again for a while either
            if let Some((p, _)) = cached(dir, url) {
                let _ = fs::File::options().append(true).open(&p).and_then(|f| f.set_modified(SystemTime::now()));
            }
        }
    }
}

/// Whether a link is on the web, rather than a file here.
pub fn is_web(url: &str) -> bool {
    let u = url.trim();
    u.starts_with("https://") || u.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_kinds() {
        assert_eq!(key("https://img.shields.io/badge/a-b-green"), key("https://img.shields.io/badge/a-b-green"));
        assert_ne!(key("https://a/1.png"), key("https://a/2.png"));
        assert_eq!(kind(b"<?xml version=\"1.0\"?>\n<svg xmlns=\"x\">"), Some("svg"));
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(kind(b"<html><body>404</body></html>"), None);
        assert!(is_web("https://img.shields.io/x") && !is_web("img/x.png") && !is_web("file:///x.png"));
    }

    #[test]
    fn copies_and_failures_are_found() {
        let dir = env::temp_dir().join(format!("lealand-web-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let url = "https://example.com/badge";
        assert!(cached(&dir, url).is_none());
        fs::write(dir.join(format!("{}.svg", key(url))), "<svg/>").unwrap();
        let (p, age) = cached(&dir, url).unwrap();
        assert!(p.ends_with(format!("{}.svg", key(url))) && age < FRESH);
        assert!(!failed_lately(&dir, url));
        fs::write(dir.join(format!("{}.fail", key(url))), "").unwrap();
        assert!(failed_lately(&dir, url));
        let _ = fs::remove_dir_all(&dir);
    }
}
