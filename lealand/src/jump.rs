//! `/` jump: every directory under ~ (cached, refreshed in the background) ranked by how well its name
//! matches what you typed, typos included, and by how often and how recently you went there.

use ignore::{WalkBuilder, WalkState, overrides::OverrideBuilder};
use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const STALE: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub struct Index {
    dirs: RwLock<Vec<(PathBuf, String)>>, // path, lowercase name
    frec: RwLock<HashMap<PathBuf, f64>>,
    pub ready: AtomicBool,
}

pub fn home() -> PathBuf {
    env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    env::var_os(var).map_or_else(|| home().join(fallback), PathBuf::from).join("lealand")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Same line the zsh chpwd hook writes: "<unix time> <path>".
pub fn record(dir: &Path) {
    let data = xdg("XDG_DATA_HOME", ".local/share");
    let _ = fs::create_dir_all(&data);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(data.join("visits")) {
        let _ = writeln!(f, "{} {}", now(), dir.display());
    }
}

/// Loads everything on a background thread so the listing never waits for it.
/// `skip` is jump.skip from lealand.toml: folders the index leaves out.
pub fn start(skip: Vec<String>) -> Arc<Index> {
    let ix = Arc::new(Index::default());
    let i = ix.clone();
    thread::spawn(move || {
        *i.frec.write().unwrap() = frecency();
        let file = xdg("XDG_CACHE_HOME", ".cache").join("dirs-v2"); // v2: the shallower index
        if let Ok(s) = fs::read_to_string(&file) {
            *i.dirs.write().unwrap() = s.lines().map(|l| named(l.into())).collect();
            i.ready.store(true, Ordering::Relaxed);
        }
        let age = fs::metadata(&file).and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default());
        if age.map_or(true, |a| a > STALE) {
            let dirs = walk(&skip);
            let _ = fs::create_dir_all(file.parent().unwrap());
            let tmp = file.with_extension("tmp");
            let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &file);
            }
            *i.dirs.write().unwrap() = dirs.into_iter().map(named).collect();
        }
        i.ready.store(true, Ordering::Relaxed);
    });
    ix
}

fn named(p: PathBuf) -> (PathBuf, String) {
    let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
    (p, name)
}

/// How deep the index goes. Past these it is mostly noise you never jump to: a kernel tree's
/// drivers, an album per artist, a game's data files.
const MAX_DEPTH: usize = 6;
const IN_REPO: usize = 2; // levels below a git repo's root (lealand/src, website/src/data)
const MEDIA: [&str; 3] = ["Music", "Videos", "My Games"]; // one level: the artist, not the album

fn walk(skip: &[String]) -> Vec<PathBuf> {
    let home = home();
    let mut ov = OverrideBuilder::new(&home);
    for g in skip {
        ov.add(&format!("!{g}")).unwrap();
    }
    let config = home.join(".config");
    let media: Vec<PathBuf> = MEDIA.iter().map(|m| home.join(m)).collect();
    let repos: Arc<RwLock<Vec<PathBuf>>> = Arc::default();
    let (h, repos_ref) = (home.clone(), repos.clone());
    let out = Mutex::new(Vec::new());
    let out_ref = &out;
    // hidden folders are skipped like tokei does, except ~/.config, which you do go into
    WalkBuilder::new(&home)
        .add(home.join(".config"))
        .overrides(ov.build().unwrap())
        .max_depth(Some(MAX_DEPTH))
        .filter_entry(move |e| {
            let p = e.path();
            if !e.file_type().is_some_and(|t| t.is_dir()) {
                return false;
            }
            // ~/.config/app/part, no deeper: below that it's mostly browser and Electron caches
            if p.strip_prefix(&config).is_ok_and(|rest| rest.components().count() > 2) {
                return false;
            }
            if media.iter().any(|m| p.strip_prefix(m).is_ok_and(|rest| rest.components().count() > 1)) {
                return false;
            }
            let inside = repos_ref.read().unwrap().iter().find(|r| p.starts_with(r)).map(|r| p.strip_prefix(r).map_or(0, |x| x.components().count()));
            if inside.is_some_and(|d| d > IN_REPO) {
                return false;
            }
            if inside.is_none() && p != h && p.join(".git").exists() {
                repos_ref.write().unwrap().push(p.to_path_buf());
            }
            true
        })
        .threads(thread::available_parallelism().map_or(8, |n| n.get()))
        .build_parallel()
        .run(|| {
            Box::new(move |e| {
                if let Ok(e) = e {
                    out_ref.lock().unwrap().push(e.into_path());
                }
                WalkState::Continue
            })
        });
    out.into_inner().unwrap()
}

/// Each visit counts for more the more recent it is, like zoxide.
fn frecency() -> HashMap<PathBuf, f64> {
    let file = xdg("XDG_DATA_HOME", ".local/share").join("visits");
    if !file.exists() {
        seed(&file);
    }
    let text = fs::read_to_string(&file).unwrap_or_default();
    let now = now();
    let mut m = HashMap::new();
    let mut keep = String::new();
    for line in text.lines() {
        let Some((ts, path)) = line.split_once(' ') else { continue };
        let age = now.saturating_sub(ts.parse().unwrap_or(0));
        let w = match age {
            0..3600 => 4.0,
            3600..86400 => 2.0,
            86400..604800 => 1.0,
            604800..7776000 => 0.25,
            _ => continue,
        };
        *m.entry(PathBuf::from(path)).or_insert(0.0) += w;
        keep += line;
        keep.push('\n');
    }
    if text.len() > 4 << 20 {
        let _ = fs::write(&file, keep); // drop visits older than 90 days once the log gets big
    }
    m
}

/// First run: learn from the cd's in ~/.zsh_history. Only absolute and ~ paths can be placed, since
/// the history doesn't say where a relative cd started; those are tried against ~.
fn seed(file: &Path) {
    let hist = fs::read(home().join(".zsh_history")).unwrap_or_default();
    let mut out = String::new();
    for line in String::from_utf8_lossy(&hist).lines() {
        let (ts, cmd) = match line.strip_prefix(": ").and_then(|l| l.split_once(';')) {
            Some((meta, cmd)) => (meta.split(':').next().unwrap_or("0").trim(), cmd),
            None => ("0", line),
        };
        let Some(arg) = cmd.trim().strip_prefix("cd ") else { continue };
        let arg = arg.trim().trim_matches(['"', '\'']);
        if arg.starts_with('-') || arg.starts_with("..") {
            continue;
        }
        let p = match arg.strip_prefix('~') {
            Some(rest) => home().join(rest.trim_start_matches('/')),
            None if arg.starts_with('/') => arg.into(),
            None => home().join(arg),
        };
        if let Ok(p) = fs::canonicalize(p)
            && p.is_dir() {
                out += &format!("{ts} {}\n", p.display());
            }
    }
    let _ = fs::create_dir_all(file.parent().unwrap());
    let _ = fs::write(file, out);
}

impl Index {
    /// Places you've been, and folders in the index.
    pub fn counts(&self) -> (usize, usize) {
        (self.frec.read().unwrap().len(), self.dirs.read().unwrap().len())
    }

    /// Best directories for `q`, best first. `local` are the folders in the current directory, which
    /// count even when they're hidden or ignored.
    pub fn search(&self, q: &str, cwd: &Path, local: &[PathBuf]) -> Vec<PathBuf> {
        let q = q.to_lowercase();
        let q = q.trim_start_matches('.');
        let frec = self.frec.read().unwrap();
        let dirs = self.dirs.read().unwrap();
        let home = home();
        let mut best: HashMap<&Path, f64> = HashMap::new();
        let local: Vec<_> = local.iter().map(|p| named(p.clone())).collect();
        let frec_named: Vec<_> = frec.keys().map(|p| named(p.clone())).collect();
        // nothing typed: only the places you go
        let (local, dirs): (&[_], &[_]) = if q.is_empty() { (&[], &[]) } else { (&local, &dirs) };
        for (p, name) in local.iter().chain(&frec_named).chain(dirs.iter()) {
            if best.contains_key(p.as_path()) || p == cwd {
                continue;
            }
            let s = if q.is_empty() { 1.0 } else { score(q, name.trim_start_matches('.')) };
            if s <= 0.0 {
                continue;
            }
            // how good the match is decides first; among equally good ones, the places you go, the
            // folders right here and the shallow ones win
            let f = frec.get(p).map_or(0.0, |f| (1.0 + f).ln() * 8.0).min(30.0);
            let near = if p.parent() == Some(cwd) { 12.0 } else { 0.0 };
            let rel = p.strip_prefix(&home).unwrap_or(p);
            let media = if MEDIA.iter().any(|m| rel.starts_with(m) && rel != Path::new(m)) { 10.0 } else { 0.0 };
            best.insert(p, s + f + near - media - rel.components().count() as f64 * 4.0);
        }
        let mut v: Vec<_> = best.into_iter().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v.into_iter().map(|(p, _)| p.to_path_buf()).filter(|p| p.is_dir()).take(8).collect()
    }
}

/// How well a typed query matches a folder name; 0 means not at all.
fn score(q: &str, name: &str) -> f64 {
    if name == q {
        return 100.0;
    }
    if let Some(rest) = name.strip_prefix(q) {
        // "ups" is a whole word of "ups-guard", only the start of "upscale"
        let word = if rest.starts_with(['-', '_', '.', ' ']) { 4.0 } else { 0.0 };
        return 88.0 + word - (rest.len() as f64).min(20.0) * 0.4;
    }
    let n = q.chars().count();
    if n < 2 {
        return 0.0; // one letter only finds names that start with it
    }
    // the start of a later word: "pierce" in "heaven-pierce-her"
    if let Some(i) = name.match_indices(q).map(|(i, _)| i).find(|&i| !name.as_bytes()[i - 1].is_ascii_alphanumeric()) {
        return 62.0 - (name.len() - i - n).min(20) as f64 * 0.3;
    }
    if n >= 3 && name.contains(q) {
        return 45.0;
    }
    // typos have to get the first letter right; this also keeps the slow check off most names
    let (qc, nc): (Vec<char>, Vec<char>) = (q.chars().collect(), name.chars().collect());
    if n < 3 || nc.first() != qc.first() {
        return 0.0;
    }
    let max = if n >= 7 { 2 } else if n >= 4 { 1 } else { 0 };
    // typed the start of the name with a typo, or the whole name with one
    let d = (n - 1..=n + 1).filter(|&l| l <= nc.len()).map(|l| typos(&qc, &nc[..l])).chain([typos(&qc, &nc)]).min();
    if let Some(d) = d.filter(|&d| d <= max && max > 0) {
        return 50.0 - 12.0 * d as f64;
    }
    // skipped letters, close together: "dwnlds" for "downloads", not "novean" in "ni no kuni ii"
    let mut it = nc.iter().enumerate();
    let mut last = 0;
    for c in &qc {
        match it.find(|(_, x)| *x == c) {
            Some((i, _)) => last = i,
            None => return 0.0,
        }
    }
    if last < n * 2 { 20.0 } else { 0.0 }
}

/// Edits between two words, where swapping two neighbouring letters counts as one.
fn typos(a: &[char], b: &[char]) -> usize {
    let w = b.len() + 1;
    let mut d: Vec<usize> = (0..(a.len() + 1) * w).map(|k| if k < w { k } else if k % w == 0 { k / w } else { 0 }).collect();
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1).min(d[i * w + j - 1] + 1).min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
        }
    }
    d[a.len() * w + b.len()]
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn matches() {
        assert!(score("dow", "downloads") > score("dow", "shadow"));
        assert!(score("dwonlods", "downloads") > 0.0);
        assert!(score("utls", "utils") > 0.0);
        assert_eq!(score("xyz", "downloads"), 0.0);
        assert!(score("ups", "ups-guard") > score("ups", "upscale"));
        assert_eq!(score("novean", "ni no kuni ii - revenant kingdom"), 0.0);
        assert_eq!(score("lealand", "ultrakill_ encores i (original game soundtrack)"), 0.0);
        assert!(score("dwnlds", "downloads") > 0.0);
        assert!(score("util", "utils") > score("util", "ut"));
    }

    /// cargo test --release -- --ignored --nocapture
    #[test]
    #[ignore]
    fn speed() {
        let ix = super::start(crate::config::SKIP.map(String::from).to_vec());
        while !ix.ready.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for q in ["d", "dw", "dwo", "dwon", "dwonl", "dwonlo", "dwonlod", "dwonlods", "utls", "ups"] {
            let t = std::time::Instant::now();
            let hits = ix.search(q, std::path::Path::new("/tmp"), &[]);
            println!("{q:<10} {:>6.1} ms  {:?}", t.elapsed().as_secs_f64() * 1000.0, hits.first());
        }
    }
}

#[cfg(test)]
mod probe {
    /// cargo test --release -- --ignored --nocapture probe
    #[test]
    #[ignore]
    fn probe() {
        let ix = super::start(crate::config::SKIP.map(String::from).to_vec());
        while !ix.ready.load(std::sync::atomic::Ordering::Relaxed) { std::thread::sleep(std::time::Duration::from_millis(10)); }
        let cwd = std::path::PathBuf::from("/tmp");
        for q in ["l","le","lea","lealand","s","src","nov","novean","co","conf","config","zs","down","dwnlds","pic","doc","docs","ut","util","utils","dat","data","st","steam","gh","ghostty","vfios","mods"] {
            let t = std::time::Instant::now();
            let hits = ix.search(q, &cwd, &[]);
            println!("{q:<8} {:>4.1}ms {:?}", t.elapsed().as_secs_f64()*1000.0, hits.iter().take(5).map(|p| p.strip_prefix(super::home()).unwrap_or(p).display().to_string()).collect::<Vec<_>>());
        }
    }
}
