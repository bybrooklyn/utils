//! fathom: where the space went. A parallel disk usage scanner with a TUI for people, and commands
//! that answer in text or JSON and never change a file, for agents.

mod cage;
mod draw;
mod mounts;
mod query;
mod saved;
mod scan;
mod text;
mod trash;
mod tree;
mod tui;

use query::{Ask, Cmd};
use scan::{Filter, Options};
use std::{env, ffi::OsString, fs, io::IsTerminal, path::PathBuf};

const HELP: &str = "\
usage: fathom [PATH]           look around in it (prints the tree when not in a terminal)
       fathom tree  [PATH]     where the space is: the biggest folders and files, as a tree
       fathom size  PATH...    what each file or folder adds up to, and all of them together
       fathom top   [PATH]     the biggest files, or folders with --dirs
       fathom find  [PATH]     files that match, or folders with --dirs, and what they add up to
       fathom types [PATH]     space by file ending
       fathom disks            each disk: how big, how full

Only the first, in a terminal, can change anything (it can move things to the trash).

  --json             exact numbers for programs: sizes in bytes, times in UTC
  -n, --rows N       at most N rows (tree 40, the others 20)
  -d, --depth N      tree: at most N folders deep (4)
  --min SIZE         tree, top, find: at least this big (500k, 10M, 1.5G)
  --max SIZE         find: at most this big
  --name GLOB        find: the whole name matches, like '*.iso' (again for another)
  --ext EXT          find: has this ending (again for another)
  --older AGE        find: not changed for this long (90s, 10m, 2h, 30d, 6w, 1y)
  --newer AGE        find: changed within this long
  --apparent         go by the length of files, not the space they take on disk
  -L, --follow       count what symlinks point to as well, still nothing twice
  -x, --one-fs       stay on one filesystem
  -e, --exclude GLOB leave out files and folders with this name (again for another)
  -j, --threads N    how many threads scan
  --max-age AGE      tree, top, find --dirs: a saved scan this old will do
  --no-save          don't save this scan (ones over 2 s are, in ~/.cache/fathom)
  --no-cap           let the kernel remember everything a big scan reads: over 1 GB of
                     memory for a million files, and the next scan is quicker
  --progress         say how far along it is on stderr, as lines of JSON";

fn die(msg: &str) -> ! {
    eprintln!("fathom: {msg}");
    std::process::exit(2)
}

/// What went wrong, without the number.
fn why(e: &std::io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_lowercase()
}

/// Takes apart --rows=5 and -n5, so they read the same as --rows 5 and -n 5.
fn split(args: impl Iterator<Item = OsString>) -> Vec<OsString> {
    let (mut out, mut plain) = (Vec::new(), false);
    for a in args {
        plain |= a == "--";
        let two = a.to_str().filter(|_| !plain).and_then(|s| match s.strip_prefix("--") {
            Some(_) => s.split_once('='),
            None => s.split_at_checked(2).filter(|(o, v)| ["-n", "-d", "-j", "-e"].contains(o) && !v.is_empty()),
        });
        match two {
            Some((o, v)) => out.extend([o.into(), v.into()]),
            None => out.push(a),
        }
    }
    out
}

/// The commands an option is for, when it isn't for all of them.
fn goes_with(option: &str) -> Option<&'static [Cmd]> {
    Some(match option {
        "-d" | "--depth" => &[Cmd::Tree],
        "--min" | "--max-age" => &[Cmd::Tree, Cmd::Top, Cmd::Find],
        "--dirs" => &[Cmd::Top, Cmd::Find],
        "--max" | "--name" | "--ext" | "--older" | "--newer" => &[Cmd::Find],
        _ => return None,
    })
}

fn main() {
    let mut args = split(env::args_os().skip(1)).into_iter().peekable();
    let first = args.peek().and_then(|a| a.to_str()).unwrap_or("").to_string();
    let cmd = match first.as_str() {
        "tree" => Some(Cmd::Tree),
        "top" => Some(Cmd::Top),
        "find" => Some(Cmd::Find),
        "types" => Some(Cmd::Types),
        "size" => Some(Cmd::Size),
        _ => None,
    };
    let disks = first == "disks";
    if cmd.is_some() || disks {
        args.next();
    }

    let (mut paths, mut json, mut apparent, mut dirs, mut save) = (Vec::new(), false, false, false, true);
    let (mut rows, mut depth, mut max_age, mut progress) = (None, 4, None, false);
    let (mut opts, mut f) = (Options::default(), Filter::default());
    let mut only: Vec<(String, &[Cmd])> = Vec::new(); // options given that go with some commands and not others
    let mut plain = false; // after --, everything is a path
    while let Some(arg) = args.next() {
        let s = arg.to_str().filter(|s| s.starts_with('-') && !plain).unwrap_or("").to_string();
        let mut value = || args.next().and_then(|v| v.into_string().ok()).unwrap_or_else(|| die(&format!("{s} needs a value")));
        let bad = |v: &str| -> ! { die(&format!("{s} can't be {v:?}")) };
        let number = |v: String| v.parse::<usize>().ok().filter(|n| *n > 0).unwrap_or_else(|| bad(&v));
        let size = |v: String| text::parse_size(&v).unwrap_or_else(|| bad(&v));
        let age = |v: String| text::parse_age(&v).unwrap_or_else(|| bad(&v));
        if let Some(with) = goes_with(&s) {
            only.push((s.clone(), with));
        }
        match s.as_str() {
            "-h" | "--help" => return println!("{HELP}"),
            "-V" | "--version" => return println!("fathom {}", env!("CARGO_PKG_VERSION")),
            "--" => plain = true,
            "--json" => json = true,
            "--apparent" => apparent = true,
            "-x" | "--one-fs" => opts.one_fs = true,
            "-L" | "--follow" => opts.follow = true,
            "-e" | "--exclude" => opts.excludes.push(value()),
            "-j" | "--threads" => opts.threads = number(value()).min(512),
            "--no-save" => save = false,
            "--no-cap" => opts.cap = false,
            "--progress" => progress = true,
            "-n" | "--rows" => rows = Some(number(value())),
            "-d" | "--depth" => depth = number(value()),
            "--min" => f.min = size(value()),
            "--max" => f.max = Some(size(value())),
            "--name" => f.names.push(value()),
            "--ext" => f.exts.push(value().trim_start_matches('.').into()),
            "--older" => f.before = Some(text::now() - age(value())),
            "--newer" => f.after = Some(text::now() - age(value())),
            "--dirs" => dirs = true,
            "--max-age" => max_age = Some(age(value())),
            "" if (paths.is_empty() || cmd == Some(Cmd::Size)) && !arg.is_empty() => paths.push(PathBuf::from(arg)),
            "" => die("only one folder at a time"),
            _ => die(&format!("no option {s} (fathom --help lists them)")),
        }
    }
    if disks {
        if !paths.is_empty() || !only.is_empty() {
            die("disks only takes --json");
        }
        return query::disks(json);
    }
    let tty = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    let cmd = cmd.or((json || !tty || !only.is_empty() || rows.is_some()).then_some(Cmd::Tree));
    if let Some((s, _)) = only.iter().find(|(_, with)| cmd.is_some_and(|c| !with.contains(&c))) {
        die(&format!("{s} doesn't go with this command (fathom --help says where it does)"));
    }
    f.apparent = apparent;
    opts.note = save;
    // many threads each keeping freed memory for themselves adds up
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 8) };

    if paths.is_empty() {
        paths.push(".".into());
    }
    if cmd == Some(Cmd::Size) {
        let ask = Ask { path: PathBuf::new(), json, apparent, depth, rows: 1, min: 0, dirs, max_age, save, progress, opts };
        std::process::exit(if query::sizes(&paths, &ask) { 0 } else { 1 });
    }
    let path = paths.swap_remove(0);
    let fail = |e: std::io::Error| -> ! {
        eprintln!("fathom: {}: {}", path.display(), why(&e));
        std::process::exit(1)
    };
    let full = fs::canonicalize(&path).unwrap_or_else(|e| fail(e));
    if let Some(m) = mounts::of(&mounts::all(), &full)
        && m.skip() == Some(tree::Kind::Virtual)
    {
        eprintln!("fathom: {} is {}, which the kernel makes up; the sizes there aren't real", path.display(), m.fs);
        std::process::exit(1);
    }
    let Some(cmd) = cmd else {
        return tui::run(&full, opts, apparent).unwrap_or_else(|e| fail(e));
    };
    let min = f.min;
    opts.filter = Some(f);
    let rows = rows.unwrap_or(if cmd == Cmd::Tree { 40 } else { 20 });
    let ask = Ask { path: full, json, apparent, depth, rows, min, dirs, max_age, save, progress, opts };
    if let Err(e) = query::run(cmd, &ask) {
        fail(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_options() {
        let go = |a: &[&str]| split(a.iter().map(OsString::from)).into_iter().map(|a| a.into_string().unwrap()).collect::<Vec<_>>();
        assert_eq!(go(&["tree", "-n5", "--ext=a=b", "-L", "--", "-n5"]), ["tree", "-n", "5", "--ext", "a=b", "-L", "--", "-n5"]);
    }
}
