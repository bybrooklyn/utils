//! What's mounted where, and which of it a scan goes into: real disks, each once.

use crate::tree::Kind;
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub path: PathBuf,
    pub dev: String,   // major:minor
    pub root: PathBuf, // the part of the filesystem that's mounted here
    pub fs: String,
    pub source: String,
}

impl Mount {
    /// Why a scan that comes across this mount leaves it out, or None for a real disk.
    pub fn skip(&self) -> Option<Kind> {
        Some(match self.fs.as_str() {
            "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "ncpfs" | "fuse.sshfs" | "fuse.rclone" => Kind::Network,
            "tmpfs" | "ramfs" => Kind::Memory,
            "overlay" => Kind::Counted, // its layers are ordinary folders somewhere else
            "squashfs" | "erofs" | "iso9660" | "udf" => Kind::Image,
            "fuseblk" | "zfs" | "bcachefs" => return None,
            f if f.starts_with("fuse") => Kind::Fuse,
            _ if self.source.starts_with("/dev/") => return None,
            _ => Kind::Virtual,
        })
    }
}

/// Everything mounted, from /proc/self/mountinfo. Of two mounts on one folder, the later is on top.
pub fn all() -> Vec<Mount> {
    parse(&fs::read("/proc/self/mountinfo").unwrap_or_default())
}

fn parse(info: &[u8]) -> Vec<Mount> {
    let mut v: Vec<Mount> = Vec::new();
    for line in info.split(|b| *b == b'\n') {
        let f: Vec<&[u8]> = line.split(|b| *b == b' ').collect();
        let Some(dash) = f.iter().position(|x| *x == b"-") else { continue };
        if dash < 6 || f.len() < dash + 3 {
            continue;
        }
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let path = PathBuf::from(unescape(f[4]));
        v.retain(|m| m.path != path);
        v.push(Mount { path, dev: text(f[2]), root: unescape(f[3]).into(), fs: text(f[dash + 1]), source: text(f[dash + 2]) });
    }
    v
}

/// mountinfo writes a space as \040, and tabs, newlines and backslashes the same way.
fn unescape(s: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let code = (s[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|d| std::str::from_utf8(d).ok());
        if let Some(b) = code.and_then(|d| u8::from_str_radix(d, 8).ok()) {
            out.push(b);
            i += 4;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    OsString::from_vec(out)
}

/// The mount a path is on.
pub fn of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts.iter().filter(|m| path.starts_with(&m.path)).max_by_key(|m| m.path.components().count())
}

/// The mounts under a scan's root, as steps down from it, so the walk knows what a folder is before
/// touching it: asking a dead network mount anything can hang.
#[derive(Debug, Default)]
pub struct Step {
    name: OsString,
    kids: Vec<u32>,
    pub mounted: Option<Result<PathBuf, Kind>>, // go in, or why not
}

#[derive(Debug)]
pub struct Steps(Vec<Step>);

impl Steps {
    pub fn new(root: &Path, one_fs: bool, mounts: &[Mount]) -> Steps {
        let mut steps = Steps(vec![Step::default()]);
        // what each filesystem already shows of itself inside this scan
        let mut shown: Vec<(&str, PathBuf)> = Vec::new();
        if let Some(base) = of(mounts, root) {
            shown.push((&base.dev, base.root.join(root.strip_prefix(&base.path).unwrap_or(Path::new("")))));
        }
        let mut inside: Vec<&Mount> = mounts.iter().filter(|m| m.path != root && m.path.starts_with(root)).collect();
        // a whole filesystem before a folder of it mounted again
        inside.sort_by_key(|m| (m.root.components().count(), m.path.components().count(), m.path.clone()));
        for m in inside {
            let again = shown.iter().any(|(d, r)| *d == m.dev && m.root.starts_with(r));
            let what = match m.skip() {
                Some(k) => Err(k),
                None if one_fs => Err(Kind::OtherDisk),
                None if again => Err(Kind::Counted),
                None => {
                    shown.push((&m.dev, m.root.clone()));
                    Ok(m.path.clone())
                }
            };
            let mut at = 0;
            for c in m.path.strip_prefix(root).unwrap_or(&m.path).components() {
                at = match steps.down(at, c.as_os_str().as_bytes()) {
                    Some(k) => k,
                    None => {
                        steps.0.push(Step { name: c.as_os_str().into(), ..Default::default() });
                        let k = steps.0.len() as u32 - 1;
                        steps.0[at as usize].kids.push(k);
                        k
                    }
                };
            }
            steps.0[at as usize].mounted = Some(what);
        }
        steps
    }

    pub fn down(&self, at: u32, name: &[u8]) -> Option<u32> {
        let kids = &self.0[at as usize].kids;
        kids.iter().copied().find(|&k| self.0[k as usize].name == OsStr::from_bytes(name))
    }

    pub fn at(&self, at: u32) -> &Step {
        &self.0[at as usize]
    }

    /// The names in a folder that lead to a mount worth going into: a USB disk in /run/media is
    /// still scanned though /run itself is only memory.
    pub fn leads(&self, at: u32) -> Vec<(u32, &[u8])> {
        let kids = self.0[at as usize].kids.iter().copied();
        kids.filter(|&k| matches!(self.at(k).mounted, Some(Ok(_))) || !self.leads(k).is_empty())
            .map(|k| (k, self.at(k).name.as_bytes()))
            .collect()
    }

    /// The mounts the scan goes into.
    pub fn entered(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.iter().filter_map(|s| s.mounted.as_ref()?.as_ref().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &[u8] = b"\
30 1 0:28 /@ / rw shared:1 - btrfs /dev/nvme0n1p2 rw
31 30 0:29 / /proc rw shared:2 - proc proc rw
32 30 0:28 /@home /home rw shared:3 - btrfs /dev/nvme0n1p2 rw
33 32 0:28 /@home/me/pics /home/me/my\\040pics rw - btrfs /dev/nvme0n1p2 rw
34 30 0:50 / /mnt/nas rw - nfs4 nas:/x rw
35 30 8:1 / /mnt/usb rw - exfat /dev/sda1 rw
36 30 0:51 / /tmp rw - tmpfs tmpfs rw
garbage
";

    fn what(s: &Steps, path: &str) -> Option<Result<PathBuf, Kind>> {
        let at = path.split('/').try_fold(0, |at, n| s.down(at, n.as_bytes()))?;
        s.at(at).mounted.clone()
    }

    #[test]
    fn real_disks_once() {
        let m = parse(INFO);
        assert_eq!(m.len(), 7);
        let s = Steps::new(Path::new("/"), false, &m);
        assert_eq!(what(&s, "home"), Some(Ok("/home".into())));
        assert_eq!(what(&s, "home/me/my pics"), Some(Err(Kind::Counted)));
        assert_eq!(what(&s, "proc"), Some(Err(Kind::Virtual)));
        assert_eq!(what(&s, "mnt/nas"), Some(Err(Kind::Network)));
        assert_eq!(what(&s, "mnt/usb"), Some(Ok("/mnt/usb".into())));
        assert_eq!(what(&s, "tmp"), Some(Err(Kind::Memory)));
        assert_eq!(what(&s, "mnt"), None);
        assert_eq!(what(&Steps::new(Path::new("/"), true, &m), "home"), Some(Err(Kind::OtherDisk)));
        assert_eq!(what(&Steps::new(Path::new("/home/me"), false, &m), "my pics"), Some(Err(Kind::Counted)));
        assert_eq!(of(&m, Path::new("/home/x")).unwrap().path, Path::new("/home"));
    }
}
