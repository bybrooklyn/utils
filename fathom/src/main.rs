//! fathom: where the space went. A parallel disk usage scanner with a TUI for people, and commands
//! that answer in text or JSON and never change a file, for agents.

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
use std::{env, fs, io::IsTerminal, path::PathBuf};

const HELP: &str = "\
usage: fathom [PATH]           look around in it (prints the tree when not in a terminal)
       fathom tree  [PATH]     where the space is: the biggest folders and files, as a tree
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
  -x, --one-fs       stay on one filesystem
  -e, --exclude GLOB leave out files and folders with this name (again for another)
  -j, --threads N    how many threads scan
  --max-age AGE      tree, top, find --dirs: a saved scan this old will do
  --no-save          don't save this scan (ones over 2 s are, in ~/.cache/fathom)";

fn die(msg: &str) -> ! {
    eprintln!("fathom: {msg}");
    std::process::exit(2)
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
    let mut args = env::args_os().skip(1).peekable();
    let first = args.peek().and_then(|a| a.to_str()).unwrap_or("").to_string();
    let cmd = match first.as_str() {
        "tree" => Some(Cmd::Tree),
        "top" => Some(Cmd::Top),
        "find" => Some(Cmd::Find),
        "types" => Some(Cmd::Types),
        _ => None,
    };
    let disks = first == "disks";
    if cmd.is_some() || disks {
        args.next();
    }

    let (mut path, mut json, mut apparent, mut dirs, mut save) = (None, false, false, false, true);
    let (mut rows, mut depth, mut max_age) = (None, 4, None);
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
            "-e" | "--exclude" => opts.excludes.push(value()),
            "-j" | "--threads" => opts.threads = number(value()).min(512),
            "--no-save" => save = false,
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
            "" if path.is_none() && !arg.is_empty() => path = Some(PathBuf::from(arg)),
            "" => die("only one folder at a time"),
            _ => die(&format!("no option {s} (fathom --help lists them)")),
        }
    }
    if disks {
        if path.is_some() || !only.is_empty() {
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

    let path = path.unwrap_or_else(|| ".".into());
    let fail = |e: std::io::Error| -> ! {
        let why = e.to_string();
        eprintln!("fathom: {}: {}", path.display(), why.split(" (os error").next().unwrap_or(&why).to_lowercase());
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
    let ask = Ask { path: full, json, apparent, depth, rows, min, dirs, max_age, save, opts };
    if let Err(e) = query::run(cmd, &ask) {
        fail(e);
    }
}
