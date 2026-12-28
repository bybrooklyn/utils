//! The interface: the scanned folders, biggest first, to walk around in while they're still being
//! added up. Drawing is in draw.rs.

use crate::{
    scan::{self, Options, Scan, Small},
    text, trash,
    tree::{Kind, NONE, ROOT, Sums, Tree},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    crossterm::{
        cursor,
        event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
        execute,
        terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
    },
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Esc twice within this long quits.
const TWICE: Duration = Duration::from_millis(1000);
/// How many files the biggest-files view lists.
const BIGGEST: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    Folders,
    Files,
    Types,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    Size,
    Files,
    Date,
    Name,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Browse,
    Filter,
    Help,
    Info,
    Confirm, // trash it? y or n
}

/// What's between the brackets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Graph {
    Bar,
    Share,
    Both,
    None,
}

/// What a row stands for, the same from one refresh to the next: a name in a folder.
pub type Key = (u32, Box<[u8]>);

#[derive(Clone, Debug)]
pub struct Row {
    pub key: Key,
    pub id: Option<u32>, // its entry in the tree, when it has one
    pub label: String,
    pub dir: bool,
    pub kind: Kind,
    pub flag: char,
    pub up: bool, // the way up to the parent folder
    pub sums: Sums,
    pub dirs: u32,
    pub mtime: i64,
    pub target: Option<PathBuf>, // where a symlink points
    pub note: &'static str,
    pub real: bool, // a file or folder, and not a type or the small files together
}

impl Row {
    /// A row that isn't a file or folder.
    fn plain(key: Key, label: String, sums: Sums) -> Row {
        let (kind, flag) = (Kind::File, ' ');
        Row { key, id: None, label, dir: false, kind, flag, up: false, sums, dirs: 0, mtime: 0, target: None, note: "", real: false }
    }
}

/// Something that went to the trash, and what has to be put back in the tree with it.
struct Trashed {
    path: PathBuf,
    key: Key,
    id: Option<u32>,
    sums: Sums,
}

type SmallFiles = (u32, Vec<Small>);
type Types = (u32, Vec<(Box<[u8]>, Sums)>);

pub struct App {
    pub tree: Arc<Mutex<Tree>>,
    opts: Options,
    pub apparent: bool,
    pub scan: Option<Scan>,
    pub took: Duration, // the last whole scan
    pub whole: bool,        // the scan under way is of everything, not one folder again
    rolled: Instant,
    roll_cost: Duration,
    pub dir: u32,
    back: Vec<u32>,
    pub view: View,
    pub sort: Sort,
    pub backwards: bool,
    pub graph: Graph,
    pub counts: bool,
    pub times: bool,
    pub mode: Mode,
    pub filter: String,
    pub rows: Vec<Row>,
    pub total: Sums, // the folder you're in
    pub dirs: u32,
    pub sel: usize,
    pub scroll: usize,
    moved: bool, // the cursor has been used here, so it stays on its row
    pub height: usize,
    pub marked: HashSet<Key>,
    small: Option<SmallFiles>,
    small_rx: Option<mpsc::Receiver<SmallFiles>>,
    elsewhere: HashSet<Box<[u8]>>, // hard links here that are counted under another name
    pub types: Option<Scan>,       // adding up the endings in this folder
    types_done: Option<Types>,
    job: Option<mpsc::Receiver<(Vec<Trashed>, Option<String>)>>,
    undo: Vec<Vec<Trashed>>,
    pub msg: Option<(String, Instant)>,
    twice: Option<(KeyCode, Instant)>,
    click: Option<(Instant, usize)>,
    pub body_top: u16,
    pub crumbs: Vec<(u16, u16, u32)>, // where the breadcrumbs were drawn, and their folders
    pub help_scroll: usize,
    pub done: bool,
}

/// Scans `path` and shows it until told to quit.
pub fn run(path: &Path, opts: Options, apparent: bool) -> io::Result<()> {
    let mut app = App::new(path, opts, apparent)?;
    std::panic::set_hook(Box::new(|info| {
        restore();
        eprintln!("fathom crashed: {info}");
    }));
    terminal::enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, cursor::Hide)?;
    let result = Terminal::new(CrosstermBackend::new(io::stdout())).and_then(|mut t| {
        while !app.done {
            app.tick();
            t.draw(|f| app.draw(f))?;
            if event::poll(app.wait())? {
                // everything that's come in, so a fast wheel doesn't queue up frames
                loop {
                    match event::read()? {
                        Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
                        Event::Mouse(m) => app.mouse(m),
                        _ => {}
                    }
                    if app.done || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
        Ok(())
    });
    restore();
    if let (Ok(()), Some(rx)) = (&result, app.job.take()) {
        let _ = rx.recv(); // let a move to the trash finish
    }
    result
}

fn restore() {
    let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen, cursor::Show);
    let _ = terminal::disable_raw_mode();
}

impl App {
    pub fn new(path: &Path, mut opts: Options, apparent: bool) -> io::Result<App> {
        opts.filter = None;
        let scan = scan::start(path, opts.clone())?;
        let mut app = App {
            tree: scan.tree.clone(),
            opts,
            apparent,
            scan: Some(scan),
            took: Duration::ZERO,
            whole: true,
            rolled: Instant::now(),
            roll_cost: Duration::ZERO,
            dir: ROOT,
            back: Vec::new(),
            view: View::Folders,
            sort: Sort::Size,
            backwards: false,
            graph: Graph::Both,
            counts: false,
            times: false,
            mode: Mode::Browse,
            filter: String::new(),
            rows: Vec::new(),
            total: Sums::default(),
            dirs: 0,
            sel: 0,
            scroll: 0,
            moved: false,
            height: 1,
            marked: HashSet::new(),
            small: None,
            small_rx: None,
            elsewhere: HashSet::new(),
            types: None,
            types_done: None,
            job: None,
            undo: Vec::new(),
            msg: None,
            twice: None,
            click: None,
            body_top: 0,
            crumbs: Vec::new(),
            help_scroll: 0,
            done: false,
        };
        app.read_small();
        Ok(app)
    }

    fn wait(&self) -> Duration {
        let busy = self.scan.is_some() || self.types.is_some() || self.job.is_some() || self.small_rx.is_some();
        Duration::from_millis(if busy { 50 } else { 500 })
    }

    /// Takes in whatever the threads have finished since last time.
    pub fn tick(&mut self) {
        if self.msg.as_ref().is_some_and(|m| m.1.elapsed() > Duration::from_secs(6)) {
            self.msg = None;
        }
        let mut stale = false;
        if let Some(Ok(s)) = self.small_rx.as_ref().map(|rx| rx.try_recv()) {
            (self.small, self.small_rx) = (Some(s), None);
            stale = true;
        }
        if self.scan.as_ref().is_some_and(Scan::done) {
            let mut s = self.scan.take().unwrap();
            s.wait();
            if self.whole {
                self.took = s.began().elapsed();
            }
            self.find_elsewhere();
            stale = true;
        } else if self.scan.is_some() && self.rolled.elapsed() > (self.roll_cost * 8).max(Duration::from_millis(150)) {
            let t = Instant::now();
            self.tree.lock().unwrap().roll_up();
            (self.rolled, self.roll_cost) = (Instant::now(), t.elapsed());
            stale = true;
        }
        if self.types.as_ref().is_some_and(Scan::done) {
            let found = self.types.take().unwrap().wait();
            self.types_done = Some((self.dir, found.types.into_iter().collect()));
            stale = true;
        }
        if let Some(Ok((gone, why))) = self.job.as_ref().map(|rx| rx.try_recv()) {
            self.job = None;
            self.trashed(gone, why);
            stale = true;
        }
        if self.view == View::Types && self.scan.is_none() && self.types.is_none() && self.types_done.as_ref().is_none_or(|t| t.0 != self.dir) {
            let opts = Options { types: true, note: false, ..self.opts.clone() };
            match scan::start(&self.path(), opts) {
                Ok(s) => self.types = Some(s),
                Err(e) => {
                    self.types_done = Some((self.dir, Vec::new()));
                    self.say(format!("can't read it: {}", e.kind()));
                }
            }
        }
        if stale {
            self.refresh();
        }
    }

    pub fn path(&self) -> PathBuf {
        self.tree.lock().unwrap().path(self.dir)
    }

    pub fn say(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now()));
    }

    /// Reads the files too small to be in the tree, for the folder you're in.
    fn read_small(&mut self) {
        self.small = None;
        let (tx, rx) = mpsc::channel();
        let (dir, path, follow) = (self.dir, self.path(), self.opts.follow);
        thread::spawn(move || tx.send((dir, scan::small(&path, follow).unwrap_or_default())));
        self.small_rx = Some(rx);
        self.find_elsewhere();
    }

    fn find_elsewhere(&mut self) {
        self.elsewhere.clear();
        if self.scan.is_none() {
            let t = self.tree.lock().unwrap();
            self.elsewhere.extend(t.links.iter().filter(|l| l.dir == self.dir && !l.counts()).map(|l| l.name(&t.names).into()));
        }
    }

    /// Makes the rows again from the tree, keeping the cursor on what it was on.
    pub fn refresh(&mut self) {
        let was = self.rows.get(self.sel).filter(|_| self.moved).map(|r| r.key.clone());
        let tree = self.tree.clone();
        let t = tree.lock().unwrap();
        if t.is_gone(self.dir) {
            // trashed, or replaced while its parent was scanned again: go up to what's still there
            while self.dir != ROOT && t.is_gone(self.dir) {
                self.dir = t.node(self.dir).parent;
            }
            drop(t);
            self.moved = false;
            self.read_small();
            return self.refresh();
        }
        (self.total, self.dirs) = (t.node(self.dir).total, t.node(self.dir).dirs);
        let mut rows = match self.view {
            View::Folders => self.folder_rows(&t),
            View::Files => self.file_rows(&t),
            View::Types => self.type_rows(),
        };
        drop(t);
        if !self.filter.is_empty() {
            let want = self.filter.to_lowercase();
            rows.retain(|r| r.label.to_lowercase().contains(&want));
        }
        let by = |r: &Row| r.sums.by(self.apparent);
        rows.sort_by(|a, b| {
            let first = match self.sort {
                Sort::Size => by(b).cmp(&by(a)),
                Sort::Files => b.sums.files.cmp(&a.sums.files),
                Sort::Date => b.mtime.cmp(&a.mtime),
                Sort::Name => std::cmp::Ordering::Equal,
            };
            let first = first.then_with(|| natural(&a.label, &b.label));
            if self.backwards { first.reverse() } else { first }
        });
        if self.view == View::Folders && self.dir != ROOT && self.filter.is_empty() {
            let up = Row::plain((self.dir, b"..".as_slice().into()), "..".into(), Sums::default());
            rows.insert(0, Row { dir: true, up: true, ..up });
        }
        self.rows = rows;
        if !self.moved {
            // on the first item, not on the way up
            self.sel = usize::from(self.rows.first().is_some_and(|r| r.up));
        }
        if let Some(i) = was.and_then(|k| self.rows.iter().position(|r| r.key == k)) {
            self.sel = i;
        }
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
    }

    fn folder_rows(&self, t: &Tree) -> Vec<Row> {
        let mut rows: Vec<Row> = t.kids(self.dir).map(|id| self.node_row(t, id)).collect();
        let own = t.node(self.dir).own;
        match self.small.as_ref().filter(|s| s.0 == self.dir) {
            Some((_, small)) => {
                let here: HashSet<&[u8]> = rows.iter().map(|r| &*r.key.1).collect();
                let small = small.iter().filter(|s| !here.contains(&*s.name));
                let small: Vec<Row> = small
                    .map(|s| {
                        // a link counted under another name still shows its size, as in ncdu
                        let other = s.links && self.elsewhere.contains(&s.name);
                        let link = s.target.is_some();
                        Row {
                            flag: if link { '@' } else if s.links { 'H' } else { ' ' },
                            mtime: s.mtime,
                            target: s.target.clone(),
                            note: if other { "counted under another name" } else { "" },
                            real: true,
                            ..Row::plain((self.dir, s.name.clone()), text::clean(OsStr::from_bytes(&s.name)), s.sums)
                        }
                    })
                    .collect();
                rows.extend(small);
            }
            None if own.files > 0 => rows.push(Row::plain((self.dir, Box::default()), "(small files)".into(), own)),
            None => {}
        }
        rows
    }

    fn node_row(&self, t: &Tree, id: u32) -> Row {
        let n = t.node(id);
        let note = match n.kind {
            Kind::Unreadable => "can't be read",
            Kind::Partial => "not all of it could be read",
            k => k.skipped().unwrap_or(""),
        };
        Row {
            key: (n.parent, t.name(id).into()),
            id: Some(id),
            label: text::clean(OsStr::from_bytes(t.name(id))),
            dir: t.is_dir(id),
            kind: n.kind,
            flag: App::flag(n.kind, n.bad, n.link, n.total.files == 0 && n.dirs == 0),
            up: false,
            sums: n.total,
            dirs: n.dirs,
            mtime: n.mtime,
            target: None,
            note,
            real: true,
        }
    }

    fn file_rows(&self, t: &Tree) -> Vec<Row> {
        let mut ids = t.all_under(self.dir);
        ids.retain(|&id| !t.is_dir(id));
        ids.sort_unstable_by_key(|&id| std::cmp::Reverse(t.node(id).own.by(self.apparent)));
        ids.truncate(BIGGEST);
        let top = t.path(self.dir);
        let label = |id| text::clean(t.path(id).strip_prefix(&top).unwrap_or(Path::new("")).as_os_str());
        ids.into_iter().map(|id| Row { label: label(id), ..self.node_row(t, id) }).collect()
    }

    fn type_rows(&self) -> Vec<Row> {
        let done = self.types_done.iter().filter(|t| t.0 == self.dir).flat_map(|t| &t.1);
        let label = |e: &[u8]| if e.is_empty() { "(no extension)".into() } else { format!(".{}", text::clean(OsStr::from_bytes(e))) };
        done.map(|(e, s)| Row::plain((NONE, e.clone()), label(e), *s)).collect()
    }

    // ---------- moving around ----------

    fn step(&mut self, by: isize) {
        self.sel = self.sel.saturating_add_signed(by).min(self.rows.len().saturating_sub(1));
        self.moved = true;
    }

    /// Goes to a folder, with the cursor on `on` when it's given.
    fn go(&mut self, dir: u32, on: Option<Key>) {
        if dir != self.dir {
            self.back.push(self.dir);
        }
        self.land(dir, on);
    }

    fn land(&mut self, dir: u32, on: Option<Key>) {
        self.dir = dir;
        self.view = View::Folders;
        self.filter.clear();
        self.marked.clear();
        self.types = None;
        (self.sel, self.scroll, self.moved) = (0, 0, false);
        self.read_small();
        self.refresh();
        if let Some(i) = on.and_then(|k| self.rows.iter().position(|r| r.key == k)) {
            (self.sel, self.moved) = (i, true);
        }
    }

    fn open(&mut self) {
        let Some(r) = self.rows.get(self.sel).cloned() else { return };
        if r.up {
            return self.up();
        }
        match (self.view, r.id) {
            (View::Folders, Some(id)) if r.dir => match r.kind {
                Kind::Unreadable => self.say("you can't read that folder"),
                k if k.skipped().is_some() => {
                    // some real disks are further down in what was left out
                    if self.tree.lock().unwrap().node(id).first == NONE {
                        self.say(format!("left out of the scan: {}", r.note));
                    } else {
                        self.go(id, None);
                    }
                }
                _ => self.go(id, None),
            },
            (View::Files, Some(_)) => self.go(r.key.0, Some(r.key)),
            _ => {}
        }
    }

    fn up(&mut self) {
        if self.view != View::Folders {
            return self.show(View::Folders);
        }
        if self.dir == ROOT {
            return self.say("this is where the scan starts");
        }
        let (parent, name) = {
            let t = self.tree.lock().unwrap();
            (t.node(self.dir).parent, t.name(self.dir).into())
        };
        self.go(parent, Some((parent, name)));
    }

    fn go_back(&mut self) {
        while let Some(d) = self.back.pop() {
            let gone = self.tree.lock().unwrap().is_gone(d);
            if !gone && d != self.dir {
                return self.land(d, None);
            }
        }
    }

    /// Sorts by something, or the other way round when it's sorted by that already.
    fn sort_by(&mut self, s: Sort) {
        (self.backwards, self.sort) = (self.sort == s && !self.backwards, s);
        self.refresh();
    }

    fn show(&mut self, v: View) {
        self.view = v;
        self.types = None;
        self.marked.clear();
        self.filter.clear();
        (self.sel, self.scroll, self.moved) = (0, 0, false);
        self.refresh();
    }

    pub fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.done = true;
            return;
        }
        let again = self.twice.take().is_some_and(|(c, t)| c == k.code && t.elapsed() < TWICE);
        self.msg = None;
        let page = self.height.saturating_sub(1).max(1) as isize;
        if self.mode == Mode::Help {
            match k.code {
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                KeyCode::Down => self.help_scroll += 1,
                _ => self.mode = Mode::Browse,
            }
            return;
        }
        // moving works while typing a filter too
        match k.code {
            KeyCode::Up => return self.step(if ctrl { -5 } else { -1 }),
            KeyCode::Down => return self.step(if ctrl { 5 } else { 1 }),
            KeyCode::PageUp => return self.step(-page),
            KeyCode::PageDown => return self.step(page),
            KeyCode::Home => return self.step(isize::MIN + 1),
            KeyCode::End => return self.step(isize::MAX),
            _ => {}
        }
        if self.mode == Mode::Browse && !ctrl {
            match k.code {
                KeyCode::Char('k') => return self.step(-1),
                KeyCode::Char('j') => return self.step(1),
                _ => {}
            }
        }
        if self.mode == Mode::Filter {
            match k.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.mode = Mode::Browse;
                }
                KeyCode::Tab => self.mode = Mode::Browse,
                KeyCode::Enter => {
                    self.mode = Mode::Browse;
                    return self.open();
                }
                KeyCode::Backspace => _ = self.filter.pop(),
                KeyCode::Char(c) if !ctrl => self.filter.push(c),
                _ => return,
            }
            (self.sel, self.moved) = (0, false);
            return self.refresh();
        }
        if self.mode == Mode::Info || self.mode == Mode::Confirm {
            let yes = self.mode == Mode::Confirm && k.code == KeyCode::Char('y');
            self.mode = Mode::Browse;
            if yes {
                self.trash();
            }
            return;
        }
        match k.code {
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => self.open(),
            KeyCode::Left | KeyCode::Char('h' | '<') => self.up(),
            KeyCode::Backspace => self.go_back(),
            KeyCode::Tab => self.show(match self.view {
                View::Folders => View::Files,
                View::Files => View::Types,
                View::Types => View::Folders,
            }),
            KeyCode::Char('q') => self.done = true,
            KeyCode::Esc if again => self.done = true,
            KeyCode::Esc if !self.marked.is_empty() => self.marked.clear(),
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refresh();
            }
            KeyCode::Esc => self.twice = Some((k.code, Instant::now())),
            KeyCode::Char('s') if ctrl => {
                self.sort_by(match self.sort {
                    Sort::Size => Sort::Files,
                    Sort::Files => Sort::Date,
                    Sort::Date => Sort::Name,
                    Sort::Name => Sort::Size,
                });
            }
            KeyCode::Char('n') => self.sort_by(Sort::Name),
            KeyCode::Char('s') => self.sort_by(Sort::Size),
            KeyCode::Char('C') => self.sort_by(Sort::Files),
            KeyCode::Char('M') => self.sort_by(Sort::Date),
            KeyCode::Char('c') => self.counts = !self.counts,
            KeyCode::Char('m') => self.times = !self.times,
            KeyCode::Char('g') => {
                self.graph = match self.graph {
                    Graph::Both => Graph::Bar,
                    Graph::Bar => Graph::Share,
                    Graph::Share => Graph::None,
                    Graph::None => Graph::Both,
                }
            }
            KeyCode::Char('i') if self.rows.get(self.sel).is_some_and(|r| !r.up) => self.mode = Mode::Info,
            KeyCode::Char('d') if !self.marked.is_empty() || self.rows.get(self.sel).is_some_and(|r| r.real) => self.mode = Mode::Confirm,
            KeyCode::Char('z') if ctrl => self.undo_last(),
            KeyCode::Char('/') => self.mode = Mode::Filter,
            KeyCode::Char('?') => (self.mode, self.help_scroll) = (Mode::Help, 0),
            KeyCode::Char('a') => {
                self.apparent = !self.apparent;
                self.refresh();
            }
            KeyCode::Char('r') => self.rescan(self.dir),
            KeyCode::Char(' ') => {
                if let Some(r) = self.rows.get(self.sel).filter(|r| r.real) {
                    let key = r.key.clone();
                    if !self.marked.remove(&key) {
                        self.marked.insert(key);
                    }
                }
                self.step(1);
            }
            KeyCode::Char('D') => self.trash(),
            _ => {}
        }
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp if self.mode == Mode::Help => self.help_scroll = self.help_scroll.saturating_sub(3),
            MouseEventKind::ScrollDown if self.mode == Mode::Help => self.help_scroll += 3,
            MouseEventKind::ScrollUp => self.step(-3),
            MouseEventKind::ScrollDown => self.step(3),
            MouseEventKind::Down(MouseButton::Left) if matches!(self.mode, Mode::Browse | Mode::Filter) => {
                if let Some(&(.., d)) = self.crumbs.iter().find(|c| m.row == 0 && (c.0..c.1).contains(&m.column)) {
                    if d != self.dir || self.view != View::Folders {
                        self.go(d, None);
                    }
                    return;
                }
                let Some(i) = m.row.checked_sub(self.body_top).map(|y| self.scroll + y as usize) else { return };
                if i >= self.rows.len() || i >= self.scroll + self.height {
                    return;
                }
                let again = self.click.take().is_some_and(|(t, was)| was == i && t.elapsed() < Duration::from_millis(500));
                (self.sel, self.moved) = (i, true);
                if again {
                    self.mode = Mode::Browse;
                    self.open();
                } else {
                    self.click = Some((Instant::now(), i));
                }
            }
            _ => {}
        }
    }

    // ---------- changing things ----------

    /// Whether the tree can be changed now, saying so when it can't.
    fn free(&mut self) -> bool {
        if self.scan.is_some() {
            self.say("still scanning, wait for it to finish");
        } else if self.job.is_some() {
            self.say("still moving the last ones to the trash");
        }
        self.scan.is_none() && self.job.is_none()
    }

    fn rescan(&mut self, dir: u32) {
        if !self.free() {
            return;
        }
        match scan::again(self.tree.clone(), dir, self.opts.clone()) {
            Ok(s) => {
                self.scan = Some(s);
                (self.whole, self.rolled, self.types_done) = (dir == ROOT, Instant::now(), None);
                self.marked.clear();
                self.read_small();
            }
            Err(e) => self.say(format!("can't scan it again: {}", e.kind())),
        }
    }

    /// Moves the marked files, or the one under the cursor, to the trash.
    fn trash(&mut self) {
        if !self.free() {
            return;
        }
        let marked: Vec<&Row> = self.rows.iter().filter(|r| self.marked.contains(&r.key)).collect();
        let hidden = self.marked.len() - marked.len();
        let rows = if self.marked.is_empty() { self.rows.get(self.sel).into_iter().collect() } else { marked };
        if hidden > 0 {
            return self.say(format!("{} marked can't be seen; esc lets go of the marks", text::count(hidden as u64, "file")));
        }
        let mut what = Vec::new();
        let mut no = None;
        {
            let t = self.tree.lock().unwrap();
            for r in rows {
                let path = t.path(r.key.0).join(OsStr::from_bytes(&r.key.1));
                // moving a folder would take what's mounted in it along
                let mounted = |id| t.all_under(id).iter().any(|&i| t.node(i).mount);
                if !r.real {
                    no = Some("that isn't a file".to_string());
                } else if trash::in_bin(&path) {
                    no = Some("it's in the trash already; emptying the trash frees the space".into());
                } else if r.id.is_some_and(mounted) {
                    no = Some(format!("{} has a disk mounted in it", r.label));
                } else {
                    what.push(Trashed { path, key: r.key.clone(), id: r.id, sums: r.sums });
                }
            }
        }
        if let Some(no) = no {
            return self.say(no);
        }
        if what.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut gone, mut why) = (Vec::new(), None);
            for x in what {
                match trash::trash(&x.path) {
                    Ok(()) => gone.push(x),
                    Err(e) => why = Some(e),
                }
            }
            let _ = tx.send((gone, why));
        });
        self.job = Some(rx);
        self.say("moving it to the trash…");
    }

    fn trashed(&mut self, gone: Vec<Trashed>, why: Option<String>) {
        self.put(&gone, true);
        let mut all = Sums::default();
        gone.iter().for_each(|g| all.add(g.sums));
        let what = match &gone[..] {
            [one] => text::clean(one.path.file_name().unwrap_or_default()),
            many => text::count(many.len() as u64, "item"),
        };
        match why {
            Some(e) if gone.is_empty() => self.say(format!("couldn't trash it: {e}")),
            Some(e) => self.say(format!("trashed {what}, but not everything: {e}")),
            None => self.say(format!(
                "trashed {what}, {}; ctrl z puts it back, and emptying the trash frees the space",
                text::human(all.by(self.apparent))
            )),
        }
        if !gone.is_empty() {
            self.marked.clear();
            self.undo.push(gone);
            self.scan_bin();
        }
    }

    /// Takes things out of the tree, or puts them back in it.
    fn put(&mut self, what: &[Trashed], gone: bool) {
        let mut t = self.tree.lock().unwrap();
        for x in what {
            let (dir, name) = (x.key.0, &x.key.1);
            let link = t.links.iter().position(|l| l.dir == dir && *l.name(&t.names) == **name);
            if let Some(i) = link.filter(|_| x.id.is_none_or(|id| !t.is_dir(id))) {
                t.links[i].gone = gone; // which name it's counted under is settled below
            } else if let Some(id) = x.id {
                t.node_mut(id).gone = gone;
            } else if gone {
                t.node_mut(dir).own.sub(x.sums);
            } else {
                t.node_mut(dir).own.add(x.sums);
            }
        }
        t.settle_links();
        t.roll_up();
        drop(t);
        self.types_done = None;
        self.read_small();
    }

    /// When the trash is in the scan too, what was moved there is counted there.
    fn scan_bin(&mut self) {
        let bin = {
            let t = self.tree.lock().unwrap();
            let bin = trash::home_bin();
            t.find(&bin.join("files")).or_else(|| t.find(&bin)).filter(|&id| matches!(t.node(id).kind, Kind::Dir | Kind::Partial))
        };
        if let Some(id) = bin
            && let Ok(s) = scan::again(self.tree.clone(), id, self.opts.clone())
        {
            (self.scan, self.whole, self.rolled) = (Some(s), false, Instant::now());
        }
    }

    fn undo_last(&mut self) {
        if self.undo.is_empty() {
            return self.say("nothing to undo");
        }
        if !self.free() {
            return;
        }
        let (mut back, mut why) = (Vec::new(), None);
        for x in self.undo.pop().unwrap() {
            match trash::untrash(&x.path) {
                Ok(()) => back.push(x),
                Err(e) => why = Some(e),
            }
        }
        // if its folder was scanned again since, the tree has forgotten it and has to look
        let stale = {
            let t = self.tree.lock().unwrap();
            let lost = |x: &Trashed| t.is_gone(x.key.0) || x.id.is_some_and(|id| t.node(id).next == id);
            back.iter().find(|x| lost(x)).and_then(|x| {
                x.path.ancestors().skip(1).find_map(|p| t.find(p)).filter(|&id| t.is_dir(id))
            })
        };
        match stale {
            Some(id) => self.rescan(id),
            None if !back.is_empty() => {
                self.put(&back, false);
                self.scan_bin();
            }
            None => {}
        }
        let n = text::count(back.len() as u64, "item");
        self.say(match why {
            Some(e) => format!("put back {n}; {e}"),
            None => format!("put back {n}"),
        });
        self.refresh();
    }
}

/// file2 before file10, case ignored.
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let num = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        s.push(c);
                    }
                    s.trim_start_matches('0').to_string()
                };
                let (s, t) = (num(&mut x), num(&mut y));
                let o = s.len().cmp(&t.len()).then(s.cmp(&t));
                if o.is_ne() {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o.is_ne() {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::Temp;
    use ratatui::backend::TestBackend;
    use std::fs;

    /// Waits for every thread, then draws, and gives the screen as text.
    fn settle(app: &mut App) -> String {
        loop {
            app.tick();
            if app.scan.is_none() && app.types.is_none() && app.job.is_none() && app.small_rx.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        screen(app, 100, 20)
    }

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer().clone();
        (0..h).map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
    }

    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            let (code, mods) = match c {
                '→' => (KeyCode::Right, KeyModifiers::NONE),
                '←' => (KeyCode::Left, KeyModifiers::NONE),
                '↓' => (KeyCode::Down, KeyModifiers::NONE),
                '⇥' => (KeyCode::Tab, KeyModifiers::NONE),
                '⌫' => (KeyCode::Backspace, KeyModifiers::NONE),
                '⎋' => (KeyCode::Esc, KeyModifiers::NONE),
                'Ş' => (KeyCode::Char('s'), KeyModifiers::CONTROL),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            app.key(KeyEvent::new(code, mods));
        }
    }

    fn sample(name: &str) -> (Temp, App) {
        let d = Temp::new(name);
        d.file("big/movie.mkv", 3 << 20);
        d.file("big/notes.txt", 5000);
        d.file("mid/a.log", 500_000);
        d.file("tiny", 10);
        fs::hard_link(d.0.join("big/notes.txt"), d.0.join("mid/same.txt")).unwrap();
        let app = App::new(&d.0, Options::default(), true).unwrap();
        (d, app)
    }

    fn labels(app: &App) -> Vec<&str> {
        app.rows.iter().map(|r| r.label.as_str()).collect()
    }

    #[test]
    fn walking_around() {
        let (_d, mut app) = sample("tui-walk");
        let s = settle(&mut app);
        assert_eq!(labels(&app), ["big", "mid", "tiny"]);
        assert!(s.contains("big/") && s.contains("  3.0 MiB  ━━━━"), "{s}");
        press(&mut app, "→");
        settle(&mut app);
        assert_eq!(labels(&app), ["..", "movie.mkv", "notes.txt"]);
        press(&mut app, "←");
        settle(&mut app);
        assert_eq!(app.rows[app.sel].label, "big");
        press(&mut app, "↓→");
        let s = settle(&mut app);
        assert_eq!(labels(&app), ["..", "a.log", "same.txt"]);
        assert!(s.contains("H   4.9 KiB"), "{s}");
        assert_eq!((app.sel, app.total.size), (1, 500_000));
        press(&mut app, "↓i");
        let s = settle(&mut app);
        assert!(s.contains("counted under another name"), "{s}");
        press(&mut app, "i");
        press(&mut app, "⌫");
        settle(&mut app);
        assert_eq!(app.dir, ROOT);
        press(&mut app, "⇥");
        settle(&mut app);
        assert_eq!(labels(&app), ["big/movie.mkv"]);
        press(&mut app, "→"); // to the folder it's in, with the cursor on it
        settle(&mut app);
        assert_eq!(app.rows[app.sel].label, "movie.mkv");
        press(&mut app, "⇥⇥");
        settle(&mut app);
        assert_eq!(labels(&app), [".mkv", ".txt"]);
    }

    #[test]
    fn sorting_filtering_and_quitting() {
        let (_d, mut app) = sample("tui-sort");
        settle(&mut app);
        press(&mut app, "ŞŞŞ");
        assert_eq!((app.sort, labels(&app)), (Sort::Name, vec!["big", "mid", "tiny"]));
        press(&mut app, "n");
        assert_eq!(labels(&app), ["tiny", "mid", "big"]);
        press(&mut app, "sgcm");
        assert_eq!(labels(&app), ["big", "mid", "tiny"]);
        press(&mut app, "/I");
        assert_eq!(labels(&app), ["big", "mid", "tiny"]);
        press(&mut app, "D"); // typed, not a command
        assert_eq!((app.filter.as_str(), labels(&app)), ("ID", vec!["mid"]));
        press(&mut app, "⎋");
        assert_eq!(app.rows.len(), 3);
        press(&mut app, "⎋↓⎋");
        assert!(!app.done);
        press(&mut app, "dn");
        assert!(app.job.is_none() && app.mode == Mode::Browse);
        press(&mut app, "?");
        let s = settle(&mut app);
        assert!(s.contains("trash"), "{s}");
        press(&mut app, "⎋q");
        assert!(app.done);
    }

    #[test]
    fn small_screens_and_odd_names() {
        let d = Temp::new("tui-odd");
        d.file("日本語のとても長い名前のファイル.txt", 10);
        fs::write(d.0.join(OsStr::from_bytes(b"\x1b[31m\xff")), "x").unwrap();
        let mut app = App::new(&d.0, Options::default(), false).unwrap();
        settle(&mut app);
        for (w, h) in [(1, 1), (5, 3), (20, 4), (40, 10), (300, 80)] {
            for v in [View::Folders, View::Files, View::Types] {
                app.view = v;
                app.refresh();
                assert!(!screen(&mut app, w, h).contains('\x1b'));
            }
            for m in [Mode::Help, Mode::Info, Mode::Confirm, Mode::Filter] {
                app.mode = m;
                screen(&mut app, w, h);
            }
            app.mode = Mode::Browse;
        }
    }

    #[test]
    fn taking_out_and_putting_back() {
        let (_d, mut app) = sample("tui-put");
        settle(&mut app);
        let whole = app.total;
        let take = |app: &App, i: usize| {
            let r = &app.rows[i];
            vec![Trashed { path: PathBuf::new(), key: r.key.clone(), id: r.id, sums: r.sums }]
        };
        // the folder whose hard link counted: its other name takes over
        let x = take(&app, 0);
        app.put(&x, true);
        app.refresh();
        assert_eq!((app.total.size, app.total.files), (505_010, 3));
        app.put(&x, false);
        app.refresh();
        assert_eq!(app.total, whole);
        let x = take(&app, 2);
        app.put(&x, true);
        app.refresh();
        assert_eq!(app.total.size, whole.size - 10);
        app.put(&x, false);
        app.refresh();
        assert_eq!(app.total, whole);
    }

    #[test]
    fn natural_order() {
        assert!(natural("file2", "File10").is_lt());
        assert!(natural("a", "a").is_eq());
    }
}
