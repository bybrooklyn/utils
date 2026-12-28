//! The parallel walk. Most of a cold scan is spent waiting on the disk, so there are more threads
//! than cores: the more questions the disk has at once, the sooner it's done. Folders are read with
//! getdents64 and files looked at with statx relative to their folder, in inode order, which is
//! roughly how a filesystem keeps them.

use crate::{
    mounts::{self, Mount, Steps},
    cage, saved,
    tree::{Batch, KEEP, Kind, ROOT, Sums, Tree},
};
use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    ffi::{CStr, OsStr},
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering::*},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A folder with more files than this is shared out between threads.
const SPLIT: usize = 2048;
/// How much a thread finds before writing it into the tree.
const BATCH: usize = 512;

/// Which files to look for while walking.
#[derive(Clone, Default)]
pub struct Filter {
    pub names: Vec<String>, // globs; any of them
    pub exts: Vec<String>,  // without the dot; any of them
    pub min: u64,
    pub max: Option<u64>,
    pub after: Option<i64>, // changed since, in unix seconds
    pub before: Option<i64>,
    pub apparent: bool, // which size min and max mean
}

impl Filter {
    pub fn matches(&self, name: &[u8], s: Sums, mtime: i64) -> bool {
        let size = s.by(self.apparent);
        size >= self.min
            && self.max.is_none_or(|m| size <= m)
            && self.after.is_none_or(|t| mtime >= t)
            && self.before.is_none_or(|t| mtime <= t)
            && (self.exts.is_empty() || self.exts.iter().any(|e| e.as_bytes().eq_ignore_ascii_case(ext(name))))
            && (self.names.is_empty() || self.names.iter().any(|g| glob(g.as_bytes(), name)))
    }
}

#[derive(Clone)]
pub struct Options {
    pub threads: usize,
    pub one_fs: bool,
    pub follow: bool, // what symlinks point to, too
    pub excludes: Vec<String>,
    pub filter: Option<Filter>,
    pub top: usize, // how many of the biggest matching files to keep
    pub types: bool,
    pub cap: bool,  // limit the memory a big scan takes
    pub note: bool, // remember how many files there were, to say how far along the next scan is
}

impl Default for Options {
    fn default() -> Self {
        Options { threads: threads(), one_fs: false, follow: false, excludes: Vec::new(), filter: None, top: 0, types: false, cap: true, note: false }
    }
}

pub fn threads() -> usize {
    (thread::available_parallelism().map_or(8, |n| n.get()) * 4).clamp(16, 64)
}

/// A file found by a filter, ordered by size and then by name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub by: u64,
    pub dir: u32,
    pub name: Box<[u8]>,
    pub disk: u64,
    pub size: u64,
    pub mtime: i64,
    pub links: bool, // it has other names too
}

/// What the walk picked out along the way.
#[derive(Default)]
pub struct Found {
    pub hits: BinaryHeap<Reverse<Hit>>,
    pub matched: Sums,
    pub types: HashMap<Box<[u8]>, Sums>,
}

impl Found {
    fn keep(&mut self, hit: Hit, top: usize) {
        if self.hits.len() < top {
            self.hits.push(Reverse(hit));
        } else if self.hits.peek().is_some_and(|h| h.0 < hit) {
            self.hits.pop();
            self.hits.push(Reverse(hit));
        }
    }

    fn see(&mut self, o: &Options, dir: u32, name: &[u8], s: Sums, mtime: i64) {
        if o.types {
            self.types_add(ext(name), s);
        }
        if let Some(f) = o.filter.as_ref().filter(|f| f.matches(name, s, mtime)) {
            self.matched.add(s);
            let by = s.by(f.apparent);
            if self.hits.len() < o.top || self.hits.peek().is_some_and(|h| h.0.by <= by) {
                self.keep(Hit { by, dir, name: name.into(), disk: s.disk, size: s.size, mtime, links: false }, o.top);
            }
        }
    }

    fn types_add(&mut self, e: &[u8], s: Sums) {
        // most files' endings are already in lowercase and already known
        if let Some(t) = self.types.get_mut(e) {
            t.add(s);
        } else {
            self.types.entry(e.into()).or_default().add(s);
        }
    }

    fn merge(&mut self, o: Found, top: usize) {
        self.matched.add(o.matched);
        for (e, s) in o.types {
            self.types.entry(e.to_ascii_lowercase().into()).or_default().add(s);
        }
        for h in o.hits {
            self.keep(h.0, top);
        }
    }
}

/// A file name's ending in the case it's written in, or nothing: ".bashrc" and "Makefile" have none.
fn ext(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|b| *b == b'.') {
        Some(i) if i > 0 && name.len() - i <= 13 => &name[i + 1..],
        _ => b"",
    }
}

/// A shell glob over a whole name: * ? and [a-z] or [!a-z].
pub fn glob(g: &[u8], s: &[u8]) -> bool {
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        let one = match g.get(i) {
            Some(b'*') => {
                star = Some((i, j));
                i += 1;
                continue;
            }
            Some(b'?') => Some(1),
            Some(b'[') => class(&g[i..], s[j]),
            Some(b'\\') if i + 1 < g.len() => (g[i + 1] == s[j]).then_some(2),
            Some(c) => (*c == s[j]).then_some(1),
            None => None,
        };
        match (one, star) {
            (Some(n), _) => (i, j) = (i + n, j + 1),
            (None, Some((si, sj))) => {
                star = Some((si, sj + 1));
                (i, j) = (si + 1, sj + 1);
            }
            (None, None) => return false,
        }
    }
    g[i..].iter().all(|c| *c == b'*')
}

/// How long the [class] at the start of `g` is, when `c` is in it.
fn class(g: &[u8], c: u8) -> Option<usize> {
    let not = matches!(g.get(1), Some(b'!' | b'^'));
    let start = 1 + usize::from(not);
    let Some(end) = g.iter().skip(start + 1).position(|b| *b == b']').map(|p| p + start + 1) else {
        return (c == b'[').then_some(1); // never closed: just a bracket
    };
    let (set, mut k, mut hit) = (&g[start..end], 0, false);
    while k < set.len() {
        if k + 2 < set.len() && set[k + 1] == b'-' {
            hit |= (set[k]..=set[k + 2]).contains(&c);
            k += 3;
        } else {
            hit |= set[k] == c;
            k += 1;
        }
    }
    (hit != not).then_some(end + 1)
}

// ---------- the walk ----------

struct Folder {
    node: u32,
    parent: Option<Arc<OwnedFd>>, // None for the scan's root
    name: Box<[u8]>,              // ends in a NUL
    dev: u64,
    step: Option<u32>,
    weight: f64, // how much of the whole scan this folder stands for, as far as anyone can tell yet
    tries: u16,
}

enum Task {
    Folder(Folder),
    /// Some of a huge folder's files.
    Files { node: u32, fd: Arc<OwnedFd>, names: Vec<u8>, list: Vec<Item> },
}

#[derive(Clone, Copy)]
struct Item {
    ino: u64,
    at: u32,
    len: u16,
    unknown: bool, // the filesystem doesn't say what it is
}

struct Shared {
    tree: Arc<Mutex<Tree>>,
    opts: Options,
    far: Arc<Far>,
    steps: Steps,
    mounted: HashSet<(u64, u64)>, // the folders mounts start at, so a subvolume mounted too counts once
    seen: HashSet<(u64, u64)>, // with -L, the folders read before this walk
    inject: Injector<Task>,
    stealers: Vec<Stealer<Task>>,
    ids: AtomicU32,    // the next entry's number
    left: AtomicUsize, // tasks queued or being worked on
    asleep: AtomicUsize,
    stop: Arc<AtomicBool>,
    nap: Mutex<()>,
    bell: Condvar,
}

/// How far along a scan is.
#[derive(Default)]
pub struct Far {
    files: AtomicU64,
    weight: AtomicI64, // of the folders done, in units of 1 / WHOLE
    at: AtomicU32,     // a folder being read
    expected: u64,     // how many files there were last time, or 0
}

const WHOLE: f64 = (1u64 << 40) as f64;

impl Far {
    pub fn files(&self) -> u64 {
        self.files.load(Relaxed)
    }

    /// Whether `part` is only a guess, for want of an earlier scan to go by.
    pub fn guess(&self) -> bool {
        self.expected == 0
    }

    /// From 0 to 1. Going by the last scan when there was one. Otherwise each folder is taken to be
    /// worth the same as those beside it, which is rough, but only ever goes up and ends at 1.
    pub fn part(&self) -> f64 {
        let by_weight = (self.weight.load(Relaxed) as f64 / WHOLE).clamp(0.0, 1.0);
        if self.expected == 0 { by_weight } else { (self.files() as f64 / self.expected as f64).min(0.99) }
    }
}

/// A scan under way. The tree fills in while it runs.
pub struct Scan {
    pub tree: Arc<Mutex<Tree>>,
    pub far: Arc<Far>,
    stop: Arc<AtomicBool>,
    boss: Option<thread::JoinHandle<Found>>,
    began: Instant,
    pub at: i64, // when it started, in unix seconds
}

/// Starts scanning `root`, which has to be a full path.
pub fn start(root: &Path, opts: Options) -> io::Result<Scan> {
    let mut tree = Tree::new(root.to_path_buf());
    tree.node_mut(ROOT).mount = true;
    again(Arc::new(Mutex::new(tree)), ROOT, opts)
}

/// Scans one folder of a tree again.
pub fn again(tree: Arc<Mutex<Tree>>, node: u32, opts: Options) -> io::Result<Scan> {
    let path = tree.lock().unwrap().path(node);
    // it has to be readable before what's known about it is thrown away
    let fd = Arc::new(OwnedFd::from(fs::File::open(&path)?));
    fs::read_dir(&path)?;
    tree.lock().unwrap().clear(node);
    more_files();
    let stop = Arc::new(AtomicBool::new(false));
    let expected = if node == ROOT { saved::expected(&path) } else { 0 };
    let far = Arc::new(Far { expected, ..Default::default() });
    let (t, st, fr) = (tree.clone(), stop.clone(), far.clone());
    let began = Instant::now();
    let boss = thread::spawn(move || {
        let mut all = All { mounts: mounts::all(), far: fr.clone(), ..Default::default() };
        let done = Arc::new(AtomicBool::new(false));
        let warden = opts.cap.then(|| {
            let (d, f) = (done.clone(), fr.clone());
            thread::spawn(move || cage::watch(|| f.files(), &d))
        });
        walk(&t, node, &path, fd, &opts, &st, &mut all);
        if opts.follow {
            follow(&t, &path, &opts, &st, &mut all);
        }
        done.store(true, Relaxed);
        if let Some(w) = &warden {
            w.thread().unpark(); // it tidies up while we finish
        }
        finish(&t, &opts, node, &mut all.found);
        if opts.note && node == ROOT && opts.excludes.is_empty() && !st.load(Relaxed) && began.elapsed() > Duration::from_millis(500) {
            saved::note(&path, fr.files());
        }
        all.found
    });
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Ok(Scan { tree, far, stop, boss: Some(boss), began, at })
}

/// What the threads found between them.
#[derive(Default)]
struct All {
    mounts: Vec<Mount>,
    far: Arc<Far>,
    found: Found,
    symlinks: Vec<Symlink>,
    seen: HashSet<(u64, u64)>, // with -L, every folder read, by device and inode
}

/// A symlink to look behind once the folders that are really there have been read.
struct Symlink {
    dir: u32,
    name: Box<[u8]>,
    own: Sums,
    mtime: i64,
}

/// Reads everything under `path` into `node`, on many threads, and waits for them.
fn walk(tree: &Arc<Mutex<Tree>>, node: u32, path: &Path, fd: Arc<OwnedFd>, opts: &Options, stop: &Arc<AtomicBool>, all: &mut All) {
    let steps = Steps::new(path, opts.one_fs, &all.mounts);
    let mounted = steps.entered().filter_map(|p| fs::metadata(p).ok()).map(|m| (m.dev(), m.ino())).collect();
    let own: Vec<Worker<Task>> = (0..opts.threads.max(1)).map(|_| Worker::new_lifo()).collect();
    let s = Shared {
        ids: AtomicU32::new(tree.lock().unwrap().nodes.len() as u32),
        tree: tree.clone(),
        steps,
        mounted,
        seen: std::mem::take(&mut all.seen),
        inject: Injector::new(),
        stealers: own.iter().map(Worker::stealer).collect(),
        left: AtomicUsize::new(1),
        asleep: AtomicUsize::new(0),
        stop: stop.clone(),
        nap: Mutex::new(()),
        bell: Condvar::new(),
        opts: opts.clone(),
        far: all.far.clone(),
    };
    let dev = look(fd.as_raw_fd(), c"").map_or(0, |m| dev(&m));
    let name = b".\0".as_slice().into();
    s.inject.push(Task::Folder(Folder { node, parent: Some(fd), name, dev, step: Some(0), weight: 1.0, tries: 0 }));
    let bags: Vec<Bag> = thread::scope(|scope| {
        let s = &s;
        let threads: Vec<_> = own.into_iter().map(|w| scope.spawn(move || work(s, &w))).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    all.seen = s.seen;
    for b in bags {
        all.found.merge(b.found, opts.top);
        all.symlinks.extend(b.symlinks);
        all.seen.extend(b.seen);
    }
}

/// Goes through the symlinks (-L), in path order so two scans agree. What one points to counts under
/// the link, unless it has been counted already: links can point at each other, or back up at a
/// folder they're in.
fn follow(tree: &Arc<Mutex<Tree>>, root: &Path, opts: &Options, stop: &Arc<AtomicBool>, all: &mut All) {
    let home = mounts::of(&all.mounts, root).map(|m| m.path.clone());
    while !all.symlinks.is_empty() && !stop.load(Relaxed) {
        let mut links: Vec<(PathBuf, Symlink)> = {
            let t = tree.lock().unwrap();
            let full = |l: &Symlink| t.path(l.dir).join(OsStr::from_bytes(&l.name));
            std::mem::take(&mut all.symlinks).into_iter().map(|l| (full(&l), l)).collect()
        };
        links.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, l) in links {
            if stop.load(Relaxed) {
                return;
            }
            let real = fs::canonicalize(&path).ok();
            let Some((real, m)) = real.and_then(|r| fs::metadata(&r).ok().map(|m| (r, m))) else {
                tree.lock().unwrap().node_mut(l.dir).own.add(l.own); // points nowhere: only the link itself
                continue;
            };
            let on = mounts::of(&all.mounts, &real);
            // whatever kind of filesystem the scan started on is fine
            let away = on.filter(|m| Some(&m.path) != home.as_ref());
            let skip = away.and_then(|m| m.skip().or(opts.one_fs.then_some(Kind::OtherDisk)));
            if m.is_dir() {
                let kind = if all.seen.contains(&(m.dev(), m.ino())) { Kind::Counted } else { skip.unwrap_or(Kind::Pending) };
                let id = {
                    let mut t = tree.lock().unwrap();
                    let id = t.push(l.dir, &l.name, kind, Sums::default(), l.mtime);
                    t.node_mut(id).link = true;
                    id
                };
                if kind == Kind::Pending {
                    match fs::File::open(&real) {
                        Ok(f) => walk(tree, id, &real, Arc::new(f.into()), opts, stop, all),
                        Err(_) => tree.lock().unwrap().node_mut(id).kind = Kind::Unreadable,
                    }
                }
                continue;
            }
            if skip.is_some() {
                tree.lock().unwrap().node_mut(l.dir).own.add(l.own);
                continue;
            }
            let size = if m.is_file() { m.len() } else { 0 };
            let sums = Sums { disk: m.blocks() * 512, size, files: 1 };
            let beside = real.parent().and_then(|p| fs::metadata(p).ok()).is_some_and(|p| all.seen.contains(&(p.dev(), p.ino())));
            // a hard link in the scan has been noted, and settles with this one by its inode
            let other = beside && m.nlink() == 1;
            let mut b = Batch::default();
            let link = b.link((m.dev(), m.ino()), l.dir, &l.name, sums, m.mtime());
            (link.symlink, link.other) = (true, other);
            tree.lock().unwrap().take(&mut b);
        }
    }
}

impl Scan {
    pub fn done(&self) -> bool {
        self.boss.as_ref().is_none_or(|b| b.is_finished())
    }

    /// A folder being read right now.
    pub fn at(&self) -> Option<PathBuf> {
        self.tree.lock().unwrap().path_so_far(self.far.at.load(Relaxed))
    }

    pub fn began(&self) -> Instant {
        self.began
    }

    pub fn wait(&mut self) -> Found {
        self.boss.take().map(|b| b.join().unwrap()).unwrap_or_default()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Lets this process have as many folders open at once as it's allowed.
fn more_files() {
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < l.rlim_max {
            l.rlim_cur = l.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

/// Once every folder is read: hard links get counted, and looked at like the other files.
fn finish(tree: &Mutex<Tree>, opts: &Options, top: u32, found: &mut Found) {
    let mut t = tree.lock().unwrap();
    t.settle_links();
    t.roll_up();
    let mut seen = HashSet::new();
    for l in t.links.iter().filter(|l| !l.gone && !l.other && t.under(l.dir, top)) {
        let (name, sums) = (l.name(&t.names), l.sums());
        if opts.types && l.counts() {
            found.types_add(&ext(name).to_ascii_lowercase(), sums);
        }
        if let Some(f) = opts.filter.as_ref().filter(|f| f.matches(name, sums, l.mtime))
            && seen.insert(l.id)
        {
            found.matched.add(sums);
            let by = sums.by(f.apparent);
            found.keep(Hit { by, dir: l.dir, name: name.into(), disk: sums.disk, size: sums.size, mtime: l.mtime, links: !l.symlink }, opts.top);
        }
    }
}

/// What a thread carries from folder to folder, so nothing is allocated for each.
struct Bag {
    buf: Vec<u64>, // for getdents64, which wants it aligned
    names: Vec<u8>,
    files: Vec<Item>,
    dirs: Vec<Item>,
    big: Vec<(Item, Sums, i64)>,
    found: Found,
    symlinks: Vec<Symlink>,
    seen: Vec<(u64, u64)>,
    batch: Batch,
    weight: f64, // of the folders done since the last batch went in
    counted: u64, // files looked at since then
    at: u32,
}

impl Bag {
    /// Puts what's been found into the tree, and says how far that gets us.
    fn write(&mut self, s: &Shared) {
        s.tree.lock().unwrap().take(&mut self.batch);
        s.far.files.fetch_add(std::mem::take(&mut self.counted), Relaxed);
        s.far.weight.fetch_add((std::mem::take(&mut self.weight) * WHOLE) as i64, Relaxed);
        s.far.at.store(self.at, Relaxed);
    }
}

fn work(s: &Shared, own: &Worker<Task>) -> Bag {
    let mut bag = Bag {
        buf: vec![0; 8192],
        names: Vec::new(),
        files: Vec::new(),
        dirs: Vec::new(),
        big: Vec::new(),
        found: Found::default(),
        symlinks: Vec::new(),
        seen: Vec::new(),
        batch: Batch::default(),
        weight: 0.0,
        counted: 0,
        at: ROOT,
    };
    let mut idle = 0;
    let mut wrote = Instant::now();
    while s.left.load(Acquire) > 0 && !s.stop.load(Relaxed) {
        let Some(task) = next(s, own) else {
            if bag.batch.len() > 0 {
                bag.write(s);
            }
            idle += 1;
            if idle < 4 {
                thread::yield_now();
            } else {
                let g = s.nap.lock().unwrap();
                s.asleep.fetch_add(1, SeqCst);
                let _ = s.bell.wait_timeout(g, Duration::from_millis(2));
                s.asleep.fetch_sub(1, SeqCst);
            }
            continue;
        };
        idle = 0;
        match task {
            Task::Folder(f) => folder(s, own, f, &mut bag),
            Task::Files { node, fd, names, list } => {
                (bag.names, bag.files) = (names, list);
                bag.dirs.clear();
                let (sums, bad) = files(s, &fd, node, &mut bag);
                bag.batch.read(node, sums, bad.then_some(Kind::Partial), 0);
                queue(s, own, node, &fd, (0, None, 0.0), &mut bag);
            }
        }
        // on a cold disk even a small batch takes a while, and someone may be watching
        if bag.batch.len() >= BATCH || (bag.batch.len() > 0 && wrote.elapsed() > Duration::from_millis(100)) {
            bag.write(s);
            wrote = Instant::now();
        }
        if s.left.fetch_sub(1, AcqRel) == 1 {
            s.bell.notify_all();
        }
    }
    bag.write(s);
    bag
}

fn next(s: &Shared, own: &Worker<Task>) -> Option<Task> {
    if let Some(t) = own.pop() {
        return Some(t);
    }
    loop {
        let mut retry = false;
        match s.inject.steal() {
            Steal::Success(t) => return Some(t),
            Steal::Retry => retry = true,
            Steal::Empty => {}
        }
        // start with a different neighbour each time, so they don't all ask the same one
        let n = s.stealers.len();
        let from = own as *const _ as usize / 64 + s.left.load(Relaxed);
        for i in 0..n {
            match s.stealers[(from + i) % n].steal() {
                Steal::Success(t) => return Some(t),
                Steal::Retry => retry = true,
                Steal::Empty => {}
            }
        }
        if !retry {
            return None;
        }
    }
}

fn folder(s: &Shared, own: &Worker<Task>, mut f: Folder, bag: &mut Bag) {
    bag.at = f.node;
    bag.weight += f.weight;
    let at = f.parent.as_ref().map_or(libc::AT_FDCWD, |p| p.as_raw_fd());
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    let fd = unsafe { libc::openat(at, f.name.as_ptr().cast(), flags) };
    if fd < 0 {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) && f.tries < 1000 {
            // too many folders open: try again once others have closed theirs
            f.tries += 1;
            bag.weight -= f.weight;
            s.left.fetch_add(1, AcqRel);
            s.inject.push(Task::Folder(f));
            thread::sleep(Duration::from_millis(1));
            return;
        }
        // deleted since its parent was read, or not ours to read
        let gone = e.raw_os_error() == Some(libc::ENOENT);
        if gone { bag.batch.gone(f.node) } else { bag.batch.read(f.node, Sums::default(), Some(Kind::Unreadable), 0) }
        return;
    }
    let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let Some(me) = look(fd.as_raw_fd(), c"") else { return bag.batch.read(f.node, Sums::default(), Some(Kind::Unreadable), 0) };
    let dev = dev(&me);
    if s.opts.follow {
        if s.seen.contains(&(dev, me.stx_ino)) {
            return bag.batch.read(f.node, Sums::default(), Some(Kind::Counted), 0);
        }
        bag.seen.push((dev, me.stx_ino));
    }
    let mounted = f.step.is_some_and(|k| s.steps.at(k).mounted.is_some());
    if dev != f.dev && !mounted {
        // on btrfs, a subvolume inside another has a device number of its own
        if s.mounted.contains(&(dev, me.stx_ino)) {
            return bag.batch.read(f.node, Sums::default(), Some(Kind::Counted), 0);
        }
        if read_only_subvolume(fd.as_raw_fd()) {
            return bag.batch.read(f.node, Sums::default(), Some(Kind::Snapshot), 0);
        }
    }

    bag.names.clear();
    bag.files.clear();
    bag.dirs.clear();
    let mut kind = Kind::Dir;
    loop {
        let n = unsafe { libc::syscall(libc::SYS_getdents64, fd.as_raw_fd(), bag.buf.as_mut_ptr(), bag.buf.len() * 8) };
        if n < 0 {
            kind = if bag.names.is_empty() { Kind::Unreadable } else { Kind::Partial };
        }
        if n <= 0 || s.stop.load(Relaxed) {
            break;
        }
        entries(unsafe { std::slice::from_raw_parts(bag.buf.as_ptr().cast(), n as usize) }, &mut bag.names, &mut bag.files, &mut bag.dirs);
    }
    if !s.opts.excludes.is_empty() {
        let names = &bag.names;
        bag.files.retain(|i| !excluded(s, &names[i.at as usize..][..i.len as usize]));
    }
    // a huge folder's files go out in parts, for other threads to take
    while bag.files.len() > SPLIT * 2 {
        let part = bag.files.split_off(bag.files.len() - SPLIT);
        let mut names = Vec::new();
        let list = part
            .into_iter()
            .map(|i| {
                let at = names.len() as u32;
                names.extend_from_slice(&bag.names[i.at as usize..][..i.len as usize + 1]);
                Item { at, ..i }
            })
            .collect();
        s.left.fetch_add(1, AcqRel);
        own.push(Task::Files { node: f.node, fd: fd.clone(), names, list });
        s.bell.notify_one();
    }
    let (mut sums, bad) = files(s, &fd, f.node, bag);
    sums.disk += me.stx_blocks * 512;
    let kind = if bad && kind == Kind::Dir { Kind::Partial } else { kind };
    bag.batch.read(f.node, sums, Some(kind), me.stx_mtime.tv_sec);
    queue(s, own, f.node, &fd, (dev, f.step, f.weight), bag);
}

fn excluded(s: &Shared, name: &[u8]) -> bool {
    s.opts.excludes.iter().any(|g| glob(g.as_bytes(), name))
}

/// Takes apart what getdents64 gave: for each entry an inode number, an offset, how long the
/// record is, what kind of thing it is, and its name with a NUL after it.
fn entries(mut b: &[u8], names: &mut Vec<u8>, files: &mut Vec<Item>, dirs: &mut Vec<Item>) {
    while b.len() > 19 {
        let ino = u64::from_ne_bytes(b[..8].try_into().unwrap());
        let len = u16::from_ne_bytes(b[16..18].try_into().unwrap()) as usize;
        let (kind, name) = (b[18], &b[19..len]);
        b = &b[len..];
        let name = &name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())];
        if name == b"." || name == b".." {
            continue;
        }
        let item = Item { ino, at: names.len() as u32, len: name.len() as u16, unknown: kind == libc::DT_UNKNOWN };
        names.extend_from_slice(name);
        names.push(0);
        if kind == libc::DT_DIR { dirs.push(item) } else { files.push(item) }
    }
}

/// Looks at each file in the bag, and says what the small ones add up to and whether any couldn't
/// be looked at.
fn files(s: &Shared, fd: &OwnedFd, node: u32, bag: &mut Bag) -> (Sums, bool) {
    let (mut sums, mut bad) = (Sums::default(), false);
    bag.big.clear();
    let mut list = std::mem::take(&mut bag.files);
    list.sort_unstable_by_key(|i| i.ino);
    for &i in &list {
        if s.stop.load(Relaxed) {
            break;
        }
        let with_nul = &bag.names[i.at as usize..][..i.len as usize + 1];
        let Some(st) = look(fd.as_raw_fd(), CStr::from_bytes_with_nul(with_nul).unwrap_or_default()) else {
            bad |= io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT);
            continue;
        };
        let mode = u32::from(st.stx_mode) & libc::S_IFMT;
        if i.unknown && mode == libc::S_IFDIR {
            bag.dirs.push(i);
            continue;
        }
        let name = &with_nul[..i.len as usize];
        let one = Sums {
            disk: st.stx_blocks * 512,
            size: if mode == libc::S_IFREG || mode == libc::S_IFLNK { st.stx_size } else { 0 },
            files: 1,
        };
        let mtime = st.stx_mtime.tv_sec;
        if s.opts.follow && mode == libc::S_IFLNK {
            bag.symlinks.push(Symlink { dir: node, name: name.into(), own: one, mtime });
            continue;
        }
        if st.stx_nlink > 1 {
            bag.batch.link((dev(&st), st.stx_ino), node, name, one, mtime);
            continue;
        }
        bag.found.see(&s.opts, node, name, one, mtime);
        if one.size.max(one.disk) >= KEEP {
            bag.big.push((i, one, mtime));
        } else {
            sums.add(one);
        }
    }
    bag.counted += list.len() as u64;
    bag.files = list;
    (sums, bad)
}

/// Notes the big files and the folders that were in a folder, and queues the folders.
fn queue(s: &Shared, own: &Worker<Task>, node: u32, fd: &Arc<OwnedFd>, (dev, step, weight): (u64, Option<u32>, f64), bag: &mut Bag) {
    // the folder's own part is done; the rest is shared between the folders in it
    let weight = weight / (bag.dirs.len() + 1) as f64;
    let mut id = s.ids.fetch_add((bag.big.len() + bag.dirs.len()) as u32, Relaxed);
    let name = |i: &Item| &bag.names[i.at as usize..][..i.len as usize];
    for (i, sums, mtime) in &bag.big {
        bag.batch.make(id, node, name(i), Kind::File, *sums, *mtime, false);
        id += 1;
    }
    let mut queued = 0;
    let mut push = |f: Folder| {
        s.left.fetch_add(1, AcqRel);
        own.push(Task::Folder(f));
        queued += 1;
    };
    for d in &bag.dirs {
        let k = step.and_then(|k| s.steps.down(k, name(d)));
        let mounted = k.and_then(|k| s.steps.at(k).mounted.as_ref());
        let kind = match mounted {
            _ if !s.opts.excludes.is_empty() && excluded(s, name(d)) => Kind::Excluded,
            Some(Err(why)) => *why,
            _ => Kind::Pending,
        };
        bag.batch.make(id, node, name(d), kind, Sums::default(), 0, mounted.is_some());
        if kind == Kind::Pending {
            let name = bag.names[d.at as usize..][..d.len as usize + 1].into();
            let dev = if mounted.is_some() { 0 } else { dev };
            push(Folder { node: id, parent: Some(fd.clone()), name, dev, step: k, weight, tries: 0 });
            bag.weight -= weight;
        } else if let Some(k) = k.filter(|_| kind != Kind::Excluded) {
            lead(s, &mut bag.batch, id, k, &mut push);
        }
        id += 1;
    }
    let asleep = s.asleep.load(SeqCst);
    if queued > 1 && asleep > 0 {
        for _ in 0..asleep.min(queued) {
            s.bell.notify_one();
        }
    }
}

/// Under a folder that's left out, still goes into the real disks mounted further down.
fn lead(s: &Shared, batch: &mut Batch, node: u32, step: u32, push: &mut impl FnMut(Folder)) {
    for (k, name) in s.steps.leads(step) {
        let id = s.ids.fetch_add(1, Relaxed);
        if let Some(Ok(path)) = &s.steps.at(k).mounted {
            batch.make(id, node, name, Kind::Pending, Sums::default(), 0, true);
            let mut full = path.as_os_str().as_bytes().to_vec();
            full.push(0);
            push(Folder { node: id, parent: None, name: full.into(), dev: 0, step: Some(k), weight: 0.0, tries: 0 });
        } else {
            batch.make(id, node, name, Kind::Dir, Sums::default(), 0, false);
            lead(s, batch, id, k, push);
        }
    }
}

/// statx, asking only for what's used, without following links or setting off automounts.
fn look(fd: i32, name: &CStr) -> Option<libc::statx> {
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    let flags = libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT | libc::AT_STATX_DONT_SYNC | libc::AT_EMPTY_PATH;
    let want = libc::STATX_TYPE | libc::STATX_NLINK | libc::STATX_INO | libc::STATX_SIZE | libc::STATX_BLOCKS | libc::STATX_MTIME;
    (unsafe { libc::statx(fd, name.as_ptr(), flags, want, &mut st) } == 0).then_some(st)
}

fn dev(st: &libc::statx) -> u64 {
    libc::makedev(st.stx_dev_major, st.stx_dev_minor)
}

/// Whether an open folder is a read-only btrfs subvolume, which is what snapper, timeshift and
/// btrbk make: the same files over again.
fn read_only_subvolume(fd: i32) -> bool {
    const BTRFS_IOC_SUBVOL_GETFLAGS: u64 = 0x8008_9419;
    const RDONLY: u64 = 2;
    let mut flags = 0u64;
    unsafe { libc::ioctl(fd, BTRFS_IOC_SUBVOL_GETFLAGS as _, &mut flags) == 0 && flags & RDONLY != 0 }
}

// ---------- one folder's small files ----------

/// A file too small for an entry of its own, read when its folder is opened.
#[derive(Clone, Debug)]
pub struct Small {
    pub name: Box<[u8]>,
    pub sums: Sums,
    pub mtime: i64,
    pub links: bool,             // it has other names
    pub target: Option<PathBuf>, // where it points, for a symlink
}

pub fn small(dir: &Path, follow: bool) -> io::Result<Vec<Small>> {
    use std::os::unix::ffi::OsStringExt;
    let mut v = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let Ok(own) = e.metadata() else { continue };
        let target = own.is_symlink().then(|| fs::read_link(e.path()).unwrap_or_default());
        let behind = if follow && target.is_some() { fs::metadata(e.path()).ok() } else { None };
        let followed = behind.is_some();
        let m = behind.unwrap_or(own);
        let (disk, links) = (m.blocks() * 512, followed || m.nlink() > 1);
        // a big file has an entry already, unless it's a link counted under another name
        if m.is_dir() || (m.len().max(disk) >= KEEP && !links) {
            continue;
        }
        let sums = Sums { disk, size: if m.is_file() || m.is_symlink() { m.len() } else { 0 }, files: 1 };
        v.push(Small { name: e.file_name().into_vec().into(), sums, mtime: m.mtime(), links, target });
    }
    Ok(v)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder for one test, removed after it.
    pub struct Temp(pub PathBuf);

    impl Temp {
        pub fn new(name: &str) -> Temp {
            let p = std::env::temp_dir().join(format!("fathom-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Temp(p.canonicalize().unwrap())
        }

        pub fn file(&self, path: &str, len: usize) {
            let p = self.0.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![1u8; len]).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scan(root: &Path, opts: Options) -> (Arc<Mutex<Tree>>, Found) {
        let mut s = start(root, opts).unwrap();
        let f = s.wait();
        (s.tree.clone(), f)
    }

    #[test]
    fn adds_up_without_following_links() {
        let d = Temp::new("sums");
        d.file("x", 100);
        d.file("a/b/y", 50);
        d.file("a/big", 3 << 20);
        std::os::unix::fs::symlink(&d.0, d.0.join("a/loop")).unwrap();
        fs::write(d.0.join(OsStr::from_bytes(b"a/\xff\xfe")), "hello").unwrap();
        let link = fs::symlink_metadata(d.0.join("a/loop")).unwrap().len();
        let (t, _) = scan(&d.0, Options::default());
        let t = t.lock().unwrap();
        assert_eq!(t.node(ROOT).total.size, 155 + (3 << 20) + link);
        assert_eq!((t.node(ROOT).total.files, t.node(ROOT).dirs), (5, 2));
        let a = t.find(&d.0.join("a")).unwrap();
        assert_eq!(t.node(a).total.files, 4);
        assert!(t.find(&d.0.join("a/big")).is_some());
        assert!(t.find(&d.0.join("x")).is_none()); // too small for an entry
        assert!(t.nodes.iter().all(|n| n.kind != Kind::Pending));
    }

    #[test]
    fn sparse_files_and_huge_folders() {
        let d = Temp::new("huge");
        fs::File::create(d.0.join("sparse")).unwrap().set_len(1 << 30).unwrap();
        for i in 0..SPLIT * 3 {
            fs::write(d.0.join(format!("f{i}")), "x").unwrap();
        }
        let (t, _) = scan(&d.0, Options::default());
        let r = t.lock().unwrap().node(ROOT).total;
        assert_eq!((r.files, r.size), (SPLIT as u64 * 3 + 1, (1 << 30) + SPLIT as u64 * 3));
        assert!(r.disk < 1 << 29);
    }

    #[test]
    fn hard_links_count_once() {
        let d = Temp::new("links");
        d.file("b/one", 1000);
        d.file("a/x", 1);
        fs::hard_link(d.0.join("b/one"), d.0.join("a/two")).unwrap();
        let find = Filter { exts: vec![], ..Default::default() };
        for _ in 0..5 {
            let (t, f) = scan(&d.0, Options { filter: Some(find.clone()), top: 10, types: true, ..Default::default() });
            let t = t.lock().unwrap();
            assert_eq!(t.node(ROOT).total.size, 1001);
            assert_eq!(t.node(t.find(&d.0.join("a")).unwrap()).total.size, 1001);
            assert_eq!((f.matched.size, f.matched.files, f.hits.len()), (1001, 2, 2));
            assert_eq!(f.types.values().map(|s| s.size).sum::<u64>(), 1001);
        }
    }

    #[test]
    fn unreadable_and_excluded() {
        let d = Temp::new("locked");
        d.file("no/x", 10);
        d.file("skip/x", 10);
        d.file("yes/x", 10);
        d.file("yes/x.tmp", 10);
        fs::set_permissions(d.0.join("no"), fs::Permissions::from_mode(0o000)).unwrap();
        let (t, _) = scan(&d.0, Options { excludes: vec!["skip".into(), "*.tmp".into()], ..Default::default() });
        fs::set_permissions(d.0.join("no"), fs::Permissions::from_mode(0o755)).unwrap();
        let t = t.lock().unwrap();
        let (unread, skipped) = t.trouble(ROOT);
        assert_eq!(skipped, [t.find(&d.0.join("skip")).unwrap()]);
        if unsafe { libc::getuid() } != 0 {
            assert_eq!(unread, [t.find(&d.0.join("no")).unwrap()]);
            assert_eq!(t.node(ROOT).total.size, 10);
        }
    }

    #[test]
    fn following_symlinks_counts_nothing_twice() {
        use std::os::unix::fs::symlink;
        let (d, far) = (Temp::new("follow"), Temp::new("follow-far"));
        d.file("real/x", 100);
        far.file("lib/y", 1000);
        far.file("lib/deep/z", 10_000);
        far.file("one", 5);
        symlink("real/x", d.0.join("x-again")).unwrap(); // in the scan already
        symlink(far.0.join("one"), d.0.join("one")).unwrap();
        symlink(far.0.join("one"), d.0.join("real/one-again")).unwrap();
        symlink(far.0.join("lib/deep"), d.0.join("a")).unwrap();
        symlink(far.0.join("lib"), d.0.join("b")).unwrap(); // holds what a points to
        symlink("..", d.0.join("real/up")).unwrap();
        symlink("self", d.0.join("self")).unwrap();
        symlink(&d.0, far.0.join("lib/home")).unwrap();
        for _ in 0..5 {
            let find = Some(Filter::default());
            let (t, f) = scan(&d.0, Options { follow: true, filter: find, top: 99, types: true, ..Default::default() });
            let t = t.lock().unwrap();
            let size = |p: &str| t.node(t.find(&d.0.join(p)).unwrap()).total.size;
            assert_eq!(t.node(ROOT).total.size, 11_105 + 4); // and the link to itself
            assert_eq!((size("a"), size("b"), size("real")), (10_000, 1000, 100));
            assert_eq!((f.matched.size, f.types.values().map(|s| s.size).sum::<u64>()), (11_105, 11_105));
            assert!(t.nodes.iter().all(|n| n.kind != Kind::Pending));
        }
        assert_eq!(scan(&d.0, Options::default()).0.lock().unwrap().trouble(ROOT).1.len(), 0);
    }

    #[test]
    fn progress_ends_at_all_of_it() {
        let d = Temp::new("far");
        for i in 0..40 {
            d.file(&format!("a{}/b{}/c{i}/f", i % 3, i % 7), 1);
        }
        let mut s = start(&d.0, Options::default()).unwrap();
        s.wait();
        assert_eq!(s.far.files(), 40);
        assert!((s.far.part() - 1.0).abs() < 1e-6, "{}", s.far.part());
        assert!(s.at().unwrap().starts_with(&d.0));
    }

    #[test]
    fn very_deep_paths() {
        // far past PATH_MAX, so it can only be reached a folder at a time
        let d = Temp::new("deep");
        let name = std::ffi::CString::new("d".repeat(200)).unwrap();
        let mut fds = vec![OwnedFd::from(fs::File::open(&d.0).unwrap())];
        for _ in 0..60 {
            let at = fds.last().unwrap().as_raw_fd();
            unsafe {
                assert_eq!(libc::mkdirat(at, name.as_ptr(), 0o755), 0);
                fds.push(OwnedFd::from_raw_fd(libc::openat(at, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY)));
            }
        }
        let (t, _) = scan(&d.0, Options::default());
        assert_eq!(t.lock().unwrap().node(ROOT).dirs, 60);
        assert!(t.lock().unwrap().trouble(ROOT).0.is_empty());
        for i in (0..60).rev() {
            unsafe { libc::unlinkat(fds[i].as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
        }
    }

    #[test]
    fn scanning_one_folder_again() {
        let d = Temp::new("again");
        d.file("a/x", 10);
        d.file("a/sub/y", 10);
        d.file("b/z", 5);
        fs::hard_link(d.0.join("a/x"), d.0.join("b/x")).unwrap();
        let (t, _) = scan(&d.0, Options::default());
        let a = t.lock().unwrap().find(&d.0.join("a")).unwrap();
        d.file("a/new", 100);
        fs::remove_file(d.0.join("a/x")).unwrap();
        again(t.clone(), a, Options::default()).unwrap().wait();
        let t = t.lock().unwrap();
        assert_eq!((t.node(a).total.size, t.node(ROOT).total.size), (110, 125));
        assert_eq!((t.node(a).total.files, t.node(ROOT).total.files), (2, 4));
    }

    #[test]
    fn finds_and_types() {
        let d = Temp::new("find");
        d.file("a.LOG", 30);
        d.file("b/c.log", 20);
        d.file("b/d.txt", 10);
        d.file("b/.hidden", 1);
        let f = Filter { exts: vec!["log".into()], apparent: true, ..Default::default() };
        let (_, f) = scan(&d.0, Options { filter: Some(f), top: 1, types: true, ..Default::default() });
        assert_eq!((f.matched.files, f.matched.size, f.hits.len()), (2, 50, 1));
        assert_eq!(&*f.hits.peek().unwrap().0.name, b"a.LOG");
        assert_eq!(f.types[b"log".as_slice()].files, 2);
        assert_eq!(f.types[b"".as_slice()].size, 1);
    }

    #[test]
    fn globs() {
        for (g, s, want) in [
            ("*.iso", "a.iso", true),
            ("*.iso", "a.iso.part", false),
            ("a*b*c", "aXbYbc", true),
            ("?[0-9][!x]", "a5y", true),
            ("?[0-9][!x]", "a5x", false),
            ("[ab", "[ab", true),
            ("\\*", "*", true),
            ("\\*", "x", false),
            ("**", "", true),
            ("", "a", false),
        ] {
            assert_eq!(glob(g.as_bytes(), s.as_bytes()), want, "{g} {s}");
        }
    }
}
