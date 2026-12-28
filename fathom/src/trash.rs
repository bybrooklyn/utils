//! Moving things to the desktop's trash and back, taken from lealand. Only the TUI uses this: none
//! of the commands do.

use crate::text;
use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Whether a command is on the PATH.
fn has(cmd: &str) -> bool {
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

/// Runs a command quietly; Ok when it succeeded, otherwise the first line it complained with.
fn run(c: &mut Command) -> Result<(), String> {
    let o = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| e.kind().to_string())?;
    if o.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&o.stderr);
    let why = why.lines().find(|l| !l.trim().is_empty()).unwrap_or("it failed").trim();
    // gio says "gio: file:///…: Unable to trash file …: Permission denied"; keep the last part
    Err(why.rsplit(": ").next().unwrap_or(why).to_string())
}

/// Moves a file or folder to the desktop's trash, where it can be put back from. Never deletes:
/// when no way of trashing works, the file stays where it is and the error comes back.
pub fn trash(path: &Path) -> Result<(), String> {
    // when they all fail, the first one's reason is the one to give
    let mut first = None;
    let mut tried = |r: Result<(), String>| r.map_err(|e| _ = first.get_or_insert(e)).is_ok();
    if has("gio") && tried(run(Command::new("gio").arg("trash").arg("--").arg(path))) {
        return Ok(());
    }
    for kio in ["kioclient", "kioclient6", "kioclient5"] {
        if has(kio) && tried(run(Command::new(kio).args(["--noninteractive", "move"]).arg(path).arg("trash:/"))) {
            return Ok(());
        }
    }
    if has("trash-put") && tried(run(Command::new("trash-put").arg("--").arg(path))) {
        return Ok(());
    }
    Err(first.unwrap_or_else(|| "no way to trash it here (gio, kioclient or trash-put)".into()))
}

/// Your own trash. Other disks have one each, at their top.
pub fn home_bin() -> PathBuf {
    env::var_os("XDG_DATA_HOME").map_or_else(|| text::home().join(".local/share"), PathBuf::from).join("Trash")
}

/// Whether a path is a trash or something in one.
pub fn in_bin(path: &Path) -> bool {
    let disks = |n: &OsStr| n == ".Trash" || n.as_bytes().starts_with(b".Trash-");
    path.starts_with(home_bin()) || path.iter().any(disks)
}

/// Takes a file or folder back out of the trash to where it was. The trash keeps a note of where
/// each thing came from (the freedesktop trash in ~/.local/share/Trash, or a disk's own
/// .Trash-<uid>).
pub fn untrash(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(format!("something new is at {}", text::tilde(path)));
    }
    let uid = unsafe { libc::getuid() };
    let mut bins = vec![home_bin()];
    bins.extend(path.ancestors().skip(1).flat_map(|a| [a.join(format!(".Trash-{uid}")), a.join(".Trash").join(uid.to_string())]));
    for (n, bin) in bins.iter().enumerate() {
        // a disk's own trash keeps paths from the disk's top
        let top = if n == 0 { Path::new("/") } else { path.ancestors().find(|a| bin.starts_with(a)).unwrap_or(Path::new("/")) };
        let Ok(rd) = fs::read_dir(bin.join("info")) else { continue };
        // the newest note for this path, in case it was trashed more than once
        let mut best: Option<(String, PathBuf)> = None;
        for e in rd.flatten() {
            let Ok(note) = fs::read_to_string(e.path()) else { continue };
            let field = |k: &str| note.lines().find_map(|l| l.strip_prefix(k)).map(str::trim).unwrap_or("").to_string();
            let date = field("DeletionDate=");
            if top.join(decode(&field("Path="))) == path && best.as_ref().is_none_or(|b| date > b.0) {
                best = Some((date, e.path()));
            }
        }
        if let Some((_, info)) = best {
            let file = bin.join("files").join(info.file_stem().unwrap_or_default());
            fs::rename(&file, path).map_err(|e| e.kind().to_string())?;
            let _ = fs::remove_file(&info);
            return Ok(());
        }
    }
    Err("it isn't in the trash any more".into())
}

/// %XX back to bytes, the way the trash's notes write a path.
fn decode(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok());
        if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(out).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_paths() {
        assert_eq!(decode("/a%20b/%E6%97%A5%zz%4"), PathBuf::from("/a b/日%zz%4"));
        assert!(in_bin(Path::new("/mnt/usb/.Trash-1000/files/x")));
        assert!(in_bin(&home_bin().join("files/x")));
        assert!(!in_bin(Path::new("/home/me/Trash")));
    }
}
