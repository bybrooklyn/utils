//! The commands: what each prints, as text for people and as JSON for agents. Nothing here changes
//! a file.

use crate::{
    mounts, saved,
    scan::{self, Found, Hit, Options},
    text::{self, bar, clean, count, fit, fit_end, human, pct, thousands, tilde},
    tree::{KEEP, Kind, NONE, ROOT, Sums, Tree},
};
use serde_json::{Map, Value, json};
use std::{
    collections::BinaryHeap,
    env,
    ffi::OsStr,
    fmt::Write as _,
    io::{self, IsTerminal, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Tree,
    Top,
    Find,
    Types,
    Size,
}

/// Everything the arguments can say.
pub struct Ask {
    pub path: PathBuf, // in full
    pub json: bool,
    pub apparent: bool,
    pub depth: usize,
    pub rows: usize,
    pub min: u64,
    pub dirs: bool,
    pub max_age: Option<i64>,
    pub save: bool,
    pub progress: bool, // as lines of JSON on stderr, for a program
    pub opts: Options, // its filter is what find looks for
}

/// A scan to answer from: fresh, or saved earlier.
struct Got {
    tree: Tree,
    top: u32,
    found: Found,
    at: i64,
    took: Duration,
    saved: bool,
}

/// Scans slower than this are worth keeping.
const SLOW: Duration = Duration::from_secs(2);

pub fn run(cmd: Cmd, ask: &Ask) -> io::Result<()> {
    let files = match cmd {
        Cmd::Top | Cmd::Find => !ask.dirs,
        _ => false,
    };
    // small files aren't in a saved scan, so only some questions can be answered from one
    let can = cmd == Cmd::Tree || ask.dirs || cmd == Cmd::Top;
    let old = ask.max_age.filter(|_| can && plain(ask)).and_then(|age| from_saved(ask, age, files));
    let got = match old {
        Some(g) => g,
        None => fresh(cmd, ask, files)?,
    };
    let out = match cmd {
        Cmd::Tree => tree(ask, &got),
        Cmd::Types => types(ask, &got),
        Cmd::Size => return Ok(()), // sizes() does that one
        _ if ask.dirs => folders(cmd, ask, &got),
        _ => hits(cmd, ask, &got),
    };
    say(&out);
    Ok(())
}

/// Waits for a scan, saying on stderr how far along it is: a line that keeps changing in a terminal,
/// or a line of JSON twice a second for a program that asked for it.
fn watch(s: &mut scan::Scan, lines: bool) -> Found {
    let tty = io::stderr().is_terminal() && !lines;
    let mut next = if lines { Duration::from_millis(250) } else { Duration::from_millis(300) };
    let mut drawn = false;
    while (tty || lines) && !s.done() {
        std::thread::sleep(Duration::from_millis(5));
        let took = s.began().elapsed();
        if took < next {
            continue;
        }
        let (part, files) = (s.far.part(), s.far.files());
        let at = s.at().map(|p| tilde(&p)).unwrap_or_default();
        if lines {
            next = took + Duration::from_millis(500);
            eprintln!("{}", json!({ "progress": (part * 1000.0).round() / 1000.0, "files": files, "guess": s.far.guess(), "seconds": (took.as_secs_f64() * 10.0).round() / 10.0, "at": at }));
        } else {
            next = took + Duration::from_millis(80);
            drawn = true;
            let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
            let cols = if unsafe { libc::ioctl(2, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 { ws.ws_col as usize } else { 80 };
            let (full, left) = bar(part, 20);
            let line = format!("{full}{} {:>5}  {}  {:.1} s  ", "·".repeat(left), format!("{}{}", if s.far.guess() { "~" } else { "" }, pct(part)), count(files, "file"), took.as_secs_f64());
            let at = fit_end(&at, cols.saturating_sub(text::width(&line) + 1));
            eprint!("\r\x1b[2K{}", fit(&(line + &at), cols - 1).trim_end());
        }
    }
    if drawn {
        eprint!("\r\x1b[2K");
    }
    s.wait()
}

/// Whether this is the whole of a folder, scanned the usual way. Only those are saved.
fn plain(ask: &Ask) -> bool {
    ask.opts.excludes.is_empty() && !ask.opts.follow
}

/// Prints it all at once. Whoever was reading may have gone (`| head`), which is fine.
fn say(s: &str) {
    let mut o = io::stdout().lock();
    let _ = o.write_all(s.as_bytes()).and_then(|_| o.flush());
}

fn fresh(cmd: Cmd, ask: &Ask, files: bool) -> io::Result<Got> {
    let mut opts = ask.opts.clone();
    opts.types = cmd == Cmd::Types;
    opts.top = ask.rows;
    if !files {
        opts.filter = None;
    }
    let mut s = scan::start(&ask.path, opts)?;
    let found = watch(&mut s, ask.progress);
    let (at, took) = (s.at, s.began().elapsed());
    let tree = std::mem::take(&mut *s.tree.lock().unwrap());
    if ask.save && took > SLOW && plain(ask) {
        let about = saved::About { root: ask.path.clone(), at, ms: took.as_millis() as u64, one_fs: ask.opts.one_fs };
        if let Err(e) = saved::save(&tree, &about) {
            eprintln!("fathom: couldn't save the scan: {e}");
        }
    }
    Ok(Got { tree, top: ROOT, found, at, took, saved: false })
}

fn from_saved(ask: &Ask, age: i64, files: bool) -> Option<Got> {
    let (tree, about, top) = saved::load(&ask.path, ask.opts.one_fs, age)?;
    let mut found = Found::default();
    if files {
        let f = ask.opts.filter.clone().unwrap_or_default();
        let mut big = Vec::new();
        for id in tree.all_under(top) {
            let n = tree.node(id);
            if n.kind == Kind::File && f.matches(tree.name(id), n.own, n.mtime) {
                big.push((n.own.by(ask.apparent), id));
            }
        }
        // with fewer big files than were asked for, the rest would be small ones; and a file big
        // on one measure can be small on the other
        big.sort_unstable_by(|a, b| b.cmp(a));
        if big.get(ask.rows.checked_sub(1)?).is_none_or(|b| b.0 < KEEP) {
            return None;
        }
        for &(by, id) in big.iter().take(ask.rows) {
            let n = tree.node(id);
            let name = tree.name(id).into();
            found.hits.push(std::cmp::Reverse(Hit { by, dir: n.parent, name, disk: n.own.disk, size: n.own.size, mtime: n.mtime, links: false }));
        }
        found.matched = tree.node(top).total;
    }
    Some(Got { tree, top, found, at: about.at, took: Duration::from_millis(about.ms), saved: true })
}

// ---------- JSON ----------

/// The start of every answer: what was scanned, when, and what's missing from it.
fn head(cmd: &str, ask: &Ask, g: &Got) -> Map<String, Value> {
    let t = &g.tree;
    let (unread, skipped) = t.trouble(g.top);
    let mut m = Map::new();
    m.insert("fathom".into(), json!(1));
    m.insert("command".into(), json!(cmd));
    put_path(&mut m, &ask.path);
    m.insert("scanned_at".into(), json!(text::iso(g.at)));
    m.insert("scan_seconds".into(), json!((g.took.as_secs_f64() * 1000.0).round() / 1000.0));
    m.insert("from_saved_scan".into(), json!(g.saved));
    m.insert("complete".into(), json!(unread.is_empty()));
    m.insert("sorted_by".into(), json!(if ask.apparent { "size" } else { "disk" }));
    let n = t.node(g.top);
    let mut total = sums(n.total);
    total.insert("dirs".into(), json!(n.dirs));
    m.insert("total".into(), total.into());
    let some = |ids: &[u32]| {
        ids.iter()
            .take(20)
            .map(|&id| {
                let mut e = Map::new();
                put_path(&mut e, &t.path(id));
                if let Some(why) = t.node(id).kind.skipped() {
                    e.insert("why".into(), json!(why));
                }
                Value::from(e)
            })
            .collect::<Vec<_>>()
    };
    m.insert("unreadable".into(), json!({ "count": unread.len(), "first": some(&unread) }));
    m.insert("skipped".into(), json!({ "count": skipped.len(), "first": some(&skipped) }));
    m
}

fn put_path(m: &mut Map<String, Value>, p: &Path) {
    m.insert("path".into(), json!(p.to_string_lossy()));
    if p.to_str().is_none() {
        // JSON can't hold it: some bytes in the name became U+FFFD
        m.insert("path_not_utf8".into(), json!(true));
    }
}

fn sums(s: Sums) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("disk".into(), json!(s.disk));
    m.insert("size".into(), json!(s.size));
    m.insert("files".into(), json!(s.files));
    m
}

fn finish(mut m: Map<String, Value>, items: Vec<Value>, more: Value) -> String {
    m.insert("items".into(), items.into());
    m.insert("more".into(), more);
    lines(&m)
}

/// JSON with a line for each field and each item: easy to read and grep, without spending an
/// agent's context on indentation.
fn lines(m: &Map<String, Value>) -> String {
    let field = |(k, v): (&String, &Value)| match v {
        Value::Array(a) if !a.is_empty() => {
            let items: Vec<String> = a.iter().map(|i| format!("  {i}")).collect();
            format!("{}:[\n{}\n]", json!(k), items.join(",\n"))
        }
        _ => format!("{}:{v}", json!(k)),
    };
    format!("{{{}}}\n", m.iter().map(field).collect::<Vec<_>>().join(",\n"))
}

// ---------- text ----------

/// The colours, or nothing when it isn't going to a terminal that wants them.
struct Look {
    dim: &'static str,
    faint: &'static str,
    bold: &'static str,
    dir: &'static str,
    amber: &'static str,
    off: &'static str,
    cols: usize,
}

fn look() -> Look {
    let tty = io::stdout().is_terminal();
    let on = tty && env::var_os("NO_COLOR").is_none();
    let c = |s| if on { s } else { "" };
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let sized = tty && unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0;
    Look {
        dim: c("\x1b[38;2;134;148;130m"),
        faint: c("\x1b[38;2;93;102;90m"),
        bold: c("\x1b[1m"),
        dir: c("\x1b[38;2;158;211;138m"),
        amber: c("\x1b[38;2;224;168;92m"),
        off: c("\x1b[0m"),
        cols: if sized { ws.ws_col as usize } else { usize::MAX },
    }
}

impl Look {
    fn title(&self, ask: &Ask, g: &Got) -> String {
        let Look { dim, bold, off, .. } = self;
        let n = g.tree.node(g.top).total;
        let what = if ask.apparent { "in" } else { "on disk in" };
        let when = if g.saved { format!("scanned {}", text::ago(g.at)) } else { format!("{:.2} s", g.took.as_secs_f64()) };
        format!(
            "{bold}{}{off}   {bold}{}{off} {dim}{what}{off} {}   {dim}{when}{off}\n",
            tilde(&ask.path),
            human(n.by(ask.apparent)),
            count(n.files, "file")
        )
    }

    fn bar(&self, frac: f64, w: usize) -> String {
        let (full, left) = bar(frac, w);
        format!("{}{full}{}{}{}", self.dir, self.faint, "·".repeat(left), self.off)
    }

    /// What's missing from the totals, said after them.
    fn trouble(&self, g: &Got) -> String {
        let (unread, skipped) = g.tree.trouble(g.top);
        let mut out = String::new();
        let some = |ids: &[u32]| {
            let mut s: Vec<String> = ids.iter().take(3).map(|&i| tilde(&g.tree.path(i))).collect();
            if ids.len() > 3 {
                s.push(format!("and {} more", ids.len() - 3));
            }
            s.join(", ")
        };
        if !unread.is_empty() {
            let _ = writeln!(out, "{}couldn't read all of {}:{} {}", self.amber, count(unread.len() as u64, "folder"), self.off, some(&unread));
        }
        if !skipped.is_empty() {
            let _ = writeln!(out, "{}left out {}: {}{}", self.dim, count(skipped.len() as u64, "folder"), some(&skipped), self.off);
        }
        if out.is_empty() { out } else { format!("\n{out}") }
    }
}

// ---------- tree ----------

/// A line of the tree: an entry, or a folder's small files together.
struct Row {
    id: Option<u32>,
    name: PathBuf, // from the row it's under
    depth: usize,
    sums: Sums,
    dirs: u32,
    kids: Vec<usize>,
    more: (u64, u64), // entries in it that aren't shown, and their size
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Next {
    by: u64,
    id: Option<u32>,
    row: usize, // the row it would go under
}

/// Goes down folders that hold nothing but one folder, so a/ -> b/ -> c/ takes one row.
fn fold(t: &Tree, mut id: u32) -> u32 {
    loop {
        let mut kids = t.kids(id);
        match (kids.next(), kids.next()) {
            (Some(k), None) if t.node(id).own.files == 0 && t.is_dir(k) && t.node(k).kind.skipped().is_none() => id = k,
            _ => return id,
        }
    }
}

/// Picks the rows worth showing: always the biggest entry not shown yet, opened up in turn, until
/// there are enough.
fn pick(t: &Tree, top: u32, ask: &Ask) -> Vec<Row> {
    let n = t.node(top);
    let mut rows = vec![Row { id: Some(top), name: PathBuf::new(), depth: 0, sums: n.total, dirs: n.dirs, kids: vec![], more: (0, 0) }];
    let mut heap = BinaryHeap::new();
    let open = |rows: &mut Vec<Row>, heap: &mut BinaryHeap<Next>, row: usize| {
        let Some(id) = rows[row].id.filter(|&i| t.is_dir(i) && rows[row].depth < ask.depth) else { return };
        let small = Some((None, t.node(id).own)).filter(|s| s.1.files > 0);
        for (kid, s) in t.kids(id).map(|k| (Some(k), t.node(k).total)).chain(small) {
            let by = s.by(ask.apparent);
            if by >= ask.min.max(1) {
                heap.push(Next { by, id: kid, row });
            } else {
                rows[row].more.0 += 1;
                rows[row].more.1 += by;
            }
        }
    };
    open(&mut rows, &mut heap, 0);
    while let Some(x) = heap.pop() {
        if rows.len() > ask.rows {
            rows[x.row].more.0 += 1;
            rows[x.row].more.1 += x.by;
            continue;
        }
        let (above, depth) = (rows[x.row].id.unwrap_or(ROOT), rows[x.row].depth + 1);
        let row = match x.id {
            Some(id) => {
                let id = if t.is_dir(id) { fold(t, id) } else { id };
                let mut parts = Vec::new();
                let mut at = id;
                while at != above && at != NONE {
                    parts.push(OsStr::from_bytes(t.name(at)));
                    at = t.node(at).parent;
                }
                let name = parts.iter().rev().collect();
                Row { id: Some(id), name, depth, sums: t.node(id).total, dirs: t.node(id).dirs, kids: vec![], more: (0, 0) }
            }
            None => Row { id: None, name: PathBuf::new(), depth, sums: t.node(above).own, dirs: 0, kids: vec![], more: (0, 0) },
        };
        let i = rows.len();
        rows.push(row);
        rows[x.row].kids.push(i);
        open(&mut rows, &mut heap, i);
    }
    rows
}

fn tree(ask: &Ask, g: &Got) -> String {
    let t = &g.tree;
    let rows = pick(t, g.top, ask);
    let mut order = Vec::new(); // each row with the lines drawn before it
    lay(&rows, 0, "", &mut order);
    if ask.json {
        let mut parents = vec![0; rows.len()];
        for (i, r) in rows.iter().enumerate() {
            r.kids.iter().for_each(|&k| parents[k] = i);
        }
        let mut items = Vec::new();
        for (i, _) in order.iter().filter_map(|(i, p)| Some(((*i)?, p))) {
            let r = &rows[i];
            let mut m = Map::new();
            put_path(&mut m, &t.path(r.id.or(rows[parents[i]].id).unwrap_or(g.top)));
            let kind = match r.id.map(|id| t.node(id).kind) {
                None => "small_files", // the files under 1 MiB right in this path
                Some(Kind::File) => "file",
                _ => "dir",
            };
            m.insert("kind".into(), json!(kind));
            if r.id.is_some_and(|id| t.node(id).link) {
                m.insert("symlink".into(), json!(true));
            }
            m.insert("depth".into(), json!(r.depth));
            m.append(&mut sums(r.sums));
            if kind == "dir" {
                m.insert("dirs".into(), json!(r.dirs));
                m.insert("not_shown".into(), json!({ "count": r.more.0, "bytes": r.more.1 }));
            }
            items.push(m.into());
        }
        let more = rows.iter().filter(|r| r.depth < ask.depth).fold((0, 0), |a, r| (a.0 + r.more.0, a.1 + r.more.1));
        return finish(head("tree", ask, g), items, json!({ "count": more.0, "bytes": more.1 }));
    }

    let l = look();
    let Look { dim, bold, off, .. } = l;
    let label = |r: &Row| match r.id {
        None => "(small files)".to_string(),
        Some(id) if t.is_dir(id) => clean(r.name.as_os_str()) + "/",
        Some(_) => clean(r.name.as_os_str()),
    };
    let widest = order.iter().filter_map(|(i, p)| Some(text::width(p) + text::width(&label(&rows[(*i)?])))).max().unwrap_or(0);
    let bar_w = if l.cols < 80 { 10 } else { 20 };
    let name_w = widest.min(l.cols.saturating_sub(bar_w + 32)).clamp(16, 90);
    let mut out = l.title(ask, g);
    let mut above = vec![0; rows.len()];
    for (i, r) in rows.iter().enumerate() {
        r.kids.iter().for_each(|&k| above[k] = i);
    }
    for (i, prefix) in &order {
        let Some(i) = *i else {
            let _ = writeln!(out, "{dim}{prefix}{off}");
            continue;
        };
        let r = &rows[i];
        let size = r.sums.by(ask.apparent);
        let frac = size as f64 / rows[above[i]].sums.by(ask.apparent).max(1) as f64;
        let name = fit(&label(r), name_w.saturating_sub(text::width(prefix)));
        let style = if r.id.is_some_and(|id| t.is_dir(id)) { bold } else { dim };
        let files = if r.id.is_some_and(|id| !t.is_dir(id)) { String::new() } else { count(r.sums.files, "file") };
        let _ = writeln!(out, "{dim}{prefix}{off}{style}{name}{off}   {}   {:>5}  {dim}{:>4}  {files}{off}", l.bar(frac, bar_w), human(size), pct(frac));
    }
    out + &l.trouble(g)
}

/// Puts the rows in reading order, with the tree's lines, and "… more" where some were left out.
fn lay(rows: &[Row], at: usize, prefix: &str, out: &mut Vec<(Option<usize>, String)>) {
    let r = &rows[at];
    let more = r.more.0 > 0 && !r.kids.is_empty();
    for (n, &k) in r.kids.iter().enumerate() {
        let last = n + 1 == r.kids.len() && !more;
        out.push((Some(k), format!("{prefix}{}", if last { "└─ " } else { "├─ " })));
        lay(rows, k, &format!("{prefix}{}", if last { "   " } else { "│  " }), out);
    }
    if more {
        out.push((None, format!("{prefix}└─ … {} more, {}", thousands(r.more.0), human(r.more.1))));
    }
}

// ---------- top and find ----------

/// The files found, biggest first.
fn hits(cmd: Cmd, ask: &Ask, g: &Got) -> String {
    let mut v: Vec<(&Hit, PathBuf)> =
        g.found.hits.iter().map(|h| (&h.0, g.tree.path(h.0.dir).join(OsStr::from_bytes(&h.0.name)))).collect();
    v.sort_by(|a, b| b.0.by.cmp(&a.0.by).then_with(|| a.1.cmp(&b.1)));
    let all = g.found.matched;
    let shown: u64 = v.iter().map(|h| h.0.by).sum();
    let more = (all.files.saturating_sub(v.len() as u64), all.by(ask.apparent).saturating_sub(shown));
    let find = cmd == Cmd::Find;
    if ask.json {
        let items = v
            .iter()
            .map(|(h, p)| {
                let mut m = Map::new();
                put_path(&mut m, p);
                m.insert("disk".into(), json!(h.disk));
                m.insert("size".into(), json!(h.size));
                m.insert("modified".into(), json!(text::iso(h.mtime)));
                if h.links {
                    m.insert("hard_linked".into(), json!(true));
                }
                m.into()
            })
            .collect();
        let mut m = head(if find { "find" } else { "top" }, ask, g);
        if find {
            m.insert("matched".into(), sums(all).into());
        }
        return finish(m, items, json!({ "count": more.0, "bytes": more.1 }));
    }
    let list = v.iter().map(|(h, p)| (h.by, h.mtime, p.clone(), false)).collect();
    listing(ask, g, list, find.then_some((all.files, all.by(ask.apparent))), "file", more)
}

/// The folders found, biggest first. `find` takes the outermost match, so nothing is counted
/// twice. `top` leaves out a folder that's mostly one of its subfolders, since the subfolder is the
/// better answer.
fn folders(cmd: Cmd, ask: &Ask, g: &Got) -> String {
    let t = &g.tree;
    let find = cmd == Cmd::Find;
    let f = ask.opts.filter.clone().unwrap_or_default();
    let all = t.all_under(g.top);
    let mut biggest = vec![0u64; if find { 0 } else { t.nodes.len() }];
    if !find {
        for &id in all.iter().filter(|&&id| id != g.top && t.is_dir(id)) {
            let b = &mut biggest[t.node(id).parent as usize];
            *b = (*b).max(t.node(id).total.by(ask.apparent));
        }
    }
    let mut inside = vec![false; t.nodes.len()]; // under a folder that matched
    let mut v = Vec::new();
    for id in all {
        let n = t.node(id);
        if id == g.top || !t.is_dir(id) {
            continue;
        }
        if inside[n.parent as usize] {
            inside[id as usize] = true;
            continue;
        }
        let by = n.total.by(ask.apparent);
        if n.kind.skipped().is_some() || !f.matches(t.name(id), n.total, n.mtime) {
            continue;
        }
        if find {
            inside[id as usize] = true;
        } else if by == 0 || biggest[id as usize] as f64 >= 0.8 * by as f64 {
            continue;
        }
        v.push((by, id));
    }
    v.sort_unstable_by(|a, b| b.cmp(a));
    let mut matched = Sums::default();
    v.iter().for_each(|x| matched.add(t.node(x.1).total));
    let found = v.len() as u64;
    let left: u64 = v.iter().skip(ask.rows).map(|x| x.0).sum();
    v.truncate(ask.rows);
    let more = (found - v.len() as u64, left);
    if ask.json {
        let items = v
            .iter()
            .map(|&(_, id)| {
                let n = t.node(id);
                let mut m = Map::new();
                put_path(&mut m, &t.path(id));
                m.append(&mut sums(n.total));
                m.insert("dirs".into(), json!(n.dirs));
                m.insert("modified".into(), json!(text::iso(n.mtime)));
                m.into()
            })
            .collect();
        let mut m = head(if find { "find" } else { "top" }, ask, g);
        if find {
            let mut s = sums(matched);
            s.insert("dirs".into(), json!(found));
            m.insert("matched".into(), s.into());
            return finish(m, items, json!({ "count": more.0, "bytes": more.1 }));
        }
        // the big ones are inside each other, so their sizes don't add up to anything
        return finish(m, items, json!({ "count": more.0 }));
    }
    let list = v.iter().map(|&(by, id)| (by, t.node(id).mtime, t.path(id), true)).collect();
    let more = if find { more } else { (0, 0) };
    listing(ask, g, list, find.then_some((found, matched.by(ask.apparent))), "folder", more)
}

fn listing(ask: &Ask, g: &Got, v: Vec<(u64, i64, PathBuf, bool)>, matched: Option<(u64, u64)>, what: &str, more: (u64, u64)) -> String {
    let l = look();
    let Look { dim, bold, off, .. } = l;
    let mut out = l.title(ask, g);
    if let Some((n, by)) = matched {
        let _ = writeln!(out, "{dim}found{off} {bold}{}{off}{dim}, together{off} {bold}{}{off}", count(n, what), human(by));
    }
    for (by, mtime, p, dir) in v {
        let path = fit_end(&(tilde(&p) + if dir { "/" } else { "" }), l.cols.saturating_sub(21));
        let _ = writeln!(out, "{bold}{:>6}{off}   {dim}{:>9}{off}   {path}", human(by), text::ago(mtime));
    }
    if more.0 > 0 && matched.is_some() {
        let _ = writeln!(out, "{dim}… {} more, {} (-n shows more){off}", thousands(more.0), human(more.1));
    }
    out + &l.trouble(g)
}

// ---------- types ----------

fn types(ask: &Ask, g: &Got) -> String {
    let mut v: Vec<(&[u8], Sums)> = g.found.types.iter().map(|(e, s)| (&**e, *s)).collect();
    v.sort_by(|a, b| b.1.by(ask.apparent).cmp(&a.1.by(ask.apparent)).then_with(|| a.0.cmp(b.0)));
    let rest = v.split_off(ask.rows.min(v.len()));
    let mut more = Sums::default();
    rest.iter().for_each(|r| more.add(r.1));
    if ask.json {
        let items = v
            .iter()
            .map(|(e, s)| {
                let mut m = Map::new();
                m.insert("ext".into(), json!(String::from_utf8_lossy(e)));
                m.append(&mut sums(*s));
                m.into()
            })
            .collect();
        return finish(head("types", ask, g), items, json!({ "count": rest.len(), "bytes": more.by(ask.apparent) }));
    }
    let l = look();
    let Look { dim, off, .. } = l;
    let mut out = l.title(ask, g);
    let all: u64 = v.iter().chain(&rest).map(|x| x.1.by(ask.apparent)).sum();
    for (e, s) in &v {
        let name = if e.is_empty() { "no ending".into() } else { format!(".{}", clean(OsStr::from_bytes(e))) };
        let (size, frac) = (s.by(ask.apparent), s.by(ask.apparent) as f64 / all.max(1) as f64);
        let _ = writeln!(out, "{}   {}   {:>5}  {dim}{:>4}  {}{off}", fit(&name, 14), l.bar(frac, 20), human(size), pct(frac), count(s.files, "file"));
    }
    if !rest.is_empty() {
        let _ = writeln!(out, "{dim}… {} more, {}{off}", rest.len(), human(more.by(ask.apparent)));
    }
    out + &l.trouble(g)
}

// ---------- size ----------

/// What each path adds up to, and all of them together with nothing counted twice. Says whether
/// every one of them could be looked at.
pub fn sizes(paths: &[PathBuf], ask: &Ask) -> bool {
    struct One {
        path: PathBuf, // as it was asked for
        real: PathBuf,
        kind: &'static str,
        sums: Sums,
        dirs: u32,
        unread: usize,
    }
    let (mut v, mut bad) = (Vec::<One>::new(), Vec::new());
    let mut all = Sums::default();
    let mut dirs = 0;
    let mut linked = std::collections::HashSet::new(); // hard links counted, by device and inode
    let reals: Vec<Option<PathBuf>> = paths.iter().map(|p| std::fs::canonicalize(p).ok()).collect();
    for (i, path) in paths.iter().enumerate() {
        let one = (|| {
            let real = std::fs::canonicalize(path)?;
            let m = std::fs::metadata(&real)?;
            // inside another path, or the same as an earlier one: the total has it already
            let within = |(j, r): (usize, &Option<PathBuf>)| r.as_ref().is_some_and(|r| j != i && real.starts_with(r) && (*r != real || j < i));
            let again = reals.iter().enumerate().any(within);
            if !m.is_dir() {
                let sums = Sums { disk: m.blocks() * 512, size: if m.is_file() { m.len() } else { 0 }, files: 1 };
                if !again && (m.nlink() == 1 || linked.insert((m.dev(), m.ino()))) {
                    all.add(sums);
                }
                return Ok(One { path: path.clone(), real, kind: "file", sums, dirs: 0, unread: 0 });
            }
            let mut s = scan::start(&real, Options { filter: None, ..ask.opts.clone() })?;
            watch(&mut s, ask.progress);
            let t = s.tree.lock().unwrap();
            let n = t.node(ROOT);
            if !again {
                all.add(n.total);
                dirs += n.dirs;
                for l in t.links.iter().filter(|l| l.counts() && !linked.insert(l.id)) {
                    all.sub(l.sums());
                }
            }
            Ok(One { path: path.clone(), real, kind: "dir", sums: n.total, dirs: n.dirs, unread: t.trouble(ROOT).0.len() })
        })();
        match one {
            Ok(o) => v.push(o),
            Err(e) => bad.push((path, crate::why(&e))),
        }
    }
    let ok = bad.is_empty();
    if ask.json {
        let mut m = Map::new();
        m.insert("fathom".into(), json!(1));
        m.insert("command".into(), json!("size"));
        m.insert("complete".into(), json!(ok && v.iter().all(|o| o.unread == 0)));
        let mut total = sums(all);
        total.insert("dirs".into(), json!(dirs));
        m.insert("total".into(), total.into());
        let items = v.iter().map(|o| {
            let mut i = Map::new();
            put_path(&mut i, &o.path);
            if std::fs::symlink_metadata(&o.path).is_ok_and(|m| m.is_symlink()) {
                i.insert("symlink_to".into(), json!(o.real.to_string_lossy()));
            }
            i.insert("kind".into(), json!(o.kind));
            i.append(&mut sums(o.sums));
            if o.kind == "dir" {
                i.insert("dirs".into(), json!(o.dirs));
                i.insert("unreadable".into(), json!(o.unread));
            }
            Value::from(i)
        });
        m.insert("items".into(), items.collect::<Vec<_>>().into());
        let bad: Vec<Value> = bad.iter().map(|(p, e)| json!({ "path": p.to_string_lossy(), "error": e })).collect();
        m.insert("errors".into(), bad.into());
        say(&lines(&m));
        return ok;
    }
    let l = look();
    let Look { dim, bold, amber, off, .. } = l;
    let mut out = String::new();
    for o in &v {
        let slash = if o.kind == "dir" && o.path.file_name().is_some() { "/" } else { "" };
        let _ = write!(out, "{bold}{:>6}{off}   {}{slash}", human(o.sums.by(ask.apparent)), clean(o.path.as_os_str()));
        if o.unread > 0 {
            let _ = write!(out, "   {amber}couldn't read all of {}{off}", count(o.unread as u64, "folder"));
        }
        out.push('\n');
    }
    if v.len() > 1 {
        let _ = writeln!(out, "{bold}{:>6}{off}   {dim}together{off}", human(all.by(ask.apparent)));
    }
    say(&out);
    bad.iter().for_each(|(p, e)| eprintln!("fathom: {}: {e}", p.display()));
    ok
}

// ---------- disks ----------

/// Each real disk once, where it's first mounted, and how full it is.
pub fn disks(json: bool) {
    let mut v: Vec<mounts::Mount> = mounts::all().into_iter().filter(|m| m.skip().is_none()).collect();
    v.sort_by_key(|m| (m.path.components().count(), m.path.clone()));
    let mut rows: Vec<(mounts::Mount, Vec<PathBuf>, [u64; 3])> = Vec::new();
    for m in v {
        // btrfs subvolumes are mounts of one disk, and share its space
        if let Some(r) = rows.iter_mut().find(|r| r.0.source == m.source) {
            r.1.push(m.path);
            continue;
        }
        let Ok(p) = std::ffi::CString::new(m.path.as_os_str().as_bytes()) else { continue };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(p.as_ptr(), &mut st) } == 0 && st.f_blocks > 0 {
            let b = st.f_frsize;
            rows.push((m, vec![], [st.f_blocks * b, (st.f_blocks - st.f_bfree) * b, st.f_bavail * b]));
        }
    }
    if json {
        let items: Vec<Value> = rows
            .iter()
            .map(|(m, also, [size, used, free])| {
                let also: Vec<_> = also.iter().map(|p| p.to_string_lossy()).collect();
                json!({ "path": m.path.to_string_lossy(), "source": m.source, "fs": m.fs, "size": size, "used": used, "free": free, "also_at": also })
            })
            .collect();
        let mut m = Map::new();
        m.insert("fathom".into(), json!(1));
        m.insert("command".into(), json!("disks"));
        m.insert("items".into(), items.into());
        return say(&lines(&m));
    }
    let l = look();
    let Look { dim, bold, off, .. } = l;
    let w = rows.iter().map(|r| text::width(&clean(r.0.path.as_os_str()))).max().unwrap_or(0).min(40);
    let mut out = String::new();
    for (m, _, [size, used, free]) in &rows {
        let frac = *used as f64 / (*size).max(1) as f64;
        let _ = writeln!(
            out,
            "{bold}{}{off}   {}   {:>4}   {} of {}, {bold}{}{off} free   {dim}{}  {}{off}",
            fit(&clean(m.path.as_os_str()), w),
            l.bar(frac, 20),
            pct(frac),
            human(*used),
            human(*size),
            human(*free),
            m.fs,
            m.source
        );
    }
    say(&out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Filter, tests::Temp};

    fn ask(path: &Path, rows: usize) -> Ask {
        let opts = Options { filter: Some(Filter { apparent: true, ..Default::default() }), ..Default::default() };
        Ask { path: path.into(), json: true, apparent: true, depth: 9, rows, min: 0, dirs: false, max_age: None, save: false, progress: false, opts }
    }

    fn json(cmd: Cmd, a: &Ask) -> Value {
        let files = matches!(cmd, Cmd::Top | Cmd::Find) && !a.dirs;
        let g = fresh(cmd, a, files).unwrap();
        let s = match cmd {
            Cmd::Tree => tree(a, &g),
            Cmd::Types => types(a, &g),
            Cmd::Size => unreachable!(),
            _ if a.dirs => folders(cmd, a, &g),
            _ => hits(cmd, a, &g),
        };
        serde_json::from_str(&s).unwrap()
    }

    fn sample(name: &str) -> Temp {
        let d = Temp::new(name);
        d.file("one/two/three/big.iso", 2 << 20);
        d.file("one/two/three/small", 100);
        d.file("web/node_modules/x/node_modules/y/a.js", 300);
        d.file("web/node_modules/b.js", 200);
        d.file("web/index.html", 50);
        d
    }

    #[test]
    fn the_tree_adds_up_however_much_is_shown() {
        let d = sample("q-tree");
        let total = (2 << 20) + 650;
        for rows in 1..12 {
            let j = json(Cmd::Tree, &ask(&d.0, rows));
            let items = j["items"].as_array().unwrap();
            assert!(items.len() <= rows);
            assert_eq!(j["total"]["size"], total);
            // everything not opened up, plus what isn't shown, is the whole
            let shown = |p: &str| items.iter().any(|i| i["path"].as_str().unwrap().starts_with(&format!("{p}/")) || (i["kind"] == "small_files" && i["path"] == p));
            let leaves: u64 = items.iter().filter(|i| i["kind"] != "dir" || !shown(i["path"].as_str().unwrap())).map(|i| i["size"].as_u64().unwrap()).sum();
            let hidden: u64 = items.iter().filter(|i| i["kind"] == "dir" && shown(i["path"].as_str().unwrap())).map(|i| i["not_shown"]["bytes"].as_u64().unwrap()).sum();
            let top: u64 = j["more"]["bytes"].as_u64().unwrap() - items.iter().filter(|i| i["kind"] == "dir").map(|i| i["not_shown"]["bytes"].as_u64().unwrap()).sum::<u64>();
            assert_eq!(leaves + hidden + top, total, "{rows} rows: {j:#}");
        }
        let j = json(Cmd::Tree, &ask(&d.0, 50));
        assert_eq!(j["items"][0]["path"], d.0.join("one/two/three").to_str().unwrap()); // folded
        assert_eq!((j["complete"].clone(), j["more"]["count"].clone()), (true.into(), 0.into()));
    }

    #[test]
    fn finds_files_and_outermost_folders() {
        let d = sample("q-find");
        let mut a = ask(&d.0, 1);
        a.opts.filter = Some(Filter { exts: vec!["js".into()], apparent: true, ..Default::default() });
        let j = json(Cmd::Find, &a);
        assert_eq!((j["matched"]["files"].clone(), j["matched"]["size"].clone()), (2.into(), 500.into()));
        assert_eq!((j["more"]["count"].clone(), j["more"]["bytes"].clone()), (1.into(), 200.into()));
        assert_eq!(j["items"][0]["size"], 300);
        a.opts.filter = Some(Filter { names: vec!["node_modules".into()], apparent: true, ..Default::default() });
        a.dirs = true;
        let j = json(Cmd::Find, &a);
        assert_eq!((j["matched"]["dirs"].clone(), j["matched"]["size"].clone()), (1.into(), 500.into()));
        let mut a = ask(&d.0, 9);
        a.dirs = true;
        let j = json(Cmd::Top, &a);
        let first = j["items"][0]["path"].as_str().unwrap();
        assert!(first.ends_with("one/two/three"), "{first}"); // not one/, which is all three/
    }

    #[test]
    fn biggest_files_and_types() {
        let d = sample("q-top");
        let j = json(Cmd::Top, &ask(&d.0, 2));
        assert!(j["items"][0]["path"].as_str().unwrap().ends_with("big.iso"));
        assert_eq!((j["items"].as_array().unwrap().len(), j["more"]["count"].clone()), (2, 3.into()));
        let j = json(Cmd::Types, &ask(&d.0, 2));
        assert_eq!((j["items"][0]["ext"].clone(), j["items"][1]["ext"].clone()), ("iso".into(), "js".into()));
        assert_eq!(j["more"]["bytes"], 150);
    }
}
