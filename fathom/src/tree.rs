//! The scanned tree, kept small: every folder is in it, but only files of 1 MiB and up. Smaller ones
//! are added to the folder they're in, so eight million files don't need eight million entries.

use std::{cmp::Ordering, collections::HashSet, ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};

/// Files this big get an entry of their own.
pub const KEEP: u64 = 1 << 20;
pub const NONE: u32 = u32::MAX;
pub const ROOT: u32 = 0;

/// What some files add up to: bytes on disk, bytes of content, and how many there are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sums {
    pub disk: u64,
    pub size: u64,
    pub files: u64,
}

impl Sums {
    pub fn add(&mut self, o: Sums) {
        self.disk += o.disk;
        self.size += o.size;
        self.files += o.files;
    }

    pub fn sub(&mut self, o: Sums) {
        self.disk = self.disk.saturating_sub(o.disk);
        self.size = self.size.saturating_sub(o.size);
        self.files = self.files.saturating_sub(o.files);
    }

    /// The size being shown: on disk, or apparent.
    pub fn by(&self, apparent: bool) -> u64 {
        if apparent { self.size } else { self.disk }
    }
}

/// What an entry is, and for a folder that wasn't gone into, why.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Kind {
    File,
    Dir,
    Pending, // a folder not read yet
    Unreadable,
    Partial, // read, but something in it couldn't be
    Excluded,
    Snapshot,
    Counted, // the same files are counted somewhere else in this scan
    OtherDisk,
    Virtual,
    Network,
    Fuse,
    Memory,
    Image,
}

impl Kind {
    const ALL: [Kind; 14] = [
        Kind::File,
        Kind::Dir,
        Kind::Pending,
        Kind::Unreadable,
        Kind::Partial,
        Kind::Excluded,
        Kind::Snapshot,
        Kind::Counted,
        Kind::OtherDisk,
        Kind::Virtual,
        Kind::Network,
        Kind::Fuse,
        Kind::Memory,
        Kind::Image,
    ];

    pub fn from_u8(n: u8) -> Option<Kind> {
        Kind::ALL.get(n as usize).copied()
    }

    /// Why a folder was left out, or None when it wasn't.
    pub fn skipped(self) -> Option<&'static str> {
        Some(match self {
            Kind::Excluded => "excluded",
            Kind::Snapshot => "read-only snapshot",
            Kind::Counted => "counted elsewhere",
            Kind::OtherDisk => "another filesystem",
            Kind::Virtual => "made up by the kernel",
            Kind::Network => "network mount",
            Kind::Fuse => "FUSE mount",
            Kind::Memory => "in memory",
            Kind::Image => "mounted image",
            _ => return None,
        })
    }

    /// Whether something in this folder is missing from the totals because it couldn't be read.
    pub fn unread(self) -> bool {
        matches!(self, Kind::Unreadable | Kind::Partial)
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: u32,
    pub next: u32,  // the next entry in the same folder
    pub first: u32, // the first entry in this one
    pub name_at: u32,
    pub name_len: u16,
    pub kind: Kind,
    pub gone: bool,  // trashed, or replaced by a newer scan
    pub mount: bool, // something is mounted here
    pub link: bool,  // a symlink that was followed
    pub bad: bool,   // something under this folder couldn't be read
    pub dirs: u32,   // folders under this one
    pub mtime: i64,
    pub own: Sums,   // the folder itself and the small files right in it; for a file, the file
    pub total: Sums, // own and everything under it
}

impl Node {
    fn blank() -> Node {
        Node {
            parent: NONE,
            next: NONE,
            first: NONE,
            name_at: 0,
            name_len: 0,
            kind: Kind::Pending,
            gone: false,
            mount: false,
            link: false,
            bad: false,
            dirs: 0,
            mtime: 0,
            own: Sums::default(),
            total: Sums::default(),
        }
    }
}

/// A file with more than one name: hard links, and with -L symlinks too. Each is counted once, under the first of its names in path order.
#[derive(Clone, Debug)]
pub struct Link {
    pub id: (u64, u64), // device and inode
    disk: u64,
    size: u64,
    pub mtime: i64,
    pub dir: u32,
    name_at: u32,
    counted: u32, // the file's own entry, or the folder it was added to, or NONE
    name_len: u16,
    pub gone: bool,
    pub symlink: bool,
    pub other: bool, // a symlink to a file that's in the scan anyway, so never the name it counts under
}

impl Link {
    /// Whether this is the name the file is counted under.
    pub fn counts(&self) -> bool {
        self.counted != NONE
    }

    pub fn sums(&self) -> Sums {
        Sums { disk: self.disk, size: self.size, files: 1 }
    }

    pub fn name<'a>(&self, names: &'a [u8]) -> &'a [u8] {
        &names[self.name_at as usize..][..self.name_len as usize]
    }
}

/// What a scanning thread found, kept aside so the tree is locked once for many folders. Entries
/// are numbered before they're written, so batches can arrive in any order.
#[derive(Default)]
pub struct Batch {
    made: Vec<Node>,
    names: Vec<u8>,
    read: Vec<(u32, Sums, Option<Kind>, i64)>,
    gone: Vec<u32>,
    links: Vec<Link>,
}

impl Batch {
    pub fn len(&self) -> usize {
        self.made.len() + self.read.len() + self.links.len()
    }

    /// A new entry, `id`, in the folder `parent`.
    #[allow(clippy::too_many_arguments)]
    pub fn make(&mut self, id: u32, parent: u32, name: &[u8], kind: Kind, own: Sums, mtime: i64, mount: bool) {
        let name_at = self.names.len() as u32;
        self.names.extend_from_slice(name);
        let blank = Node::blank();
        // `next` carries the number until it's written
        self.made.push(Node { parent, next: id, name_at, name_len: name.len() as u16, kind, mount, mtime, own, ..blank });
    }

    /// What a folder, or part of one, held.
    pub fn read(&mut self, id: u32, own: Sums, kind: Option<Kind>, mtime: i64) {
        self.read.push((id, own, kind, mtime));
    }

    /// A name of a file that has several.
    pub fn link(&mut self, id: (u64, u64), dir: u32, name: &[u8], sums: Sums, mtime: i64) -> &mut Link {
        let (name_at, name_len) = (self.names.len() as u32, name.len() as u16);
        self.names.extend_from_slice(name);
        let (disk, size) = (sums.disk, sums.size);
        self.links.push(Link { id, disk, size, mtime, dir, name_at, counted: NONE, name_len, gone: false, symlink: false, other: false });
        self.links.last_mut().unwrap()
    }

    pub fn gone(&mut self, id: u32) {
        self.gone.push(id);
    }
}

#[derive(Default)]
pub struct Tree {
    pub root: PathBuf,
    pub nodes: Vec<Node>,
    pub names: Vec<u8>,
    pub links: Vec<Link>,
}

impl Tree {
    pub fn new(root: PathBuf) -> Tree {
        let mut t = Tree { root, ..Default::default() };
        t.push(NONE, b"", Kind::Pending, Sums::default(), 0);
        t
    }

    pub fn push(&mut self, parent: u32, name: &[u8], kind: Kind, own: Sums, mtime: i64) -> u32 {
        let id = self.nodes.len() as u32;
        let name_at = self.names.len() as u32;
        self.names.extend_from_slice(name);
        let next = match self.nodes.get_mut(parent as usize) {
            Some(p) => std::mem::replace(&mut p.first, id),
            None => NONE,
        };
        let name_len = name.len() as u16;
        self.nodes.push(Node { parent, next, name_at, name_len, kind, mtime, own, total: own, ..Node::blank() });
        id
    }

    /// Writes a batch in. A folder can be read before the batch that made it gets here, so nothing
    /// already known about an entry is overwritten.
    pub fn take(&mut self, b: &mut Batch) {
        let base = self.names.len() as u32;
        self.names.append(&mut b.names);
        let ids = b.made.iter().map(|m| m.next).chain(b.read.iter().map(|r| r.0));
        let most = ids.max().map_or(0, |m| m as usize + 1);
        if most > self.nodes.len() {
            self.nodes.resize(most, Node::blank());
        }
        for m in b.made.drain(..) {
            let next = std::mem::replace(&mut self.nodes[m.parent as usize].first, m.next);
            let n = &mut self.nodes[m.next as usize];
            (n.parent, n.next, n.name_at, n.name_len, n.mount) = (m.parent, next, base + m.name_at, m.name_len, m.mount);
            n.own.add(m.own);
            n.mtime = n.mtime.max(m.mtime);
            if n.kind == Kind::Pending {
                n.kind = m.kind;
            }
        }
        for (id, own, kind, mtime) in b.read.drain(..) {
            let n = &mut self.nodes[id as usize];
            n.own.add(own);
            if let Some(k) = kind {
                // parts of a folder come in separately, and one of them may have said something was wrong
                if n.kind != Kind::Partial {
                    n.kind = k;
                }
                n.mtime = n.mtime.max(mtime);
            }
        }
        self.links.extend(b.links.drain(..).map(|l| Link { name_at: base + l.name_at, ..l }));
        for id in b.gone.drain(..) {
            if id as usize >= self.nodes.len() {
                self.nodes.resize(id as usize + 1, Node::blank());
            }
            self.nodes[id as usize].gone = true;
        }
    }

    pub fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn node_mut(&mut self, id: u32) -> &mut Node {
        &mut self.nodes[id as usize]
    }

    pub fn name(&self, id: u32) -> &[u8] {
        let n = self.node(id);
        &self.names[n.name_at as usize..][..n.name_len as usize]
    }

    pub fn path(&self, id: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut at = id;
        while at != ROOT {
            parts.push(self.name(at));
            at = self.node(at).parent;
        }
        let mut p = self.root.clone();
        p.extend(parts.iter().rev().map(|n| OsStr::from_bytes(n)));
        p
    }

    /// The path of an entry that may not have been written in yet, while a scan is under way.
    pub fn path_so_far(&self, id: u32) -> Option<PathBuf> {
        let mut at = id;
        while at != ROOT {
            at = self.nodes.get(at as usize)?.parent;
        }
        Some(self.path(id))
    }

    /// What's right in a folder, in no order, without what's gone.
    pub fn kids(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let step = |id: u32| (id != NONE).then_some(id);
        std::iter::successors(step(self.node(id).first), move |&k| step(self.node(k).next)).filter(|&k| !self.node(k).gone)
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.node(id).kind != Kind::File
    }

    /// Whether `id` is `top` or somewhere under it.
    pub fn under(&self, mut id: u32, top: u32) -> bool {
        // an entry always comes after the folder it's in
        while id > top && id != NONE {
            id = self.node(id).parent;
        }
        id == top
    }

    /// Whether `id` or a folder it's in is gone.
    pub fn is_gone(&self, mut id: u32) -> bool {
        while id != NONE {
            if self.node(id).gone {
                return true;
            }
            id = self.node(id).parent;
        }
        false
    }

    /// Finds the entry for a path under the root.
    pub fn find(&self, path: &std::path::Path) -> Option<u32> {
        let rel = path.strip_prefix(&self.root).ok()?;
        rel.components().try_fold(ROOT, |at, c| self.kids(at).find(|&k| self.name(k) == c.as_os_str().as_bytes()))
    }

    /// Adds every folder's contents up into it. One pass from the end, since an entry always comes
    /// after the folder it's in.
    pub fn roll_up(&mut self) {
        for n in &mut self.nodes {
            (n.total, n.dirs, n.bad) = (n.own, 0, false);
        }
        for i in (1..self.nodes.len()).rev() {
            let n = &self.nodes[i];
            if n.gone || n.parent == NONE {
                continue; // trashed, or not written in yet
            }
            let bad = n.bad || n.kind.unread();
            let (parent, total, dirs) = (n.parent as usize, n.total, n.dirs + u32::from(n.kind != Kind::File));
            self.nodes[parent].total.add(total);
            self.nodes[parent].dirs += dirs;
            self.nodes[parent].bad |= bad;
        }
    }

    /// Decides which name each hard-linked file is counted under, taking back what was decided
    /// before. Always the first in path order, so two scans of the same files agree.
    pub fn settle_links(&mut self) {
        let mut links = std::mem::take(&mut self.links);
        for l in &mut links {
            match std::mem::replace(&mut l.counted, NONE) {
                NONE => {}
                id if id == l.dir => self.node_mut(id).own.sub(l.sums()),
                id => self.node_mut(id).gone = true,
            }
        }
        // most folders hold many links, so look each one up only once
        let mut dirs: Vec<u32> = links.iter().map(|l| l.dir).collect();
        dirs.sort_unstable();
        dirs.dedup();
        let gone: HashSet<u32> = dirs.into_iter().filter(|&d| self.is_gone(d)).collect();
        if !gone.is_empty() {
            links.retain(|l| !gone.contains(&l.dir) || self.kept_for_undo(l.dir));
        }
        links.sort_unstable_by_key(|l| l.id);
        for names in links.chunk_by_mut(|a, b| a.id == b.id) {
            let here = names.iter_mut().filter(|l| !l.gone && !l.other && (gone.is_empty() || !gone.contains(&l.dir)));
            let Some(l) = here.min_by(|a, b| self.link_order(a, b)) else { continue };
            l.counted = if l.size.max(l.disk) >= KEEP {
                let name = l.name(&self.names).to_vec();
                let id = self.push(l.dir, &name, Kind::File, l.sums(), l.mtime);
                self.node_mut(id).link = l.symlink;
                id
            } else {
                self.node_mut(l.dir).own.add(l.sums());
                l.dir
            };
        }
        self.links = links;
    }

    /// A folder that was trashed can come back; one a newer scan replaced (it has no name in its
    /// parent's list any more) can't.
    fn kept_for_undo(&self, mut id: u32) -> bool {
        while id != ROOT {
            let n = self.node(id);
            if n.gone && n.next == id {
                return false;
            }
            id = n.parent;
        }
        true
    }

    /// Which of two names comes first in path order, found from where their folders part ways.
    fn link_order(&self, a: &Link, b: &Link) -> Ordering {
        let (mut x, mut y) = (a.dir, b.dir);
        let (mut xn, mut yn) = (a.name(&self.names), b.name(&self.names));
        while x != y {
            // the later entry can't be a folder the other is in, so step up from it
            if x > y {
                (xn, x) = (self.name(x), self.node(x).parent);
            } else {
                (yn, y) = (self.name(y), self.node(y).parent);
            }
        }
        xn.cmp(yn)
    }

    /// Empties a folder so it can be scanned again.
    pub fn clear(&mut self, id: u32) {
        let mut at = self.node(id).first;
        while at != NONE {
            let next = self.node(at).next;
            let n = self.node_mut(at);
            (n.gone, n.next) = (true, at); // pointing at itself: gone for good
            at = next;
        }
        for l in &mut self.links {
            if l.dir == id && l.counted == id {
                l.counted = NONE;
            }
        }
        self.links.retain(|l| l.dir != id);
        let n = self.node_mut(id);
        (n.first, n.own, n.kind) = (NONE, Sums::default(), Kind::Pending);
    }

    /// `top` and everything in it that isn't gone, each folder before what's in it.
    pub fn all_under(&self, top: u32) -> Vec<u32> {
        let mut here = vec![false; self.nodes.len() - top as usize];
        let mut out = Vec::new();
        for id in top..self.nodes.len() as u32 {
            let n = self.node(id);
            let inside = n.parent != NONE && n.parent >= top && here[(n.parent - top) as usize];
            if id == top || (inside && !n.gone) {
                here[(id - top) as usize] = true;
                out.push(id);
            }
        }
        out
    }

    /// Folders that were read badly or left out, under `top`.
    pub fn trouble(&self, top: u32) -> (Vec<u32>, Vec<u32>) {
        let (mut unread, mut skipped) = (Vec::new(), Vec::new());
        for id in top..self.nodes.len() as u32 {
            let k = self.node(id).kind;
            if (k.unread() || k.skipped().is_some()) && self.under(id, top) && !self.is_gone(id) {
                if k.unread() { unread.push(id) } else { skipped.push(id) }
            }
        }
        (unread, skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sums(n: u64) -> Sums {
        Sums { disk: n, size: n, files: 1 }
    }

    #[test]
    fn totals_and_gone() {
        let mut t = Tree::new("/r".into());
        let a = t.push(ROOT, b"a", Kind::Dir, sums(10), 0);
        let b = t.push(a, b"b", Kind::File, sums(5), 0);
        t.push(ROOT, b"c", Kind::File, sums(7), 0);
        t.roll_up();
        assert_eq!((t.node(ROOT).total, t.node(ROOT).dirs), (Sums { disk: 22, size: 22, files: 3 }, 1));
        assert_eq!(t.path(b), PathBuf::from("/r/a/b"));
        assert_eq!(t.find("/r/a/b".as_ref()), Some(b));
        assert!(t.under(b, a) && !t.under(a, b));
        t.node_mut(a).gone = true;
        t.roll_up();
        assert_eq!(t.node(ROOT).total.disk, 7);
        assert_eq!(t.find("/r/a/b".as_ref()), None);
        t.node_mut(a).gone = false;
        t.roll_up();
        assert_eq!(t.node(ROOT).total.disk, 22);
    }

    #[test]
    fn a_hard_link_moves_to_its_other_name() {
        let mut t = Tree::new("/r".into());
        let z = t.push(ROOT, b"z", Kind::Dir, Sums::default(), 0);
        let a = t.push(ROOT, b"a", Kind::Dir, Sums::default(), 0);
        for (big, id) in [(false, 1), (true, 2)] {
            let s = if big { sums(KEEP) } else { sums(100) };
            let mut b = Batch::default();
            b.link((0, id), z, b"f", s, 0);
            b.link((0, id), a, b"f", s, 0);
            t.take(&mut b);
        }
        let go = |t: &mut Tree| {
            t.settle_links();
            t.roll_up();
            (t.node(a).total.disk, t.node(z).total.disk)
        };
        assert_eq!(go(&mut t), (KEEP + 100, 0));
        assert_eq!(go(&mut t), (KEEP + 100, 0)); // settling twice changes nothing
        t.node_mut(a).gone = true;
        go(&mut t);
        assert_eq!((t.node(z).total.disk, t.node(ROOT).total.disk), (KEEP + 100, KEEP + 100));
        t.node_mut(a).gone = false;
        assert_eq!(go(&mut t), (KEEP + 100, 0));
        t.clear(a);
        assert_eq!(go(&mut t), (0, KEEP + 100));
    }
}
