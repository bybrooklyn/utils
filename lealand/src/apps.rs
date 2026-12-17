//! "Open with": the installed apps for a file's type, and the one you picked for that type.
//! On Linux they're the .desktop files; on macOS, the .app bundles in the usual folders. A file's
//! type comes from the shared MIME database's file names, read here rather than by asking
//! xdg-mime, and each type knows what it's a kind of (TOML is a kind of plain text), so the
//! apps for plain text are offered for it too.

use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub generic: String,
    pub exec: String,
    pub terminal: bool,
    pub path: PathBuf,
    mimes: Vec<String>,
}

/// The shared MIME database: file names to types, and what each type is a kind of.
#[derive(Default)]
struct Db {
    literal: HashMap<String, (u32, String)>, // whole names, like Makefile
    ext: HashMap<String, (u32, String)>,     // what follows a dot, lowercase: rs, tar.gz
    ext_cs: HashMap<String, (u32, String)>,  // the same where case matters: C, H
    globs: Vec<(u32, String, String)>,       // anything else: weight, pattern, type
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
}

fn mime_dirs() -> Vec<PathBuf> {
    let home = super::jump::home();
    let data = env::var_os("XDG_DATA_DIRS").map_or("/usr/local/share:/usr/share".into(), |s| s.to_string_lossy().into_owned());
    let mut v = vec![env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from).join("mime")];
    v.extend(data.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("mime")));
    v
}

fn db() -> &'static Db {
    static DB: OnceLock<Db> = OnceLock::new();
    DB.get_or_init(|| {
        let mut d = Db::default();
        let better = |map: &mut HashMap<String, (u32, String)>, k: String, w: u32, m: &str| {
            if map.get(&k).is_none_or(|(old, _)| w > *old) {
                map.insert(k, (w, m.to_string()));
            }
        };
        // the user's own folder first; a type is taken from the first place that says it
        for dir in mime_dirs().iter().rev() {
            for line in fs::read_to_string(dir.join("globs2")).unwrap_or_default().lines() {
                if line.starts_with('#') {
                    continue;
                }
                let mut f = line.splitn(4, ':');
                let (Some(w), Some(m), Some(g)) = (f.next().and_then(|w| w.parse::<u32>().ok()), f.next(), f.next()) else { continue };
                let cs = f.next().is_some_and(|fl| fl.split(',').any(|x| x == "cs"));
                let wild = |s: &str| s.contains(['*', '?', '['] as [char; 3]);
                match g.strip_prefix("*.") {
                    Some(ext) if !wild(ext) && cs => better(&mut d.ext_cs, ext.to_string(), w, m),
                    Some(ext) if !wild(ext) => better(&mut d.ext, ext.to_lowercase(), w, m),
                    _ if !wild(g) && cs => better(&mut d.literal, g.to_string(), w, m),
                    _ if !wild(g) => better(&mut d.literal, g.to_lowercase(), w, m),
                    _ => d.globs.push((w, g.to_string(), m.to_string())),
                }
            }
            for line in fs::read_to_string(dir.join("subclasses")).unwrap_or_default().lines() {
                if let Some((child, parent)) = line.split_once(' ') {
                    let v = d.parents.entry(child.to_string()).or_default();
                    if !v.iter().any(|p| p == parent) {
                        v.push(parent.to_string());
                    }
                }
            }
            for line in fs::read_to_string(dir.join("aliases")).unwrap_or_default().lines() {
                if let Some((alias, canon)) = line.split_once(' ') {
                    d.aliases.insert(alias.to_string(), canon.to_string());
                }
            }
        }
        d
    })
}

/// The type's usual name, when it's one of the names it goes by.
pub fn canonical(m: &str) -> String {
    db().aliases.get(m).cloned().unwrap_or_else(|| m.to_string())
}

/// What a type is a kind of, nearest first: application/toml is text/plain, image/svg+xml is
/// application/xml and then text/plain. Every text/ type is plain text; nothing counts as the
/// catch-all application/octet-stream.
pub fn ancestors(m: &str) -> Vec<String> {
    let d = db();
    let mut out: Vec<String> = Vec::new();
    let mut queue = vec![canonical(m)];
    while let Some(t) = queue.pop() {
        for p in d.parents.get(&t).into_iter().flatten() {
            let p = canonical(p);
            if p != "application/octet-stream" && p != canonical(m) && !out.contains(&p) {
                out.push(p.clone());
                queue.insert(0, p);
            }
        }
    }
    if m.starts_with("text/") && m != "text/plain" && !out.iter().any(|p| p == "text/plain") {
        out.push("text/plain".into());
    }
    out
}

/// A shell-style pattern with * and ? (and [abc]) against a name.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob(&p[1..], &s[1..]),
        (Some(b'['), Some(c)) => match p.iter().position(|&b| b == b']') {
            Some(end) => p[1..end].contains(c) && glob(&p[end + 1..], &s[1..]),
            None => false,
        },
        (Some(a), Some(b)) => a == b && glob(&p[1..], &s[1..]),
        _ => false,
    }
}

/// A file's type by its name, from the MIME database; None when the name doesn't say.
fn by_name(name: &str) -> Option<String> {
    let d = db();
    let lower = name.to_lowercase();
    if let Some((_, m)) = d.literal.get(name).or_else(|| d.literal.get(&lower)) {
        return Some(m.clone());
    }
    // the longest ending that's known: .tar.gz before .gz
    for (i, _) in name.match_indices('.') {
        if let Some((_, m)) = d.ext_cs.get(&name[i + 1..]).or_else(|| d.ext.get(&lower[i + 1..])) {
            return Some(m.clone());
        }
    }
    d.globs.iter().filter(|(_, g, _)| glob(g.as_bytes(), name.as_bytes()) || glob(g.to_lowercase().as_bytes(), lower.as_bytes())).max_by_key(|(w, g, _)| (*w, g.len())).map(|(_, _, m)| m.clone())
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// A file's type: inode/directory for a folder, or what the desktop says (xdg-mime, which also
/// looks inside: a script that runs python3 is text/x-python3), or else by its name from the
/// MIME database, or by what file(1) finds in it.
pub fn mime(file: &Path) -> String {
    if file.is_dir() {
        return "inode/directory".into();
    }
    let f = file.to_string_lossy();
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let desktop = if cfg!(target_os = "macos") { None } else { run("xdg-mime", &["query", "filetype", &f]) };
    desktop
        .or_else(|| if cfg!(target_os = "macos") { None } else { by_name(&name) })
        .or_else(|| run("file", &["-b", "--mime-type", "--", &f]))
        .map(|m| canonical(&m))
        .unwrap_or_else(|| "application/octet-stream".into())
}

/// The apps lists (mimeapps.list) say for types: the default for each, and apps added to them.
/// The user's own files come first; the first to name a default wins.
struct Lists {
    defaults: HashMap<String, Vec<String>>,
    added: HashMap<String, Vec<String>>,
}

fn lists() -> Lists {
    let home = super::jump::home();
    let config = env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let data = env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let mut files: Vec<PathBuf> = desktop.split(':').filter(|d| !d.is_empty()).map(|d| config.join(format!("{d}-mimeapps.list"))).collect();
    files.extend([config.join("mimeapps.list"), "/etc/xdg/mimeapps.list".into(), data.join("applications/mimeapps.list"), "/usr/share/applications/mimeapps.list".into()]);
    let (mut defaults, mut added): (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) = Default::default();
    for f in files {
        let mut section = String::new();
        for line in fs::read_to_string(f).unwrap_or_default().lines() {
            if line.starts_with('[') {
                section = line.to_string();
                continue;
            }
            let Some((m, ids)) = line.split_once('=') else { continue };
            let ids = ids.split(';').filter(|i| !i.is_empty()).map(String::from);
            match section.as_str() {
                "[Default Applications]" => {
                    defaults.entry(canonical(m.trim())).or_insert_with(|| ids.collect());
                }
                "[Added Associations]" => added.entry(canonical(m.trim())).or_default().extend(ids),
                _ => {}
            }
        }
    }
    Lists { defaults, added }
}

/// Every app's .desktop file, read once a minute at most.
fn all_apps() -> Vec<App> {
    static CACHE: Mutex<Option<(Instant, Vec<App>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((_, apps)) = c.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) {
        return apps.clone();
    }
    let mut seen = HashSet::new();
    let apps: Vec<App> = dirs()
        .iter()
        .flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".desktop") && seen.insert(e.file_name()))
        .filter_map(|e| parse(&e.path()))
        .collect();
    *c = Some((Instant::now(), apps.clone()));
    apps
}

fn dirs() -> Vec<PathBuf> {
    let home = super::jump::home();
    let data = env::var_os("XDG_DATA_DIRS").map_or("/usr/local/share:/usr/share".into(), |s| s.to_string_lossy().into_owned());
    let data_home = env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
    let mut v = vec![data_home.join("applications"), home.join(".local/share/flatpak/exports/share/applications")];
    v.extend(data.split(':').map(|d| Path::new(d).join("applications")));
    v.push("/var/lib/flatpak/exports/share/applications".into());
    v
}

/// Every app, the ones made for `mime` first (the system default at the very top). An app is
/// made for it when it says it handles the type, something the type is a kind of (an editor for
/// plain text handles TOML), or the whole family (image/*), or when mimeapps.list adds it. The
/// number is how many of them handle it.
pub fn list(mime: &str, file: &Path) -> (Vec<App>, usize) {
    if cfg!(target_os = "macos") {
        return list_bundles(mime, file);
    }
    let mime = canonical(mime);
    let mut kinds = vec![mime.clone()];
    kinds.extend(ancestors(&mime));
    let family = format!("{}/*", mime.split('/').next().unwrap_or(""));
    let l = lists();
    let id = |a: &App| a.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let added: HashSet<String> = kinds.iter().flat_map(|k| l.added.get(k).into_iter().flatten().cloned()).collect();
    let handles = |a: &App| added.contains(&id(a)) || a.mimes.iter().any(|m| *m == family || kinds.contains(&canonical(m)));
    let mut all = all_apps();
    // the default for this type, or the nearest kind it is that has one, among apps that are here
    let default = kinds
        .iter()
        .flat_map(|k| l.defaults.get(k).into_iter().flatten())
        .find(|d| all.iter().any(|a| id(a) == **d))
        .cloned()
        .or_else(|| run("xdg-mime", &["query", "default", &mime]));
    let rank = |a: &App| (default.as_deref() != Some(id(a).as_str()), !handles(a), a.name.to_lowercase());
    all.sort_by_cached_key(rank);
    let n = all.iter().filter(|a| handles(a)).count();
    (all, n)
}

/// macOS: the default app (whatever `open` picks), then the .app bundles whose Info.plist names
/// this file's extension or type, then the rest.
fn list_bundles(mime: &str, file: &Path) -> (Vec<App>, usize) {
    let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut all: Vec<(bool, App)> = super::platform::app_dirs()
        .iter()
        .flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "app") && seen.insert(p.file_name().map(|n| n.to_os_string())))
        .filter_map(|p| {
            let app = parse(&p)?;
            // the plist is usually XML; a binary one just doesn't get ranked
            let plist = fs::read_to_string(p.join("Contents/Info.plist")).unwrap_or_default().to_lowercase();
            let says = |s: &str| !s.is_empty() && plist.contains(&format!("<string>{s}</string>"));
            Some((says(&ext) || says(mime), app))
        })
        .collect();
    all.sort_by_cached_key(|(handles, a)| (!handles, a.name.to_lowercase()));
    let n = all.iter().filter(|(h, _)| *h).count() + 1;
    let mut v = vec![default_app()];
    v.extend(all.into_iter().map(|(_, a)| a));
    (v, n)
}

/// The app `open` would pick on its own, as a row in the picker.
fn default_app() -> App {
    App { name: "Default app".into(), generic: "whatever macOS opens it with".into(), exec: String::new(), terminal: false, path: PathBuf::new(), mimes: Vec::new() }
}

pub fn parse(path: &Path) -> Option<App> {
    if cfg!(target_os = "macos") {
        if path.as_os_str().is_empty() {
            return Some(default_app());
        }
        let name = path.file_stem()?.to_string_lossy().into_owned();
        return path.is_dir().then(|| App { name, generic: String::new(), exec: String::new(), terminal: false, path: path.to_path_buf(), mimes: Vec::new() });
    }
    let text = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let (mut name, mut generic, mut exec, mut terminal, mut mimes) = (None, String::new(), None, false, Vec::new());
    for line in text.lines() {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        let Some((k, v)) = line.split_once('=').filter(|_| in_entry) else { continue };
        match k.trim() {
            "Name" => name = Some(v.to_string()),
            "GenericName" => generic = v.to_string(),
            "Exec" => exec = Some(v.to_string()),
            "Terminal" => terminal = v == "true",
            "MimeType" => mimes = v.split(';').filter(|m| !m.is_empty()).map(String::from).collect(),
            "NoDisplay" | "Hidden" if v == "true" => return None,
            "Type" if v != "Application" => return None,
            _ => {}
        }
    }
    Some(App { name: name?, generic, exec: exec?, terminal, path: path.to_path_buf(), mimes })
}

/// The app's Exec line with the file filled in.
pub fn command(app: &App, file: &Path) -> Command {
    if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        if !app.path.as_os_str().is_empty() {
            c.arg("-a").arg(&app.path);
        }
        c.arg(file); // always absolute, so it can't be taken for an option
        return c;
    }
    let f = file.to_string_lossy();
    let mut placed = false;
    let mut args: Vec<String> = Vec::new();
    for w in words(&app.exec) {
        if ["%i", "%c", "%k", "@@", "@@u", "@@f"].contains(&w.as_str()) {
            continue;
        }
        let mut s = w.replace("%%", "\0");
        for code in ["%f", "%F", "%u", "%U"] {
            if s.contains(code) {
                s = s.replace(code, &f);
                placed = true;
            }
        }
        args.push(s.replace('\0', "%"));
    }
    if !placed {
        args.push(f.into_owned());
    }
    let mut c = Command::new(&args[0]);
    c.args(&args[1..]);
    c
}

fn words(s: &str) -> Vec<String> {
    let (mut v, mut cur, mut quoted, mut escaped, mut any) = (Vec::new(), String::new(), false, false, false);
    for c in s.chars() {
        match c {
            _ if escaped => {
                cur.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    v.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        v.push(cur);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_what_they_are_kinds_of() {
        if !Path::new("/usr/share/mime/globs2").exists() {
            return; // no shared MIME database here (macOS)
        }
        assert_eq!(by_name("main.rs").as_deref(), Some("text/rust"));
        assert_eq!(by_name("Cargo.toml").as_deref(), Some("application/toml"));
        assert_eq!(by_name("README.md").as_deref(), Some("text/markdown")); // not the Mega Drive ROM, which weighs less
        assert_eq!(by_name("x.tar.gz").as_deref(), Some("application/x-compressed-tar"));
        assert_eq!(by_name("PHOTO.JPG").as_deref(), Some("image/jpeg"));
        assert_eq!(by_name("Makefile").as_deref(), Some("text/x-makefile"));
        assert!(ancestors("application/toml").contains(&"text/plain".to_string()));
        assert!(ancestors("text/rust").contains(&"text/plain".to_string()));
        let svg = ancestors("image/svg+xml");
        assert_eq!(svg.first().map(String::as_str), Some("application/xml"));
        assert!(svg.contains(&"text/plain".to_string()));
        assert!(!ancestors("image/png").iter().any(|a| a == "application/octet-stream"));
    }

    #[test]
    fn globs() {
        assert!(glob(b"*.rs", b"main.rs"));
        assert!(glob(b"README*", b"README.txt"));
        assert!(glob(b"*.[ch]", b"x.h"));
        assert!(!glob(b"*.rs", b"main.rsx"));
        assert!(glob(b"?akefile", b"Makefile"));
    }
}

#[cfg(test)]
mod compare {
    /// LEALAND_DIRS=~/utils:~/coding cargo test --release -- --ignored --nocapture against_xdg
    #[test]
    #[ignore]
    fn against_xdg() {
        let dirs = std::env::var("LEALAND_DIRS").unwrap_or_default();
        let (mut n, mut bad) = (0, 0);
        for d in dirs.split(':').filter(|d| !d.is_empty()) {
            for e in ignore::WalkBuilder::new(d).max_depth(Some(4)).build().flatten().filter(|e| e.file_type().is_some_and(|t| t.is_file())).take(400) {
                let p = e.path();
                let ours = super::mime(p);
                let xdg = super::run("xdg-mime", &["query", "filetype", &p.to_string_lossy()]).map(|m| super::canonical(&m)).unwrap_or_default();
                n += 1;
                if ours != xdg {
                    bad += 1;
                    println!("{ours:<32} {xdg:<32} {}", p.display());
                }
            }
        }
        println!("{bad} of {n} differ");
    }
}
