//! Scans kept in ~/.cache/fathom, so an agent asking several things about a big folder can say an
//! answer a few minutes old will do.

use crate::{
    text,
    tree::{Kind, NONE, ROOT, Sums, Tree},
};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"fathom1\n";
const HEAD: usize = 8 + 8 + 8 + 1 + 4;
const NODE: usize = 4 + 4 + 2 + 1 + 1 + 8 + 24;
const KEPT: usize = 4;

/// What's known about a saved scan without reading all of it.
#[derive(Clone, Debug, PartialEq)]
pub struct About {
    pub root: PathBuf,
    pub at: i64,
    pub ms: u64,
    pub one_fs: bool,
}

fn folder() -> PathBuf {
    env::var_os("XDG_CACHE_HOME").map_or_else(|| text::home().join(".cache"), PathBuf::from).join("fathom")
}

/// Keeps a scan, in place of an earlier one of the same folder, and drops all but the newest few.
pub fn save(t: &Tree, about: &About) -> io::Result<()> {
    save_in(&folder(), t, about)
}

fn save_in(dir: &Path, t: &Tree, about: &About) -> io::Result<()> {
    // the names of everything you have are nobody else's business
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let root = about.root.as_os_str().as_bytes();
    let mut b = Vec::with_capacity(HEAD + root.len() + 16 + t.names.len() + t.nodes.len() * NODE + 8);
    b.extend(MAGIC);
    b.extend(about.at.to_le_bytes());
    b.extend(about.ms.to_le_bytes());
    b.push(about.one_fs.into());
    b.extend((root.len() as u32).to_le_bytes());
    b.extend(root);
    b.extend((t.names.len() as u64).to_le_bytes());
    b.extend((t.nodes.len() as u64).to_le_bytes());
    b.extend(&t.names);
    for n in &t.nodes {
        b.extend(n.parent.to_le_bytes());
        b.extend(n.name_at.to_le_bytes());
        b.extend(n.name_len.to_le_bytes());
        b.push(n.kind as u8);
        b.push(u8::from(n.mount) | u8::from(n.gone) << 1);
        b.extend(n.mtime.to_le_bytes());
        for v in [n.own.disk, n.own.size, n.own.files] {
            b.extend(v.to_le_bytes());
        }
    }
    b.extend(check(&b).to_le_bytes());

    let name = format!("{:016x}{}", check(root), if about.one_fs { "-x" } else { "" });
    let tmp = dir.join(format!("{name}.{}", std::process::id()));
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    if let Err(e) = f.write_all(&b).and_then(|_| fs::rename(&tmp, dir.join(name))) {
        let _ = fs::remove_file(&tmp); // a full disk shouldn't be left fuller
        return Err(e);
    }
    let mut all = list(dir);
    all.sort_by_key(|(_, a)| -a.at);
    for (p, _) in all.iter().skip(KEPT) {
        let _ = fs::remove_file(p);
    }
    Ok(())
}

/// How many files a folder held at its last scan, or 0.
pub fn expected(root: &Path) -> u64 {
    counts().iter().find(|c| c.1 == root).map_or(0, |c| c.0)
}

/// Remembers how many files a folder holds, for the next scan's progress.
pub fn note(root: &Path, files: u64) {
    if root.as_os_str().as_bytes().contains(&b'\n') {
        return;
    }
    let mut all = counts();
    all.retain(|c| c.1 != root);
    all.insert(0, (files, root.to_path_buf()));
    all.truncate(50);
    let mut b = Vec::new();
    for (n, p) in all {
        b.extend(format!("{n}\t").bytes());
        b.extend(p.as_os_str().as_bytes());
        b.push(b'\n');
    }
    let dir = folder();
    let tmp = dir.join(format!("counts.{}", std::process::id()));
    let made = fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    let file = made.and_then(|_| fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp));
    if file.and_then(|mut f| f.write_all(&b)).and_then(|_| fs::rename(&tmp, dir.join("counts"))).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn counts() -> Vec<(u64, PathBuf)> {
    let b = fs::read(folder().join("counts")).unwrap_or_default();
    let one = |l: &[u8]| {
        let tab = l.iter().position(|c| *c == b'\t')?;
        let n = std::str::from_utf8(&l[..tab]).ok()?.parse().ok()?;
        Some((n, PathBuf::from(std::ffi::OsString::from_vec(l[tab + 1..].to_vec()))))
    };
    b.split(|c| *c == b'\n').filter_map(one).collect()
}

/// The saved scans in `dir`. Anything there that isn't one is left alone.
fn list(dir: &Path) -> Vec<(PathBuf, About)> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.path(), about(&e.path())?))).collect()
}

fn about(p: &Path) -> Option<About> {
    let mut f = fs::File::open(p).ok()?;
    let mut h = [0; HEAD];
    f.read_exact(&mut h).ok()?;
    if &h[..8] != MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(h[25..29].try_into().ok()?) as usize;
    let mut root = vec![0; (len < 1 << 20).then_some(len)?];
    f.read_exact(&mut root).ok()?;
    Some(About {
        root: PathBuf::from(std::ffi::OsString::from_vec(root)),
        at: i64::from_le_bytes(h[8..16].try_into().ok()?),
        ms: u64::from_le_bytes(h[16..24].try_into().ok()?),
        one_fs: h[24] != 0,
    })
}

/// The newest saved scan that has `path` in it and is no older than `max_age` seconds, and where
/// in it the path is.
pub fn load(path: &Path, one_fs: bool, max_age: i64) -> Option<(Tree, About, u32)> {
    load_from(&folder(), path, one_fs, max_age)
}

fn load_from(dir: &Path, path: &Path, one_fs: bool, max_age: i64) -> Option<(Tree, About, u32)> {
    let mut all = list(dir);
    all.retain(|(_, a)| path.starts_with(&a.root) && a.one_fs == one_fs && (0..=max_age).contains(&(text::now() - a.at)));
    all.sort_by_key(|(_, a)| -a.at);
    all.into_iter().find_map(|(p, a)| {
        let t = read(&fs::read(p).ok()?, &a)?;
        let id = t.find(path)?;
        // a folder it left out or couldn't read may well be readable when asked for by name
        matches!(t.node(id).kind, Kind::Dir | Kind::Partial).then_some((t, a, id))
    })
}

fn read(b: &[u8], a: &About) -> Option<Tree> {
    let (b, sum) = b.split_at_checked(b.len().checked_sub(8)?)?;
    if check(b) != u64::from_le_bytes(sum.try_into().ok()?) {
        return None;
    }
    let mut b = b.get(HEAD + a.root.as_os_str().len()..)?;
    let mut take = |n: usize| {
        let (x, rest) = b.split_at_checked(n)?;
        b = rest;
        Some(x)
    };
    let names = u64::from_le_bytes(take(8)?.try_into().ok()?) as usize;
    let count = u64::from_le_bytes(take(8)?.try_into().ok()?) as usize;
    let names = take(names)?.to_vec();
    let nodes = take(count.checked_mul(NODE)?)?;
    let mut t = Tree { root: a.root.clone(), names, ..Default::default() };
    t.nodes.reserve(count);
    for (i, n) in nodes.as_chunks::<NODE>().0.iter().enumerate() {
        let u32_at = |i: usize| u32::from_le_bytes(n[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(n[i..i + 8].try_into().unwrap());
        let (parent, name_at, name_len) = (u32_at(0), u32_at(4), u16::from_le_bytes([n[8], n[9]]));
        let placed = if i == 0 { parent == NONE } else { parent == NONE && n[11] & 2 != 0 || (parent as usize) < i };
        if !placed || name_at as usize + name_len as usize > t.names.len() {
            return None;
        }
        let own = Sums { disk: u64_at(20), size: u64_at(28), files: u64_at(36) };
        let id = t.push(parent, b"", Kind::from_u8(n[10])?, own, u64_at(12) as i64);
        let node = t.node_mut(id);
        (node.name_at, node.name_len, node.mount, node.gone) = (name_at, name_len, n[11] & 1 != 0, n[11] & 2 != 0);
    }
    if t.nodes.is_empty() {
        return None;
    }
    t.roll_up();
    debug_assert!(t.is_dir(ROOT));
    Some(t)
}

/// A quick checksum, eight bytes at a time: enough to notice a file cut short or damaged.
fn check(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ b.len() as u64;
    for c in b.chunks(8) {
        let mut w = [0; 8];
        w[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::Temp;

    fn sample(root: &str) -> Tree {
        let mut t = Tree::new(root.into());
        t.node_mut(ROOT).kind = Kind::Dir;
        let a = t.push(ROOT, b"a", Kind::Dir, Sums { disk: 1, size: 2, files: 3 }, 9);
        t.push(a, b"\xffbig", Kind::File, Sums { disk: 10, size: 20, files: 1 }, 8);
        t.push(ROOT, b"locked", Kind::Unreadable, Sums::default(), 0);
        t.roll_up();
        t
    }

    #[test]
    fn saves_and_loads() {
        let d = Temp::new("saved");
        let about = About { root: "/r".into(), at: text::now() - 60, ms: 5, one_fs: false };
        save_in(&d.0, &sample("/r"), &about).unwrap();
        let (t, a, id) = load_from(&d.0, Path::new("/r/a"), false, 100).unwrap();
        assert_eq!((a, t.node(id).total), (about.clone(), Sums { disk: 11, size: 22, files: 4 }));
        assert_eq!(t.kids(id).count(), 1);
        assert!(load_from(&d.0, Path::new("/r/a"), false, 30).is_none()); // too old
        assert!(load_from(&d.0, Path::new("/r/a"), true, 100).is_none());
        assert!(load_from(&d.0, Path::new("/r/locked"), false, 100).is_none());
        assert!(load_from(&d.0, Path::new("/rest"), false, 100).is_none());
        // only the newest few are kept, and nothing else in the folder is touched
        fs::write(d.0.join("mine"), "x").unwrap();
        for i in 0..6 {
            save_in(&d.0, &sample("/r"), &About { root: format!("/{i}").into(), at: text::now() - i, ..about.clone() }).unwrap();
        }
        assert_eq!(list(&d.0).len(), KEPT);
        assert!(d.0.join("mine").exists());
    }

    #[test]
    fn damaged_files_are_ignored() {
        let d = Temp::new("damaged");
        save_in(&d.0, &sample("/r"), &About { root: "/r".into(), at: text::now(), ms: 5, one_fs: false }).unwrap();
        let p = list(&d.0)[0].0.clone();
        let good = fs::read(&p).unwrap();
        for cut in 0..good.len() {
            fs::write(&p, &good[..cut]).unwrap();
            assert!(load_from(&d.0, Path::new("/r"), false, 100).is_none(), "cut at {cut}");
        }
        for i in 29..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x10;
            fs::write(&p, bad).unwrap();
            assert!(load_from(&d.0, Path::new("/r"), false, 100).is_none(), "changed at {i}");
        }
    }
}
