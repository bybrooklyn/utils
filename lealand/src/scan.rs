//! Reading folders and adding up how big they are, on threads of their own, so the listing never
//! waits on the disk: not for /usr/bin's four thousand programs, a slow mount, or the total size
//! of everything under ~.

use crate::{config::Hidden, platform};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
    pub hidden: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub link: Option<String>,
    pub exec: bool, // a real program: a binary or a #! script with its exec bit set, not just any file with the bit
    pub flags: String, // the last column, which only says something when a file is unusual for its folder
}

/// A folder's entries, the way the listing shows them: folders first, then files, dotfiles after
/// them (or mixed in, or left out, as lealand.toml says), file2 before file10.
pub fn read(dir: &Path, hidden: Hidden) -> io::Result<Vec<Entry>> {
    let found: Vec<fs::DirEntry> = fs::read_dir(dir)?.flatten().collect();
    let me = unsafe { libc::getuid() };
    // judged against the folder: in /usr/bin everything is root's and read-only, so nothing is
    let (dir_uid, dir_writable) = fs::metadata(dir).map_or((me, true), |m| (m.uid(), if m.uid() == me { m.mode() & 0o200 != 0 } else { m.mode() & 0o002 != 0 }));
    let one = |d: &fs::DirEntry| -> Option<(Entry, u32, u32, bool)> {
        let lmeta = d.metadata().ok()?;
        let path = d.path();
        let link = lmeta.is_symlink().then(|| fs::read_link(&path).map(|t| t.display().to_string()).unwrap_or_default());
        let followed = if link.is_some() { fs::metadata(&path).ok() } else { None };
        let broken = link.is_some() && followed.is_none();
        let meta = followed.unwrap_or(lmeta);
        let name = d.file_name().to_string_lossy().into_owned();
        let e = Entry {
            hidden: name.starts_with('.'),
            dir: meta.is_dir(),
            size: meta.len(),
            mtime: meta.modified().ok(),
            exec: meta.is_file() && meta.mode() & 0o111 != 0 && platform::runnable(&path),
            name,
            path,
            link,
            flags: String::new(),
        };
        Some((e, meta.mode(), meta.uid(), broken))
    };
    // a big folder is shared out between threads: it's a stat or two, and an open for programs, each
    let mut v: Vec<(Entry, u32, u32, bool)> = if found.len() > 512 {
        let n = thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        let one = &one;
        thread::scope(|s| {
            let parts: Vec<_> = found.chunks(found.len().div_ceil(n)).map(|c| s.spawn(move || c.iter().filter_map(one).collect::<Vec<_>>())).collect();
            parts.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        })
    } else {
        found.iter().filter_map(one).collect()
    };
    let mut users = HashMap::new();
    for (e, mode, uid, broken) in &mut v {
        e.flags = flags(*mode, *uid, e.exec, *broken, me, dir_uid, dir_writable, &mut users);
    }
    let mut v: Vec<Entry> = v.into_iter().map(|t| t.0).collect();
    match hidden {
        Hidden::Dim => v.sort_by(|a, b| (!a.dir, a.hidden).cmp(&(!b.dir, b.hidden)).then_with(|| natural(&a.name, &b.name))),
        Hidden::Hide => {
            v.retain(|e| !e.hidden);
            v.sort_by(|a, b| (!a.dir).cmp(&!b.dir).then_with(|| natural(&a.name, &b.name)));
        }
        Hidden::Show => v.sort_by(|a, b| (!a.dir).cmp(&!b.dir).then_with(|| natural(a.name.trim_start_matches('.'), b.name.trim_start_matches('.')))),
    }
    Ok(v)
}

/// The column that only says something when a file is unusual for the folder it's in.
#[allow(clippy::too_many_arguments)]
fn flags(mode: u32, uid: u32, exec: bool, broken: bool, me: u32, dir_uid: u32, dir_writable: bool, users: &mut HashMap<u32, String>) -> String {
    let mut f = Vec::new();
    if broken {
        f.push("broken link".to_string());
    }
    if uid != me && uid != dir_uid {
        f.push(users.entry(uid).or_insert_with(|| user_name(uid)).clone());
    }
    if exec {
        f.push("exec".into());
    }
    if uid == me && mode & 0o077 == 0 {
        f.push("private".into());
    }
    let writable = if uid == me { mode & 0o200 != 0 } else { mode & 0o002 != 0 };
    if !writable && dir_writable && me != 0 {
        f.push("read-only".into());
    }
    if mode & 0o002 != 0 && mode & 0o1000 == 0 && mode & 0o170000 != 0o120000 {
        f.push("world-writable".into());
    }
    f.join(", ")
}

/// A user's login name (getpwuid_r, since two threads may ask at once), or the number.
fn user_name(uid: u32) -> String {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let ok = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) } == 0 && !out.is_null();
    if ok { unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }.to_string_lossy().into_owned() } else { uid.to_string() }
}

/// file2 before file10, case ignored.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let num = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s.trim_start_matches('0').to_string()
                };
                let (s, t) = (num(&mut x), num(&mut y));
                let o = s.len().cmp(&t.len()).then(s.cmp(&t));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

// ---------- the lister ----------

/// A folder read on the lister's thread, for the request numbered `id`.
pub struct Listing {
    pub id: u64,
    pub dir: PathBuf,
    pub entries: io::Result<Vec<Entry>>,
}

/// Reads folders on a thread of its own. Only the newest request matters: older ones still
/// waiting are skipped, and answers to them are dropped.
pub struct Lister {
    tx: mpsc::Sender<(u64, PathBuf, Hidden)>,
    rx: mpsc::Receiver<Listing>,
    next: u64,
}

impl Lister {
    pub fn new() -> Self {
        let (tx, jobs) = mpsc::channel::<(u64, PathBuf, Hidden)>();
        let (done, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                while let Ok(newer) = jobs.try_recv() {
                    job = newer;
                }
                let (id, dir, hidden) = job;
                let entries = read(&dir, hidden);
                if done.send(Listing { id, dir, entries }).is_err() {
                    return;
                }
            }
        });
        Lister { tx, rx, next: 0 }
    }

    /// Asks for a folder; the number says which answer is the one.
    pub fn ask(&mut self, dir: &Path, hidden: Hidden) -> u64 {
        self.next += 1;
        let _ = self.tx.send((self.next, dir.to_path_buf(), hidden));
        self.next
    }

    /// The answer to `id`, waiting at most `wait` for it.
    pub fn answer(&self, id: u64, wait: Duration) -> Option<Listing> {
        let until = std::time::Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(l) if l.id == id => return Some(l),
                Ok(_) => continue, // an older one, already given up on
                Err(_) => return None,
            }
        }
    }
}

// ---------- folder sizes ----------

/// What the size walks find out.
pub enum Size {
    /// How many things are in a folder; None when it can't be read.
    Count(PathBuf, Option<usize>),
    /// Everything under a folder added up: bytes and files. None for /proc and the like, whose
    /// sizes aren't real.
    Total(PathBuf, Option<(u64, u64)>),
}

/// Adds up folders, a few threads sharing the work a directory at a time. Each file counts for
/// the folder being walked and for whichever of its subfolders it's in, so walking a folder also
/// gives the totals of the folders inside it, each as soon as that part is done.
pub struct Sizes {
    shared: Arc<Shared>,
    pub rx: mpsc::Receiver<Size>,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
}

#[derive(Default)]
struct Queue {
    walks: BTreeMap<u64, Walk>, // oldest first
    next: u64,
    turn: u64, // the walk last given a task; the next one goes to the walk after it
}

impl Queue {
    /// The walk to work on next: one that hasn't started yet (so every row gets its item count
    /// quickly), or else the next in turn, so a huge folder doesn't hold up the small ones.
    fn pick(&mut self) -> Option<u64> {
        let ready = |w: &Walk| !w.stack.is_empty() && !w.stop.load(Relaxed);
        if let Some((&id, _)) = self.walks.iter().find(|(_, w)| ready(w) && w.stack.iter().any(|t| t.kid.is_none())) {
            return Some(id);
        }
        let after = self.walks.range(self.turn + 1..).find(|(_, w)| ready(w)).map(|(&id, _)| id);
        let id = after.or_else(|| self.walks.iter().find(|(_, w)| ready(w)).map(|(&id, _)| id))?;
        self.turn = id;
        Some(id)
    }
}

struct Walk {
    root: PathBuf,
    dev: u64,
    stop: Arc<AtomicBool>,
    stack: Vec<Task>,
    busy: usize, // tasks being worked on
    bytes: u64,
    files: u64,
    kids: Vec<Kid>,
}

/// A folder directly inside the one being walked.
struct Kid {
    path: PathBuf,
    bytes: u64,
    files: u64,
    left: usize, // its directories not done yet
}

struct Task {
    dir: PathBuf,
    kid: Option<usize>,
    top: bool, // the walk's root, or one of its kids: their item counts are worth sending
}

/// What one directory held.
#[derive(Default)]
struct Found {
    bytes: u64,
    files: u64,
    dirs: Vec<PathBuf>,
    count: Option<usize>,
    dev: u64,
    unreal: bool,
}

impl Sizes {
    pub fn new() -> Self {
        let shared = Arc::new(Shared { q: Mutex::default(), cv: Condvar::new() });
        let (tx, rx) = mpsc::channel();
        for _ in 0..thread::available_parallelism().map_or(4, |n| n.get()).min(8) {
            let (s, tx) = (shared.clone(), tx.clone());
            thread::spawn(move || worker(&s, &tx));
        }
        Sizes { shared, rx }
    }

    /// Starts adding up `root`. Results come on `rx`.
    pub fn walk(&self, root: &Path) {
        let mut q = self.shared.q.lock().unwrap();
        let id = q.next;
        q.next += 1;
        let task = Task { dir: root.to_path_buf(), kid: None, top: true };
        q.walks.insert(id, Walk { root: root.to_path_buf(), dev: 0, stop: Arc::default(), stack: vec![task], busy: 0, bytes: 0, files: 0, kids: Vec::new() });
        self.shared.cv.notify_one();
    }

    /// Stops every walk whose root `keep` says no to. Nothing more comes from them.
    pub fn stop(&self, keep: impl Fn(&Path) -> bool) {
        let mut q = self.shared.q.lock().unwrap();
        q.walks.retain(|_, w| {
            if keep(&w.root) {
                return true;
            }
            w.stop.store(true, Relaxed);
            w.stack.clear();
            w.busy > 0 // a worker still holds one of its tasks; it lets go of the walk after
        });
    }
}

fn worker(s: &Shared, tx: &mpsc::Sender<Size>) {
    loop {
        let (id, task, dev, stop) = {
            let mut q = s.q.lock().unwrap();
            loop {
                if let Some(id) = q.pick() {
                    let w = q.walks.get_mut(&id).unwrap();
                    let t = w.stack.pop().unwrap();
                    w.busy += 1;
                    break (id, t, w.dev, w.stop.clone());
                }
                q = s.cv.wait(q).unwrap();
            }
        };
        let found = look(&task, dev, &stop);
        let mut out = Vec::new();
        {
            let mut q = s.q.lock().unwrap();
            let Some(w) = q.walks.get_mut(&id) else { continue };
            w.busy -= 1;
            if w.stop.load(Relaxed) {
                if w.busy == 0 {
                    q.walks.remove(&id);
                }
                continue;
            }
            if task.top {
                out.push(Size::Count(task.dir.clone(), found.count));
            }
            if task.kid.is_none() && found.unreal {
                out.push(Size::Total(task.dir.clone(), None));
                q.walks.remove(&id);
                drop(q);
                send(tx, out);
                continue;
            }
            if task.kid.is_none() {
                w.dev = found.dev;
            }
            w.bytes += found.bytes;
            w.files += found.files;
            let pushed = found.dirs.len();
            match task.kid {
                None => {
                    // the root: each folder in it is a kid with a total of its own
                    for d in found.dirs.into_iter().rev() {
                        w.kids.push(Kid { path: d.clone(), bytes: 0, files: 0, left: 1 });
                        let k = w.kids.len() - 1;
                        w.stack.push(Task { dir: d, kid: Some(k), top: true });
                    }
                }
                Some(k) => {
                    let kid = &mut w.kids[k];
                    kid.bytes += found.bytes;
                    kid.files += found.files;
                    kid.left = kid.left + pushed - 1;
                    if kid.left == 0 {
                        out.push(Size::Total(kid.path.clone(), Some((kid.bytes, kid.files))));
                    }
                    w.stack.extend(found.dirs.into_iter().rev().map(|d| Task { dir: d, kid: Some(k), top: false }));
                }
            }
            if w.stack.is_empty() && w.busy == 0 {
                out.push(Size::Total(w.root.clone(), Some((w.bytes, w.files))));
                q.walks.remove(&id);
            } else if pushed > 0 {
                s.cv.notify_all();
            }
        }
        send(tx, out);
    }
}

fn send(tx: &mpsc::Sender<Size>, out: Vec<Size>) {
    for m in out {
        let _ = tx.send(m);
    }
}

/// Reads one directory of a walk: the bytes and files right in it, and the folders to go into.
/// Links aren't followed and other filesystems mounted inside aren't entered, so / doesn't walk
/// /proc or network shares.
fn look(task: &Task, dev: u64, stop: &AtomicBool) -> Found {
    let mut f = Found::default();
    let root = task.kid.is_none();
    if root {
        if virtual_fs(&task.dir) {
            f.unreal = true;
            f.count = fs::read_dir(&task.dir).ok().map(|r| r.count());
            return f;
        }
        let Ok(m) = fs::metadata(&task.dir) else { return f };
        f.dev = m.dev();
    }
    let dev = if root { f.dev } else { dev };
    let Ok(rd) = fs::read_dir(&task.dir) else { return f };
    let mut n = 0;
    for e in rd.flatten() {
        if stop.load(Relaxed) {
            break;
        }
        n += 1;
        let Ok(t) = e.file_type() else { continue }; // from the directory itself, no stat
        if t.is_dir() {
            if e.metadata().is_ok_and(|m| m.dev() == dev) {
                f.dirs.push(e.path());
            }
        } else if let Ok(m) = e.metadata() {
            // a DirEntry's metadata doesn't follow links
            f.bytes += m.len();
            f.files += 1;
        }
    }
    f.count = Some(n);
    f
}

/// Whether a folder is on a filesystem the kernel makes up (proc, sysfs, cgroups, devfs…),
/// whose sizes mean nothing.
pub fn virtual_fs(p: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) else { return false };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        // proc, sysfs, devtmpfs/devpts, debugfs, tracefs, securityfs, cgroup2, cgroup, bpf, pstore, efivarfs, configfs, fusectl
        const KINDS: [i64; 13] = [0x9fa0, 0x6265_6572, 0x1cd1, 0x6462_6720, 0x7472_6163, 0x7363_6673, 0x6367_7270, 0x0027_e0eb, 0xcafe_4a11, 0x6165_676c, 0xde5e_81e4, 0x6265_6570, 0x6573_5543];
        KINDS.contains(&(st.f_type as i64))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let name = unsafe { std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()) }.to_string_lossy().into_owned();
        matches!(name.as_str(), "devfs" | "autofs" | "nullfs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walks `root` and collects every total that comes back, until its own.
    fn totals(root: &Path) -> HashMap<PathBuf, Option<(u64, u64)>> {
        let s = Sizes::new();
        s.walk(root);
        let mut got = HashMap::new();
        while let Ok(m) = s.rx.recv_timeout(Duration::from_secs(10)) {
            if let Size::Total(p, t) = m {
                let done = p == root;
                got.insert(p, t);
                if done {
                    break;
                }
            }
        }
        got
    }

    #[test]
    fn sizes_add_up_without_following_links() {
        let root = std::env::temp_dir().join(format!("lealand-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join("c")).unwrap();
        fs::write(root.join("x"), [0u8; 100]).unwrap();
        fs::write(root.join("a/b/y"), [0u8; 50]).unwrap();
        fs::write(root.join("a/z"), [0u8; 7]).unwrap();
        std::os::unix::fs::symlink(&root, root.join("a/loop")).unwrap();
        let link = fs::symlink_metadata(root.join("a/loop")).unwrap().len();
        let got = totals(&root);
        assert_eq!(got[&root], Some((157 + link, 4)));
        // the folders inside come for free, and add up to the whole less the files at the top
        assert_eq!(got[&root.join("a")], Some((57 + link, 3)));
        assert_eq!(got[&root.join("c")], Some((0, 0)));
        assert!(!got.contains_key(&root.join("a/b"))); // only one level down
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn stopped_walks_say_nothing_more() {
        let root = std::env::temp_dir().join(format!("lealand-stop-{}", std::process::id()));
        fs::create_dir_all(root.join("a")).unwrap();
        let s = Sizes::new();
        s.walk(&root);
        s.stop(|_| false);
        let mut totals = 0;
        while let Ok(m) = s.rx.recv_timeout(Duration::from_millis(300)) {
            totals += usize::from(matches!(m, Size::Total(..)));
        }
        // it may have finished before the stop; it never answers twice
        assert!(totals <= 2);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn listing_sorts_and_flags() {
        let root = std::env::temp_dir().join(format!("lealand-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("dir10")).unwrap();
        fs::create_dir_all(root.join("dir2")).unwrap();
        fs::write(root.join("b.txt"), "x").unwrap();
        fs::write(root.join(".hid"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("dead")).unwrap();
        let names = |h| read(&root, h).unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(Hidden::Dim), ["dir2", "dir10", "b.txt", "dead", ".hid"]);
        assert_eq!(names(Hidden::Hide), ["dir2", "dir10", "b.txt", "dead"]);
        let dead = read(&root, Hidden::Dim).unwrap().into_iter().find(|e| e.name == "dead").unwrap();
        assert!(dead.flags.contains("broken link"));
        // a big folder is read on several threads, and comes out the same
        for i in 0..600 {
            fs::write(root.join(format!("f{i}")), "").unwrap();
        }
        let v = read(&root, Hidden::Dim).unwrap();
        assert_eq!(v.len(), 605);
        assert_eq!(v[2].name, "b.txt");
        assert_eq!(v[3].name, "dead");
        assert_eq!(v[4].name, "f0");
        assert_eq!(v[5].name, "f1");
        fs::remove_dir_all(&root).unwrap();
    }

    /// cargo test --release -- --ignored --nocapture bench
    #[test]
    #[ignore]
    fn bench_listing_and_walking() {
        for dir in ["/usr/bin", "/usr/lib"] {
            let t = std::time::Instant::now();
            let n = read(Path::new(dir), Hidden::Dim).map_or(0, |v| v.len());
            println!("list {dir:<10} {n:>6} entries {:>7.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
        let t = std::time::Instant::now();
        let got = totals(Path::new("/usr/lib"));
        println!("walk /usr/lib {:?} {:>7.1} ms ({} kids)", got.get(Path::new("/usr/lib")), t.elapsed().as_secs_f64() * 1000.0, got.len() - 1);
    }
}
