//! Copying and moving files, on a thread of their own so a big copy doesn't hold up the listing,
//! putting what's trashed back, and the desktop clipboard's files (Dolphin copies them as a list
//! of file:// links, and pastes that kind of list too).

use std::{
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
};

/// What a copy or move sends back: how far it has got, and when it's done, what went where and
/// what couldn't.
pub enum Progress {
    At(usize, usize, String),
    Done { moved: bool, done: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)> },
}

/// Copies (or moves, with `cut`) `items` into the folder `dest` on a thread of its own. A name
/// already there gets " (2)" and so on rather than being written over.
pub fn transfer(items: Vec<PathBuf>, dest: PathBuf, cut: bool) -> mpsc::Receiver<Progress> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut done, mut failed) = (Vec::new(), Vec::new());
        let n = items.len();
        for (i, src) in items.into_iter().enumerate() {
            let name = src.file_name().map(|s| s.to_os_string()).unwrap_or_default();
            let _ = tx.send(Progress::At(i + 1, n, name.to_string_lossy().into_owned()));
            if cut && src.parent() == Some(dest.as_path()) {
                continue; // already here
            }
            if src.is_dir() && dest.starts_with(&src) {
                failed.push((src, "a folder can't go inside itself".into()));
                continue;
            }
            let to = free_name(&dest, &name);
            let r = if cut { move_one(&src, &to) } else { copy_one(&src, &to) };
            match r {
                Ok(()) => done.push((src, to)),
                Err(e) => failed.push((src, e)),
            }
        }
        let _ = tx.send(Progress::Done { moved: cut, done, failed });
    });
    rx
}

/// `name` in `dir`, or the first of "name (2)", "name (3)"… that isn't there yet (before the
/// extension for a file: "notes (2).txt").
pub fn free_name(dir: &Path, name: &OsStr) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) if !name.to_string_lossy().starts_with('.') || s.to_string_lossy().contains('.') => (s.to_string_lossy().into_owned(), format!(".{}", e.to_string_lossy())),
        _ => (name.to_string_lossy().into_owned(), String::new()),
    };
    (2..)
        .map(|k| dir.join(format!("{stem} ({k}){ext}")))
        .find(|c| fs::symlink_metadata(c).is_err())
        .unwrap()
}

/// cp -a: folders and all, links as links, times and permissions kept.
fn copy_one(src: &Path, to: &Path) -> Result<(), String> {
    run(Command::new("cp").arg("-a").arg("--").arg(src).arg(to))
}

/// A rename when it's on the same disk; otherwise a copy, and the original removed once the copy
/// has worked.
fn move_one(src: &Path, to: &Path) -> Result<(), String> {
    match fs::rename(src, to) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_one(src, to)?;
            let gone = if fs::symlink_metadata(src).is_ok_and(|m| m.is_dir()) { fs::remove_dir_all(src) } else { fs::remove_file(src) };
            gone.map_err(|e| format!("copied, but the original stayed: {}", e.kind()))
        }
        Err(e) => Err(e.kind().to_string()),
    }
}

fn run(c: &mut Command) -> Result<(), String> {
    let o = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| e.kind().to_string())?;
    if o.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&o.stderr);
    let why = why.lines().find(|l| !l.trim().is_empty()).unwrap_or("it failed").trim();
    Err(why.rsplit(": ").next().unwrap_or(why).to_string())
}

/// Takes a file or folder back out of the trash to where it was. On Linux the trash keeps a
/// note of where each thing came from (the freedesktop trash in ~/.local/share/Trash, or a
/// disk's own .Trash-<uid>); on a Mac, Finder's ~/.Trash only has the name.
pub fn untrash(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(format!("something new is at {}", path.display()));
    }
    let name = path.file_name().ok_or("no name")?.to_os_string();
    if cfg!(target_os = "macos") {
        let p = crate::jump::home().join(".Trash").join(&name);
        return fs::rename(&p, path).map_err(|e| format!("it isn't in the trash any more ({})", e.kind()));
    }
    let uid = unsafe { libc::getuid() };
    let mut bins = vec![std::env::var_os("XDG_DATA_HOME").map_or_else(|| crate::jump::home().join(".local/share"), PathBuf::from).join("Trash")];
    bins.extend(path.ancestors().skip(1).flat_map(|a| [a.join(format!(".Trash-{uid}")), a.join(".Trash").join(uid.to_string())]));
    let want = encode(path);
    for bin in bins {
        let Ok(rd) = fs::read_dir(bin.join("info")) else { continue };
        // the newest note for this path, in case it was trashed more than once
        let mut best: Option<(String, PathBuf)> = None;
        for e in rd.flatten() {
            let Ok(text) = fs::read_to_string(e.path()) else { continue };
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(str::trim).unwrap_or("").to_string();
            let p = field("Path=");
            // a disk's own trash keeps paths from the disk's top
            let full = if p.starts_with('/') { p.clone() } else { format!("{}/{p}", encode(bin.parent().and_then(Path::parent).unwrap_or(Path::new("/"))).trim_end_matches('/')) };
            if full == want || p == want {
                let date = field("DeletionDate=");
                if best.as_ref().is_none_or(|b| date > b.0) {
                    best = Some((date, e.path()));
                }
            }
        }
        if let Some((_, info)) = best {
            let stored = info.file_stem().map(|s| s.to_os_string()).unwrap_or_default();
            let file = bin.join("files").join(&stored);
            fs::rename(&file, path).map_err(|e| e.kind().to_string())?;
            let _ = fs::remove_file(&info);
            return Ok(());
        }
    }
    Err("it isn't in the trash any more".into())
}

/// A path the way file:// links and the trash's notes write it: bytes outside a safe set as %XX.
pub fn encode(p: &Path) -> String {
    let mut out = String::new();
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// %XX back to bytes.
fn decode(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    PathBuf::from(OsStr::from_bytes(&out))
}

/// Files as the desktop's clipboard holds them: file:// links, one a line.
pub fn uri_list(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| format!("file://{}\r\n", encode(p))).collect()
}

/// The file:// links in a list, as paths.
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines().map(str::trim).filter(|l| !l.starts_with('#')).filter_map(|l| l.strip_prefix("file://")).map(|rest| decode(rest.strip_prefix("localhost").unwrap_or(rest))).collect()
}

/// Puts files on the desktop's clipboard, for Dolphin and the like to paste. Quietly does
/// nothing where that can't be done (a Mac, or no wl-copy or xclip).
pub fn clip_files(list: &str) {
    let tools: [(&str, &[&str]); 2] = [("wl-copy", &["--type", "text/uri-list"]), ("xclip", &["-selection", "clipboard", "-t", "text/uri-list", "-i"])];
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    for (cmd, args) in tools {
        if (cmd == "wl-copy") != wayland || cfg!(target_os = "macos") || !crate::platform::has(cmd) {
            continue;
        }
        if let Ok(mut c) = Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            if let Some(mut i) = c.stdin.take() {
                let _ = io::Write::write_all(&mut i, list.as_bytes());
            }
            let _ = c.wait();
        }
        return;
    }
}

/// The files on the desktop's clipboard, as a file:// list, if that's what it holds.
pub fn clipped_files() -> Option<String> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let out = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let types = Command::new("wl-paste").arg("--list-types").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        if !String::from_utf8_lossy(&types.stdout).lines().any(|t| t.trim() == "text/uri-list") {
            return None;
        }
        Command::new("wl-paste").args(["--no-newline", "--type", "text/uri-list"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?
    } else {
        Command::new("xclip").args(["-selection", "clipboard", "-t", "text/uri-list", "-o"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?
    };
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.success() && text.contains("file://")).then_some(text)
}

// ---------- marks, copy and paste, undo ----------

use crate::{App, Select};

/// Files copied (yy) or cut (dd), waiting to be pasted (pp), and the file list put on the
/// desktop's clipboard for them, to tell whether something else has been copied since.
pub struct Register {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
    pub clip: String,
}

/// What can be undone (ctrl z), newest last.
pub enum Undo {
    Trashed(Vec<PathBuf>),
    Moved(Vec<(PathBuf, PathBuf)>),
    Copied(Vec<PathBuf>),
    Renamed(PathBuf, PathBuf),
    Made(PathBuf),
}

/// A copy or move under way: what it's doing, and how far it's got.
pub struct Job {
    pub rx: mpsc::Receiver<Progress>,
    pub at: Option<(usize, usize, String)>,
    pub cut: bool,
    pub dest: PathBuf,
}

fn count(n: usize) -> String {
    format!("{n} item{}", if n == 1 { "" } else { "s" })
}

impl App {
    /// What an action on files is for: the marked ones, or else the one under the cursor.
    pub(crate) fn targets(&self) -> Vec<PathBuf> {
        if !self.marked.is_empty() {
            return self.marked.clone();
        }
        self.selected().map(|e| vec![e.path.clone()]).unwrap_or_default()
    }

    /// What a right-click on `path` acts on: every marked file when it's one of them.
    pub(crate) fn targets_for(&self, path: &Path) -> Vec<PathBuf> {
        if self.marked.iter().any(|p| p == path) { self.marked.clone() } else { vec![path.to_path_buf()] }
    }

    /// Marks the file under the cursor (or unmarks it) and moves down, like space in a file
    /// manager.
    pub(crate) fn toggle_mark(&mut self) {
        let Some(p) = self.selected().map(|e| e.path.clone()) else { return };
        match self.marked.iter().position(|m| *m == p) {
            Some(i) => {
                self.marked.remove(i);
            }
            None => self.marked.push(p),
        }
        self.step(1);
    }

    /// Marks everything here, or nothing when everything already is.
    pub(crate) fn mark_all(&mut self) {
        if self.marked.len() == self.entries.len() {
            self.marked.clear();
        } else {
            self.marked = self.entries.iter().map(|e| e.path.clone()).collect();
        }
    }

    /// yy and dd: the marked files (or the one under the cursor) wait to be pasted, and go on
    /// the desktop's clipboard as files, for Dolphin and the like.
    pub(crate) fn yank(&mut self, paths: Vec<PathBuf>, cut: bool) {
        if paths.is_empty() {
            return;
        }
        let clip = uri_list(&paths);
        clip_files(&clip);
        let what = match &paths[..] {
            [one] => one.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
            many => count(many.len()),
        };
        self.flash(format!("{} {what}; pp pastes {}", if cut { "cut" } else { "copied" }, if cut { "it here, moving it" } else { "a copy" }));
        self.register = Some(Register { paths, cut, clip });
        self.marked.clear();
    }

    /// pp: pastes into `dest` (the folder here, or one right-clicked). What lealand copied or cut
    /// goes, unless files have been copied somewhere else since (in Dolphin, say): then those.
    pub(crate) fn paste(&mut self, dest: PathBuf) {
        if self.job.is_some() {
            return self.flash("still busy with the last one");
        }
        let clipped = clipped_files();
        let (paths, cut) = match (&self.register, clipped) {
            (Some(r), Some(c)) if c.replace("\r\n", "\n").trim() != r.clip.replace("\r\n", "\n").trim() => (parse_uri_list(&c), false),
            (Some(r), _) => (r.paths.clone(), r.cut),
            (None, Some(c)) => (parse_uri_list(&c), false),
            (None, None) => return self.flash("nothing to paste: yy copies, dd cuts"),
        };
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| fs::symlink_metadata(p).is_ok()).collect();
        if paths.is_empty() {
            return self.flash("what was copied isn't there any more");
        }
        self.job = Some(Job { rx: transfer(paths, dest.clone(), cut), at: None, cut, dest });
    }

    /// Takes in how a copy or move is going, and when it's done, shows where things went.
    pub(crate) fn pump_job(&mut self) {
        let Some(job) = &mut self.job else { return };
        let mut finished = None;
        while let Ok(p) = job.rx.try_recv() {
            match p {
                Progress::At(i, n, name) => job.at = Some((i, n, name)),
                Progress::Done { moved, done, failed } => finished = Some((moved, done, failed)),
            }
        }
        let Some((moved, done, failed)) = finished else { return };
        let dest = self.job.take().map(|j| j.dest).unwrap_or_default();
        if moved && !done.is_empty() {
            self.register = None; // cut and pasted: it's moved now
        }
        let verb = if moved { "moved" } else { "copied" };
        let mut say = if done.is_empty() { format!("nothing {verb}") } else { format!("{verb} {}", count(done.len())) };
        if let Some((p, why)) = failed.first() {
            let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            say += &format!("; {name}: {why}");
            if failed.len() > 1 {
                say += &format!(" (and {} more)", failed.len() - 1);
            }
        }
        self.flash(say);
        for (from, to) in &done {
            self.forget_size(from);
            self.forget_size(to);
        }
        self.forget_size(&dest);
        if !done.is_empty() {
            self.undo.push(if moved { Undo::Moved(done.clone()) } else { Undo::Copied(done.iter().map(|d| d.1.clone()).collect()) });
        }
        // the folder here changed if things came into it or went out of it
        let here = self.dir.clone();
        if dest == here || done.iter().any(|(from, _)| from.parent() == Some(here.as_path())) {
            let first = done.iter().find(|(_, to)| to.parent() == Some(here.as_path())).and_then(|(_, to)| to.file_name()).map(|n| n.to_string_lossy().into_owned());
            self.reload(first.map_or(Select::Index(self.sel), Select::Name));
        }
    }

    /// Moves files to the desktop's trash, all at once, so ctrl z can put them back together.
    /// True when anything went.
    pub(crate) fn trash_many(&mut self, paths: Vec<PathBuf>) -> bool {
        let (mut gone, mut why) = (Vec::new(), None);
        for p in paths {
            match crate::platform::trash(&p) {
                Ok(()) => gone.push(p),
                Err(e) => why = Some(e),
            }
        }
        if let Some(e) = why {
            self.flash(format!("couldn't trash it: {e}"));
        }
        if gone.is_empty() {
            return false;
        }
        for p in &gone {
            self.forget_size(p);
            self.sizes.retain(|q, _| !q.starts_with(p));
            self.previews.1.remove(p);
            self.pictures.forget(p);
        }
        self.marked.retain(|m| !gone.contains(m));
        if self.msg.is_none() {
            let what = match &gone[..] {
                [one] => one.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
                many => count(many.len()),
            };
            self.flash(format!("trashed {what}; ctrl z puts it back"));
        }
        self.undo.push(Undo::Trashed(gone));
        self.reload(Select::Index(self.sel));
        true
    }

    /// ctrl z: undoes the last trash, move, copy, rename or new folder.
    pub(crate) fn undo_last(&mut self) {
        let Some(u) = self.undo.pop() else { return self.flash("nothing to undo") };
        let (say, errors, touched): (String, Vec<String>, Vec<PathBuf>) = match u {
            Undo::Trashed(paths) => {
                let errs: Vec<String> = paths.iter().filter_map(|p| untrash(p).err()).collect();
                (format!("put back {}", count(paths.len() - errs.len())), errs, paths)
            }
            Undo::Moved(pairs) => {
                // never onto something that has taken the old name since
                let errs: Vec<String> = pairs
                    .iter()
                    .filter_map(|(from, to)| if fs::symlink_metadata(from).is_ok() { Some(format!("{} is taken now", from.display())) } else { move_one(to, from).err() })
                    .collect();
                let touched = pairs.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).collect();
                (format!("moved {} back", count(pairs.len() - errs.len())), errs, touched)
            }
            Undo::Copied(copies) => {
                let errs: Vec<String> = copies.iter().filter_map(|c| crate::platform::trash(c).err()).collect();
                (format!("took the {} copied to the trash", count(copies.len() - errs.len())), errs, copies)
            }
            Undo::Renamed(from, to) => {
                let r = if fs::symlink_metadata(&from).is_ok() { Err("the old name is taken now".to_string()) } else { fs::rename(&to, &from).map_err(|e| e.kind().to_string()) };
                ("renamed it back".into(), r.err().into_iter().collect(), vec![from, to])
            }
            Undo::Made(dir) => {
                let r = fs::remove_dir(&dir).map_err(|_| "it isn't empty any more".to_string());
                ("took the new folder away".into(), r.err().into_iter().collect(), vec![dir])
            }
        };
        match errors.first() {
            Some(e) => self.flash(format!("{say}; {e}")),
            None => self.flash(say),
        }
        for p in &touched {
            self.forget_size(p);
        }
        let here = self.dir.clone();
        let name = touched.iter().find(|p| p.parent() == Some(here.as_path()) && fs::symlink_metadata(p).is_ok()).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        self.reload(name.map_or(Select::Index(self.sel), Select::Name));
    }

    /// The footer's word on marks and what's waiting to be pasted.
    pub(crate) fn file_hints(&self) -> Option<String> {
        if let Some(j) = &self.job {
            let verb = if j.cut { "moving" } else { "copying" };
            return Some(match &j.at {
                Some((i, n, name)) if *n > 1 => format!("{verb} {i} of {n}: {name}…"),
                Some((_, _, name)) => format!("{verb} {name}…"),
                None => format!("{verb}…"),
            });
        }
        if !self.marked.is_empty() {
            return Some(format!("{} marked  ·  yy copies  ·  dd cuts  ·  D trashes  ·  esc lets go", self.marked.len()));
        }
        let r = self.register.as_ref()?;
        let what = match &r.paths[..] {
            [one] => one.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
            many => count(many.len()),
        };
        Some(format!("{what} {}  ·  pp pastes {}", if r.cut { "cut" } else { "copied" }, if r.cut { "it here" } else { "a copy here" }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_names() {
        let dir = std::env::temp_dir().join(format!("lealand-names-{}", std::process::id()));
        fs::create_dir_all(dir.join("photos")).unwrap();
        fs::write(dir.join("notes.txt"), "").unwrap();
        fs::write(dir.join("notes (2).txt"), "").unwrap();
        fs::write(dir.join(".zshrc"), "").unwrap();
        assert_eq!(free_name(&dir, OsStr::new("new.txt")), dir.join("new.txt"));
        assert_eq!(free_name(&dir, OsStr::new("notes.txt")), dir.join("notes (3).txt"));
        assert_eq!(free_name(&dir, OsStr::new("photos")), dir.join("photos (2)"));
        assert_eq!(free_name(&dir, OsStr::new(".zshrc")), dir.join(".zshrc (2)"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_both_ways() {
        let paths = vec![PathBuf::from("/home/me/a b/ü.txt"), PathBuf::from("/tmp/x%y")];
        let list = uri_list(&paths);
        assert_eq!(list, "file:///home/me/a%20b/%C3%BC.txt\r\nfile:///tmp/x%25y\r\n");
        assert_eq!(parse_uri_list(&list), paths);
        assert_eq!(parse_uri_list("# from dolphin\nfile://localhost/etc/hosts\nhttps://x\n"), [PathBuf::from("/etc/hosts")]);
    }

    #[test]
    fn copies_moves_and_puts_back() {
        let root = std::env::temp_dir().join(format!("lealand-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (a, b) = (root.join("a"), root.join("b"));
        fs::create_dir_all(a.join("inner")).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("inner/x.txt"), "x").unwrap();
        fs::write(a.join("y.txt"), "y").unwrap();
        fs::write(b.join("y.txt"), "old").unwrap();
        let wait = |rx: mpsc::Receiver<Progress>| loop {
            if let Ok(Progress::Done { done, failed, .. }) = rx.recv() {
                break (done, failed);
            }
        };
        // a copy keeps both, and doesn't write over what's there
        let (done, failed) = wait(transfer(vec![a.join("inner"), a.join("y.txt")], b.clone(), false));
        assert!(failed.is_empty());
        assert_eq!(done[1].1, b.join("y (2).txt"));
        assert_eq!(fs::read_to_string(b.join("inner/x.txt")).unwrap(), "x");
        assert_eq!(fs::read_to_string(b.join("y.txt")).unwrap(), "old");
        // a move takes it away, and a folder can't go inside itself
        let (done, failed) = wait(transfer(vec![a.join("inner"), b.clone()], b.join("inner"), true));
        assert_eq!(done.len(), 1);
        assert!(!a.join("inner").exists() && b.join("inner/inner/x.txt").exists());
        assert_eq!(failed.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
