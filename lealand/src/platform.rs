//! What differs between Linux and macOS: the clipboard, the trash, opening things with their
//! default app, and telling a real program from a file that merely has its exec bit set.
//! Each tool is looked for before it's used, so a missing one falls through to the next.

use std::{
    env,
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Whether a command is on the PATH (or is a path that exists).
pub fn has(cmd: &str) -> bool {
    if cmd.contains('/') {
        return Path::new(cmd).is_file();
    }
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

/// Puts text on the clipboard.
pub fn copy(text: &OsStr) -> Result<(), String> {
    let tools: Vec<(&str, &[&str])> = if cfg!(target_os = "macos") {
        vec![("pbcopy", &[])]
    } else {
        let mut v: Vec<(&str, &[&str])> = Vec::new();
        if env::var_os("WAYLAND_DISPLAY").is_some() {
            v.push(("wl-copy", &[]));
        }
        v.push(("xclip", &["-selection", "clipboard"]));
        v.push(("xsel", &["--clipboard", "--input"]));
        v
    };
    let Some((cmd, args)) = tools.into_iter().find(|(c, _)| has(c)) else {
        return Err(if cfg!(target_os = "macos") { "pbcopy is missing".into() } else { "needs wl-copy, xclip or xsel".into() });
    };
    let mut child = Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("{cmd}: {}", e.kind()))?;
    child.stdin.take().map(|mut i| i.write_all(text.as_encoded_bytes()));
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err(format!("{cmd} failed")),
    }
}

/// Moves a file or folder to the desktop's trash, where it can be put back from. Never deletes:
/// when no way of trashing works, the file stays where it is and the error comes back.
pub fn trash(path: &Path) -> Result<(), String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut last = None;
    let mut tried = |r: Result<(), String>| match r {
        Ok(()) => true,
        Err(e) => {
            last = Some(e);
            false
        }
    };
    if cfg!(target_os = "macos") {
        // the trash command (built in since macOS 14, or from Homebrew), then Finder itself, which
        // lets Put Back work. The path goes to osascript as an argument, never into the script.
        if has("trash") && tried(run(Command::new("trash").arg(&path))) {
            return Ok(());
        }
        let script = ["on run argv", "set f to POSIX file (item 1 of argv)", "tell application \"Finder\" to delete f", "end run"];
        let mut c = Command::new("osascript");
        for l in script {
            c.arg("-e").arg(l);
        }
        if tried(run(c.arg(&path))) {
            return Ok(());
        }
    } else {
        if has("gio") && tried(run(Command::new("gio").arg("trash").arg("--").arg(&path))) {
            return Ok(());
        }
        for kio in ["kioclient", "kioclient6", "kioclient5"] {
            if has(kio) && tried(run(Command::new(kio).args(["--noninteractive", "move"]).arg(&path).arg("trash:/"))) {
                return Ok(());
            }
        }
        if has("trash-put") && tried(run(Command::new("trash-put").arg("--").arg(&path))) {
            return Ok(());
        }
    }
    Err(last.unwrap_or_else(|| "no way to trash it here (gio, kioclient or trash-put)".into()))
}

/// The command that opens a file or link with its default app.
pub fn opener() -> &'static str {
    if cfg!(target_os = "macos") { "open" } else { "xdg-open" }
}

/// Whether a file with an exec bit is really a program: an ELF or Mach-O binary, or a script
/// with a #! line. Text files copied from a USB stick or a zip often have the bit set anyway,
/// and those should open, not run.
pub fn runnable(path: &Path) -> bool {
    let mut head = [0u8; 8];
    let Ok(n) = File::open(path).and_then(|mut f| f.read(&mut head)) else { return false };
    let head = &head[..n];
    if head.starts_with(b"#!") || head.starts_with(b"\x7fELF") {
        return true;
    }
    if head.len() < 8 {
        return false;
    }
    let magic = u32::from_be_bytes(head[..4].try_into().unwrap());
    match magic {
        0xfeedface | 0xfeedfacf | 0xcefaedfe | 0xcffaedfe => true,
        // a universal binary; Java class files share the magic but have a version number here
        0xcafebabe => u32::from_be_bytes(head[4..8].try_into().unwrap()) < 30,
        _ => false,
    }
}

/// Whether macOS has quarantined a downloaded program (Gatekeeper may refuse to run it).
#[cfg(target_os = "macos")]
pub fn quarantined(path: &Path) -> bool {
    let (Ok(p), Ok(name)) = (std::ffi::CString::new(path.as_os_str().as_encoded_bytes()), std::ffi::CString::new("com.apple.quarantine")) else { return false };
    unsafe { libc::getxattr(p.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) >= 0 }
}

#[cfg(not(target_os = "macos"))]
pub fn quarantined(_: &Path) -> bool {
    false
}

/// An app bundle on macOS, which is a folder but should open like an app.
pub fn is_bundle(path: &Path) -> bool {
    cfg!(target_os = "macos") && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// The folders macOS keeps apps in.
pub fn app_dirs() -> Vec<PathBuf> {
    let home = super::jump::home();
    ["/Applications", "/Applications/Utilities", "/System/Applications", "/System/Applications/Utilities"]
        .into_iter()
        .map(PathBuf::from)
        .chain([home.join("Applications")])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_told_from_text() {
        let dir = env::temp_dir().join(format!("lealand-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&str, &[u8], bool); 7] = [
            ("script", b"#!/bin/sh\necho hi\n", true),
            ("elf", b"\x7fELF\x02\x01\x01\0\0", true),
            ("macho", &[0xcf, 0xfa, 0xed, 0xfe, 7, 0, 0, 1], true),
            ("fat", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2], true),
            ("class", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52], false),
            ("notes", b"just some words\n", false),
            ("empty", b"", false),
        ];
        for (name, bytes, want) in cases {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            assert_eq!(runnable(&p), want, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_commands() {
        assert!(has("sh"));
        assert!(!has("surely-not-a-command-lealand"));
    }
}
