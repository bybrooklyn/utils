//! "Open with": the installed apps for a file's type, and the one you picked for that type.
//! On Linux they're the .desktop files; on macOS, the .app bundles in the usual folders.

use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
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

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

pub fn mime(file: &Path) -> String {
    let f = file.to_string_lossy();
    (if cfg!(target_os = "macos") { None } else { run("xdg-mime", &["query", "filetype", &f]) })
        .or_else(|| run("file", &["-b", "--mime-type", "--", &f]))
        .unwrap_or_else(|| "application/octet-stream".into())
}

fn dirs() -> Vec<PathBuf> {
    let home = super::jump::home();
    let data = env::var_os("XDG_DATA_DIRS").map_or("/usr/local/share:/usr/share".into(), |s| s.to_string_lossy().into_owned());
    let mut v = vec![home.join(".local/share/applications"), home.join(".local/share/flatpak/exports/share/applications")];
    v.extend(data.split(':').map(|d| Path::new(d).join("applications")));
    v.push("/var/lib/flatpak/exports/share/applications".into());
    v
}

/// Every app, the ones that say they handle `mime` first (the system default at the very top).
/// The number is how many of them handle it.
pub fn list(mime: &str, file: &Path) -> (Vec<App>, usize) {
    if cfg!(target_os = "macos") {
        return list_bundles(mime, file);
    }
    let default = run("xdg-mime", &["query", "default", mime]);
    let mut seen = HashSet::new();
    let mut all: Vec<App> = dirs()
        .iter()
        .flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".desktop") && seen.insert(e.file_name()))
        .filter_map(|e| parse(&e.path()))
        .collect();
    let family = format!("{}/*", mime.split('/').next().unwrap_or(""));
    let handles = |a: &App| a.mimes.iter().any(|m| m == mime || *m == family || (mime.starts_with("text/") && m == "text/plain"));
    let rank = |a: &App| {
        let is_default = default.as_deref() == a.path.file_name().and_then(|n| n.to_str());
        (!is_default, !handles(a), a.name.to_lowercase())
    };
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
