//! lealand (the `ll` command): an eza-style listing you can walk around in, drawn inline under the prompt.
//! It prints where you ended up (and maybe a command) on stdout; the zsh `ll` function cds and runs it.

mod apps;
mod code;
mod config;
mod icons;
mod jump;
mod logo;
mod markdown;
mod opens;
mod pictures;
mod platform;
mod preview;
mod scan;
mod sysinfo;
mod web;

use crokey::{KeyCombination, key};
use ratatui::{
    Frame, Terminal, TerminalOptions, Viewport,
    backend::CrosstermBackend,
    crossterm::{
        cursor,
        event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
        execute,
        terminal::{self, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
    },
    layout::Rect,
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::Paragraph,
};
use scan::Entry;
use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Esc twice within this long quits.
const ESC_GAP: Duration = Duration::from_millis(400);

type Term = Terminal<CrosstermBackend<io::Stdout>>;

#[derive(Clone)]
enum Action {
    Quit,
    Help,
    Full,
    OpenWith,
    Mkdir(Option<String>),
    Trash,
    Exit(String),
    Spawn(String),
}

struct Chord {
    keys: String,
    act: Action,
}

/// Where the cursor goes once a folder has been read.
enum Select {
    Top,
    Name(String),
    Path(PathBuf),
    Index(usize),
    Keep(String, usize), // this name, or this row if it has gone
}

enum Mode {
    Browse,
    Help,
    Jump { q: String, at: Instant, sel: usize, hits: Vec<PathBuf> },
    Pick { file: PathBuf, mime: String, apps: Vec<apps::App>, handles: usize, used: Vec<(usize, usize)>, filter: String, sel: usize, current: Option<PathBuf>, more: bool },
    Name { text: String, then: Option<String> },
    Cmd { text: String, back: usize },
    Confirm(PathBuf),
    View { path: PathBuf, scroll: usize }, // reading a file, or looking at a picture, fullscreen
    Menu { items: Vec<Item>, sel: usize, at: (u16, u16) }, // right-click menu; `at` is from the view's top left
    Rename { from: PathBuf, text: String },
}

/// The viewer's zoom, pan and place in an animation, for the picture it's showing.
#[derive(Default)]
struct PicView {
    path: Option<PathBuf>,    // the picture the rest is for
    zoom: Option<f64>,        // screen pixels per picture pixel; None fits it to the screen
    center: (f64, f64),       // the point of the picture in the middle, 0 to 1 each way
    frame: usize,
    next: Option<Instant>,    // when the next frame is due
    paused: bool,
    drag: Option<(u16, u16, (f64, f64))>, // where a drag to pan started, and the middle then
}

/// Text being selected in the viewer, from where the press was to the cell under the pointer,
/// each as a row of the document and a column of it.
struct DocSel {
    anchor: (usize, u16),
    head: (usize, u16),
    held: bool,           // the button is still down
    moved: bool,          // it went anywhere: a press and release in one place is a click
    link: Option<String>, // the link pressed on, followed if it was only a click
    edge: i8,             // -1 or 1 while dragged above or below the text, which scrolls it
    edge_at: Instant,
}

/// A picture placed on screen: the id it was sent as, and where.
#[derive(Clone, PartialEq)]
struct Shown {
    id: u32,
    geo: pictures::Geo,
}

/// The viewer's footer buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ViewBtn {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    End,
    Prev,
    Next,
    ZoomIn,
    ZoomOut,
    Fit,
    Open,
    Back,
}

/// What the right-click menu offers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    View,
    Open,
    OpenWith,
    Rename,
    CopyPath,
    Trash,
}

impl Item {
    /// The key that picks it, and its name.
    fn label(self) -> (char, &'static str) {
        match self {
            Item::View => ('v', "view"),
            Item::Open => ('o', "open"),
            Item::OpenWith => ('w', "open with…"),
            Item::Rename => ('r', "rename"),
            Item::CopyPath => ('c', "copy path"),
            Item::Trash => ('t', "trash"),
        }
    }
}

/// How long a folder's total is trusted before it's added up again.
const SIZE_FRESH: Duration = Duration::from_secs(300);

struct App {
    dir: PathBuf,
    entries: Vec<Entry>,
    sel: usize,
    scroll: usize,
    rows: usize,
    back: Vec<PathBuf>,
    fwd: Vec<PathBuf>, // where back came from, for the mouse's forward button
    chords: Vec<Chord>,
    pending: String,
    pending_at: Instant,
    typed: String, // letters typed in a row, for cd'ing into a folder by typing its name
    esc_at: Option<Instant>,
    mode: Mode,
    full: bool,
    toggle_full: bool,
    git: HashMap<String, char>,
    git_rx: Option<mpsc::Receiver<(PathBuf, HashMap<String, char>)>>,
    lister: scan::Lister,
    reading: Option<(u64, Select)>, // a folder being read, and where the cursor goes when it's in
    read_err: Option<String>,       // why the folder you're in couldn't be read
    counts: HashMap<PathBuf, Option<usize>>, // items in each folder, None when it can't be read
    widths: Option<(usize, usize)>,
    previewer: preview::Previewer,
    previews: (u16, HashMap<PathBuf, Vec<Line<'static>>>, std::collections::VecDeque<PathBuf>), // made for this width, newest last
    preview_want: Option<(PathBuf, Instant, bool)>, // the file under the cursor, since when, and whether it's been asked for
    pictures: pictures::Store, // every picture shown, read in the background
    pic_sizes: HashMap<PathBuf, Option<(u32, u32)>>, // pictures' sizes in pixels, for laying out markdown
    pic_paths: HashMap<String, PathBuf>, // the file each of the markdown's picture links stands for, here or fetched
    web: web::Web, // pictures on the web, fetched for markdown
    relayout_at: Option<Instant>, // when a picture from the web came in, to lay the page out again
    view_keep: Option<(String, usize)>, // the heading above where you were, and how far under it
    pic_view: PicView,         // the viewer's zoom, pan and frame
    image_area: Rect,          // where the fullscreen preview pane draws a picture
    shown_image: Option<Shown>, // the picture placed for the viewer or the preview pane
    view_from_inline: bool, // the viewer took over from the inline view, so closing it goes back
    view_lines: Option<(PathBuf, u16, Vec<Line<'static>>)>, // the file being read, laid out this wide
    view_info: Vec<code::RowInfo>, // what each of those rows is: its line in the file, and where its text starts
    code_src: Option<(PathBuf, Vec<Line<'static>>, String)>, // a text file read for the viewer, and what it is
    code_rx: Option<mpsc::Receiver<(PathBuf, Option<Vec<Line<'static>>>)>>, // its colours, from bat
    view_hover_row: Option<usize>, // the row under the pointer
    view_sel: Option<DocSel>, // text selected with the mouse
    view_click: Option<(Instant, u16, u16, u8)>, // the last press, for double and triple clicks
    view_rows: usize,
    view_area: Rect, // where the viewer draws a picture
    view_links: Vec<markdown::Link>, // the links in the markdown being read, where they're drawn
    view_anchors: Vec<(String, usize)>, // its headings' anchors, and the line each is on
    view_back: Vec<(PathBuf, usize)>, // documents a link was followed from, and how far down they were
    view_goto: Option<String>, // an anchor to scroll to once the document is laid out
    view_hover: Option<usize>, // the link under the pointer, by id
    view_buttons: Vec<(u16, u16, ViewBtn)>, // the footer's buttons, from column to column
    view_foot: u16, // the row they're on
    view_btn_hover: Option<ViewBtn>,
    scrollbar: Option<(u16, u16, usize, usize)>, // column, top row, rows tall, lines in the document
    dragging: bool, // the scrollbar's thumb is held
    menu_area: Rect, // where the right-click menu was drawn, for the mouse
    doc_pics: Vec<(markdown::Placed, PathBuf)>, // the pictures in the markdown being read
    term_ids: HashMap<(PathBuf, usize, u32), u32>, // pictures the terminal holds (by frame and width read at), by the id they were sent as
    term_order: std::collections::VecDeque<PathBuf>, // newest last, so the oldest can be freed
    next_id: u32,
    doc_rect: Rect, // where the markdown's text is drawn
    shown_doc: Option<(PathBuf, usize, Rect, usize)>, // what the markdown's pictures were last placed for, and how many were in
    sizes: HashMap<PathBuf, (Option<(u64, u64)>, Instant)>, // folder totals (bytes and files, None for /proc and such) and when they were found
    walker: scan::Sizes,
    walking: HashSet<PathBuf>, // folders being added up
    msg: Option<(String, Instant)>,
    index: Arc<jump::Index>,
    tty_cmd: Option<Command>,
    tty_wait: bool,
    cfg: config::Config,
    sys: Option<Vec<Line<'static>>>, // this machine, for the ? screen
    sys_rx: Option<mpsc::Receiver<Vec<Line<'static>>>>, // while it's being found out
    help_scroll: usize,
    intro: Option<Instant>,
    cascade: Option<Instant>,
    outro: Option<Instant>,
    outro_skipped: bool,
    body_top: u16,
    head_at: Rect, // where the breadcrumbs were drawn, so they can be clicked
    hover: Option<usize>, // the breadcrumb under the pointer
    click_at: Option<Instant>,
    animate: bool,
    done: bool,
    answer: Option<String>,
}

fn main() {
    // stdout is the zsh function's cd target, so everything said here goes to stderr
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {}
        ["--disable-flag"] => {
            let _ = config::load();
            config::set_animations(false);
            eprintln!("lealand: no launch or quit animations from now on (ll --enable-flag brings them back)");
            return;
        }
        ["--flag"] => return show_flag(),
        ["fetch"] => return fetch(),
        ["--enable-flag"] => {
            let _ = config::load();
            config::set_animations(true);
            eprintln!("lealand: the animations are back");
            return;
        }
        _ => {
            eprintln!("ll takes no arguments, apart from fetch, --flag, --disable-flag and --enable-flag");
            std::process::exit(2);
        }
    }
    // stdout is the zsh function's $(...); keep it for the answer and point fd 1 at the terminal
    let answer_fd = unsafe { libc::dup(1) };
    if let Ok(tty) = fs::OpenOptions::new().read(true).write(true).open("/dev/tty") {
        unsafe { libc::dup2(tty.as_raw_fd(), 1) };
    }
    std::panic::set_hook(Box::new(|info| {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, cursor::Show);
        eprintln!("ll crashed: {info}");
    }));
    let dir = env::current_dir().unwrap_or_else(|_| jump::home());
    let mut app = App::new(dir);
    let result = terminal::enable_raw_mode().and_then(|_| execute!(io::stdout(), EnableMouseCapture)).and_then(|_| run(&mut app));
    let _ = execute!(io::stdout(), DisableMouseCapture);
    let _ = terminal::disable_raw_mode();
    let _ = execute!(io::stdout(), cursor::Show);
    if let Err(e) = result {
        eprintln!("ll: {e}");
        std::process::exit(1);
    }
    if let Some(answer) = app.answer {
        let _ = unsafe { File::from_raw_fd(answer_fd) }.write_all(answer.as_bytes());
    }
}

/// `ll fetch`: this machine, grouped and coloured, like fastfetch without the logo.
fn fetch() {
    use std::io::IsTerminal;
    let mut lines = sysinfo::lines(&sysinfo::all(true), true);
    if io::stdout().is_terminal() {
        let swatch: Vec<Span> = [pal::DIR, pal::LEAF, pal::LINK, pal::LILAC, pal::ROSE, pal::AMBER, pal::RED, pal::TEXT, pal::DIM]
            .into_iter()
            .map(|c| Span::styled("███", Style::new().fg(c)))
            .collect();
        lines.push(Line::default());
        lines.push(Line::from(swatch));
        print!("\n{}\n", sysinfo::ansi(&lines));
    } else {
        for l in &lines {
            println!("{}", l.spans.iter().map(|s| s.content.as_ref()).collect::<String>());
        }
    }
}

/// `ll --flag`: the wordmark, wiped in row by row, then back to the prompt. On stderr, because
/// stdout is where the zsh function looks for a folder to cd to.
fn show_flag() {
    let mut err = io::stderr().lock();
    let _ = writeln!(err);
    for row in logo::LOGO {
        let mut line = String::from("  ");
        for &(c, fg, bg) in row.iter() {
            if c == ' ' {
                line += "\x1b[0m ";
                continue;
            }
            line += &format!("\x1b[38;2;{};{};{}m", fg >> 16, (fg >> 8) & 255, fg & 255);
            line += &match bg {
                Some(b) => format!("\x1b[48;2;{};{};{}m", b >> 16, (b >> 8) & 255, b & 255),
                None => "\x1b[49m".into(),
            };
            line.push(c);
        }
        let _ = writeln!(err, "{line}\x1b[0m");
        let _ = err.flush();
        thread::sleep(Duration::from_millis(16));
    }
    let _ = writeln!(err, "\n  \x1b[38;2;158;211;138m\u{f06c} \x1b[3mlealand\x1b[0m \x1b[38;2;134;148;130m{}  ·  run it as ll\x1b[0m\n", env!("CARGO_PKG_VERSION"));
}

fn inline(h: u16) -> io::Result<Term> {
    Terminal::with_options(CrosstermBackend::new(io::stdout()), TerminalOptions { viewport: Viewport::Inline(h) })
}

/// Wipes the inline view (leaving the cursor where it started) or leaves the alternate screen.
fn erase(term: &mut Term, full: bool) -> io::Result<()> {
    if full {
        return execute!(io::stdout(), LeaveAlternateScreen);
    }
    let y = term.get_frame().area().y;
    execute!(io::stdout(), cursor::MoveTo(0, y), terminal::Clear(ClearType::FromCursorDown))
}

fn run(app: &mut App) -> io::Result<()> {
    let mut h = app.height();
    let mut term = inline(h)?;
    while !app.done || app.outro.is_some_and(|t| t.elapsed().as_millis() < OUTRO_END) {
        if app.toggle_full {
            app.toggle_full = false;
            app.drop_images()?;
            erase(&mut term, app.full)?;
            app.full = !app.full;
            term = if app.full {
                execute!(io::stdout(), EnterAlternateScreen)?;
                let mut t = Terminal::new(CrosstermBackend::new(io::stdout()))?;
                t.clear()?;
                t
            } else {
                h = app.height();
                inline(h)?
            };
        }
        if let Some(mut cmd) = app.tty_cmd.take() {
            app.drop_images()?;
            erase(&mut term, app.full)?;
            // it runs on the alternate screen, so its output goes away with it and the screen comes
            // back as it was, instead of leaving logs above the listing
            execute!(io::stdout(), EnterAlternateScreen, terminal::Clear(ClearType::All), cursor::MoveTo(0, 0))?;
            execute!(io::stdout(), DisableMouseCapture)?;
            terminal::disable_raw_mode()?;
            execute!(io::stdout(), cursor::Show)?;
            let tty = || File::options().write(true).open("/dev/tty").map_or(Stdio::inherit(), Stdio::from);
            let status = cmd.stdout(tty()).status();
            if let Err(e) = &status {
                app.flash(format!("couldn't run it: {e}"));
            }
            terminal::enable_raw_mode()?;
            app.refresh();
            if std::mem::take(&mut app.tty_wait)
                && let Ok(st) = status {
                    let code = st.code().map_or("a signal".to_string(), |c| c.to_string());
                    print!("\r\n\x1b[38;2;134;148;130m  exited with {code}  ·  any key goes back to lealand\x1b[0m");
                    io::stdout().flush()?;
                    while !matches!(event::read()?, Event::Key(k) if k.kind == KeyEventKind::Press) {}
                }
            execute!(io::stdout(), LeaveAlternateScreen, EnableMouseCapture)?;
            term = if app.full {
                execute!(io::stdout(), EnterAlternateScreen)?;
                Terminal::new(CrosstermBackend::new(io::stdout()))?
            } else {
                h = app.height();
                inline(h)?
            };
        }
        if !app.full && app.height() != h {
            erase(&mut term, false)?;
            h = app.height();
            term = inline(h)?;
        }
        term.draw(|f| app.draw(f))?;
        app.place_image()?;
        app.place_doc_images()?;
        // animations want every frame; things finishing in the background can wait a little
        let wait = match (app.busy(), app.only_waiting()) {
            (true, false) => Duration::from_millis(30),
            (true, true) => Duration::from_millis(80),
            _ => Duration::from_secs(1),
        };
        if event::poll(wait)? {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    if app.outro.is_some() {
                        app.outro = None; // a key skips the goodbye
                    } else {
                        app.key(k);
                    }
                }
                Event::Mouse(m) if app.outro.is_none() => app.mouse(m),
                _ => {}
            }
        }
        app.tick();
        if app.done && app.outro.is_none() && app.animate && !app.outro_skipped {
            app.outro = Some(Instant::now());
            app.outro_skipped = true; // only once
        }
    }
    app.drop_images()?;
    erase(&mut term, app.full)?;
    // push everything above into scrollback, so the shell's next prompt starts at the top
    let y = cursor::position().map_or(0, |p| p.1);
    let rows = terminal::size().map_or(0, |s| s.1);
    if y > 0 && rows > 0 {
        execute!(io::stdout(), cursor::MoveTo(0, rows - 1))?;
        io::stdout().write_all("\n".repeat(y as usize).as_bytes())?;
        execute!(io::stdout(), cursor::MoveTo(0, 0))?;
    }
    Ok(())
}

impl App {
    fn new(dir: PathBuf) -> Self {
        let (cfg, cfg_err) = config::load();
        let (chords, err) = load_chords();
        let err = cfg_err.or(err);
        let mut app = App {
            entries: Vec::new(),
            dir: dir.clone(),
            sel: 0,
            scroll: 0,
            rows: 10,
            back: Vec::new(),
            fwd: Vec::new(),
            chords,
            pending: String::new(),
            pending_at: Instant::now(),
            typed: String::new(),
            esc_at: None,
            mode: Mode::Browse,
            full: false,
            toggle_full: false,
            git: HashMap::new(),
            git_rx: None,
            lister: scan::Lister::new(),
            reading: None,
            read_err: None,
            counts: HashMap::new(),
            widths: None,
            previewer: preview::Previewer::new(),
            previews: (0, HashMap::new(), Default::default()),
            preview_want: None,
            pictures: pictures::Store::new(),
            pic_sizes: HashMap::new(),
            pic_paths: HashMap::new(),
            web: web::Web::new(),
            relayout_at: None,
            view_keep: None,
            pic_view: PicView::default(),
            image_area: Rect::default(),
            shown_image: None,
            view_from_inline: false,
            view_lines: None,
            view_info: Vec::new(),
            code_src: None,
            code_rx: None,
            view_hover_row: None,
            view_sel: None,
            view_click: None,
            view_rows: 1,
            view_area: Rect::default(),
            view_links: Vec::new(),
            view_anchors: Vec::new(),
            view_back: Vec::new(),
            view_goto: None,
            view_hover: None,
            view_buttons: Vec::new(),
            view_foot: 0,
            view_btn_hover: None,
            scrollbar: None,
            dragging: false,
            menu_area: Rect::default(),
            doc_pics: Vec::new(),
            term_ids: HashMap::new(),
            term_order: Default::default(),
            next_id: 1,
            doc_rect: Rect::default(),
            shown_doc: None,
            sizes: HashMap::new(),
            walker: scan::Sizes::new(),
            walking: HashSet::new(),
            msg: err.map(|e| (e, Instant::now())),
            index: jump::start(cfg.skip.clone()),
            tty_cmd: None,
            tty_wait: false,
            cfg,
            sys: None,
            sys_rx: None,
            help_scroll: 0,
            intro: None,
            cascade: None,
            outro: None,
            outro_skipped: false,
            body_top: 0,
            head_at: Rect::default(),
            hover: None,
            click_at: None,
            animate: true,
            done: false,
            answer: None,
        };
        app.animate = app.cfg.animations;
        app.load(dir.clone(), Select::Top);
        app.git_rx = Some(git_status(dir));
        let (cols, rows) = terminal::size().unwrap_or((0, 0));
        if app.animate && cols as usize >= logo::LOGO.iter().map(|r| r.len()).max().unwrap_or(0) + 2 && rows >= app.intro_height() + 2 {
            app.intro = Some(Instant::now());
        }
        app
    }

    fn intro_height(&self) -> u16 {
        (LOG_LINES + 1 + logo::LOGO.len()) as u16
    }

    fn max_height(&self) -> u16 {
        let rows = terminal::size().map_or(24, |s| s.1);
        (rows * self.cfg.max_height / 100).max(10).min(rows)
    }

    fn height(&self) -> u16 {
        if self.intro.is_some() {
            return self.intro_height();
        }
        let want = match &self.mode {
            Mode::Browse | Mode::Name { .. } | Mode::Rename { .. } | Mode::Confirm(_) | Mode::Cmd { .. } => self.entries.len().max(1),
            // only as much taller as the menu needs, so the listing doesn't jump about
            Mode::Menu { items, .. } => self.entries.len().max((items.len() + 2).saturating_sub(CHROME as usize)),
            Mode::Help | Mode::View { .. } => 999, // as tall as the terminal
            Mode::Jump { .. } => self.entries.len().max(8),
            Mode::Pick { apps, handles, used, filter, more, .. } => pick_rows(apps, *handles, used, filter, *more).len().clamp(3, 16),
        };
        let cap = if matches!(self.mode, Mode::Help | Mode::View { .. }) { terminal::size().map_or(24, |s| s.1) } else { self.max_height() };
        (want as u16 + CHROME).min(cap)
    }

    fn busy(&self) -> bool {
        self.intro.is_some()
            || self.outro.is_some()
            || self.cascade.is_some()
            || !self.pending.is_empty()
            || self.esc_at.is_some()
            || self.msg.is_some()
            || self.git_rx.is_some()
            || self.reading.is_some()
            || self.sys_rx.is_some()
            || self.code_rx.is_some()
            || self.pictures.busy()
            || self.web.busy()
            || self.relayout_at.is_some()
            || self.view_sel.as_ref().is_some_and(|s| s.held && s.edge != 0)
            || self.animating()
            || !self.walking.is_empty()
            || self.preview_want.as_ref().is_some_and(|w| self.full && !self.previews.1.contains_key(&w.0))
            || matches!(self.mode, Mode::Jump { .. })
    }

    /// Only waiting on something in the background, so the screen needn't be drawn as often.
    fn only_waiting(&self) -> bool {
        self.intro.is_none() && self.outro.is_none() && self.cascade.is_none() && self.pending.is_empty() && self.esc_at.is_none() && !matches!(self.mode, Mode::Jump { .. }) && !self.animating()
    }

    /// A folder's total size and file count, added up in the background; None until known.
    /// A total older than a few minutes still shows while it's added up again.
    fn folder_size(&mut self, path: &Path) -> Option<(u64, u64)> {
        let (known, fresh) = match self.sizes.get(path) {
            Some((t, at)) => (*t, at.elapsed() < SIZE_FRESH),
            None => (None, false),
        };
        // a walk of the folder it's in brings its total too
        let covered = path.parent().is_some_and(|p| self.walking.contains(p));
        if !fresh && !covered && self.walking.insert(path.to_path_buf()) {
            self.walker.walk(path);
        }
        known
    }

    /// Takes in what the walks found.
    fn pump_sizes(&mut self) {
        while let Ok(m) = self.walker.rx.try_recv() {
            match m {
                scan::Size::Count(p, n) => {
                    self.counts.insert(p, n);
                }
                scan::Size::Total(p, t) => {
                    self.walking.remove(&p);
                    self.sizes.insert(p, (t, Instant::now()));
                }
            }
        }
    }

    /// Forgets what's known about a path and everything above it, after it changed.
    fn forget_size(&mut self, path: &Path) {
        for p in path.ancestors() {
            self.sizes.remove(p);
            self.counts.remove(p);
        }
    }

    /// Puts the picture in the viewer (zoomed, panned and on its current frame), or the
    /// selected one over the preview pane, or takes the old one away. Each picture is sent to the
    /// terminal once; after that, showing it again, zooming or moving to the next frame is only
    /// a new placement.
    fn place_image(&mut self) -> io::Result<()> {
        if !preview::can_draw_images() {
            return Ok(());
        }
        let target = match &self.mode {
            Mode::View { path, .. } if preview::is_image(path) => Some((path.clone(), self.view_area, true)),
            Mode::View { .. } => None,
            _ if self.full => self.selected().filter(|e| !e.dir && preview::is_image(&e.path)).map(|e| (e.path.clone(), self.image_area, false)),
            _ => None,
        };
        let cell = cell_px();
        let want = target.and_then(|(path, area, viewer)| {
            let boxed = self.pic_box(&path, area, viewer);
            let pic = self.pictures.want(&path, boxed, true)?;
            let mine = viewer && self.pic_view.path.as_ref() == Some(&path);
            let frame = if mine { self.pic_view.frame.min(pic.frames.len() - 1) } else { 0 };
            let (zoom, center) = if mine { (self.pic_view.zoom, self.pic_view.center) } else { (None, (0.5, 0.5)) };
            // the viewer fills its area and centres the picture; the preview pane shows it at
            // its own size at most, top left under the title
            let geo = pictures::geometry(area, cell, pic.full, (pic.w, pic.h), zoom, center, viewer, viewer);
            Some((path, frame, pic, geo))
        });
        let mut out = String::new();
        let shown = match want {
            Some((path, frame, pic, geo)) => {
                let id = self.term_id(&path, frame, pic.w, &pic.frames[frame].0, &mut out);
                let now = Some(Shown { id, geo });
                if now == self.shown_image && out.is_empty() {
                    return Ok(());
                }
                out += &format!("\x1b[{};{}H", geo.y + 1, geo.x + 1);
                out += &preview::kitty_place(id, 1, geo.cols, geo.rows, geo.crop);
                now
            }
            None if self.shown_image.is_none() => return Ok(()),
            None => None,
        };
        // the old one goes after the new one is up, so there's no gap between frames; a picture
        // placed again under the same id has already replaced itself
        if let Some(old) = &self.shown_image
            && shown.as_ref().is_none_or(|s| s.id != old.id)
        {
            out += &preview::kitty_unplace(old.id, 1);
        }
        let mut stdout = io::stdout();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()?;
        self.shown_image = shown;
        Ok(())
    }

    /// The most pixels a picture needs to be read at for this area: as big as the area, or as
    /// big as a zoom in the viewer shows it (up to 8192 a side).
    fn pic_box(&self, path: &Path, area: Rect, viewer: bool) -> (u32, u32) {
        let (cw, ch) = cell_px();
        let fit = ((area.width as f64 * cw) as u32, (area.height as f64 * ch) as u32);
        let zoomed = viewer && self.pic_view.path.as_deref() == Some(path);
        match (self.pic_view.zoom.filter(|_| zoomed), self.pictures.get(path)) {
            (Some(s), Some(p)) => {
                let need = |own: u32| ((own as f64 * s) as u32).min(own).min(8192);
                (need(p.full.0).max(fit.0.min(p.full.0)), need(p.full.1).max(fit.1.min(p.full.1)))
            }
            _ => fit,
        }
    }

    /// The id a picture's frame was sent to the terminal as, sending it first if it hasn't been.
    /// The terminal keeps the newest 24 pictures; older ones are freed.
    fn term_id(&mut self, path: &Path, frame: usize, w: u32, png: &[u8], out: &mut String) -> u32 {
        let key = (path.to_path_buf(), frame, w);
        if let Some(id) = self.term_ids.get(&key) {
            return *id;
        }
        // the same picture read at another size isn't needed any more
        let stale: Vec<_> = self.term_ids.keys().filter(|k| k.0 == path && k.1 == frame).cloned().collect();
        for k in stale {
            if let Some(id) = self.term_ids.remove(&k) {
                *out += &preview::kitty_free(id);
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        *out += &preview::kitty_send(id, png);
        self.term_ids.insert(key, id);
        self.term_order.retain(|p| p != path);
        self.term_order.push_back(path.to_path_buf());
        while self.term_order.len() > 24 {
            let Some(old) = self.term_order.pop_front() else { break };
            let gone: Vec<_> = self.term_ids.keys().filter(|k| k.0 == old).cloned().collect();
            for k in gone {
                if let Some(id) = self.term_ids.remove(&k) {
                    *out += &preview::kitty_free(id);
                }
            }
        }
        id
    }

    /// Frees every picture this program sent, before the screen they're on goes away.
    fn drop_images(&mut self) -> io::Result<()> {
        if !self.term_ids.is_empty() {
            let mut out = io::stdout();
            out.write_all(preview::CLEAR.as_bytes())?;
            out.flush()?;
        }
        self.term_ids.clear();
        self.term_order.clear();
        self.shown_image = None;
        self.shown_doc = None;
        Ok(())
    }

    /// Puts the markdown's pictures where their room is on screen, cropped where the page's
    /// edge cuts them. Each is placed again on a scroll, and when one that was being read comes in.
    fn place_doc_images(&mut self) -> io::Result<()> {
        let cell = cell_px();
        let want = match &self.mode {
            Mode::View { path, scroll } if !self.doc_pics.is_empty() && preview::can_draw_images() => {
                // the ones on screen are asked for; how many are in says when to place them again
                let (scroll, r) = (*scroll, self.doc_rect);
                let mut ready = 0;
                for i in 0..self.doc_pics.len() {
                    let (pl, p) = (self.doc_pics[i].0.clone(), self.doc_pics[i].1.clone());
                    if visible(pl.line, pl.rows, scroll, r.height as usize).is_some() {
                        let boxed = ((pl.cols as f64 * cell.0) as u32, (pl.rows as f64 * cell.1) as u32);
                        ready += usize::from(self.pictures.want(&p, boxed, true).is_some());
                    }
                }
                Some((path.clone(), scroll, r, ready))
            }
            _ => None,
        };
        if want == self.shown_doc {
            return Ok(());
        }
        let mut out = String::new();
        if self.shown_doc.is_some() {
            out += preview::UNPLACE;
        }
        if let Some((_, scroll, r, _)) = &want {
            for i in 0..self.doc_pics.len() {
                let (pl, path) = (self.doc_pics[i].0.clone(), self.doc_pics[i].1.clone());
                let Some((top, rows, at)) = visible(pl.line, pl.rows, *scroll, r.height as usize) else { continue };
                let Some(pic) = self.pictures.get(&path) else { continue };
                let id = self.term_id(&path, 0, pic.w, &pic.frames[0].0, &mut out);
                // the rows of pixels that show
                let per = pic.h as f64 / pl.rows as f64;
                let (y0, y1) = ((top as f64 * per).round() as u32, (((top + rows) as f64 * per).round() as u32).min(pic.h));
                out += &format!("\x1b[{};{}H", r.y as usize + at + 1, r.x + pl.col + 1);
                out += &preview::kitty_place(id, 2 + i as u32, pl.cols, rows, Some((0, y0, pic.w, y1.saturating_sub(y0).max(1))));
            }
        }
        let mut stdout = io::stdout();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()?;
        self.shown_doc = want;
        Ok(())
    }

    /// Markdown laid out `width` wide with room for its pictures, and where they go. Their sizes
    /// come from the files' headers; the pictures themselves are read later, in the background.
    fn markdown_with_pictures(&mut self, path: &Path, width: u16) -> markdown::Page {
        let text = fs::read(path).map(|b| String::from_utf8_lossy(&b[..b.len().min(VIEW_MAX as usize)]).into_owned()).unwrap_or_default();
        let base = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let (cw, ch) = cell_px();
        let draw = preview::can_draw_images();
        let from_web = self.cfg.web_pictures;
        let (sizes, web, found) = (&mut self.pic_sizes, &mut self.web, &mut self.pic_paths);
        found.clear();
        let mut size = |url: &str, avail: usize, wide: Option<u32>| {
            if !draw {
                return None;
            }
            // a picture on the web shows once its copy is here; until then, its alt text
            let p = match web::is_web(url) {
                true if !from_web => return None, // web_pictures = false: nothing is fetched
                true => web.get(url)?,
                false => picture_path(url, &base)?,
            };
            let (w, h) = (*sizes.entry(p.clone()).or_insert_with(|| pictures::size(&p)))?;
            found.insert(url.to_string(), p);
            // <img width=…> asks for a width in CSS pixels, taken here as screen pixels
            let (w, h) = match wide {
                Some(ww) if ww > 0 => (ww, (h as u64 * ww as u64 / w.max(1) as u64).max(1) as u32),
                _ => (w, h),
            };
            Some(fit_cells(w, h, avail, cw, ch, PICTURE_ROWS))
        };
        markdown::render_with_images(&text, width as usize, &mut size)
    }

    fn flash(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now()));
    }

    fn tick(&mut self) {
        if self.intro.is_some_and(|t| t.elapsed().as_millis() > INTRO_END) {
            self.intro = None;
            self.cascade = Some(Instant::now());
        }
        if self.cascade.is_some_and(|t| t.elapsed().as_millis() > ROW_STEP * self.rows as u128 + 50) {
            self.cascade = None;
        }
        self.expire();
        if self.esc_at.is_some_and(|t| t.elapsed() > ESC_GAP) {
            self.esc_at = None;
        }
        if self.msg.as_ref().is_some_and(|m| m.1.elapsed() > Duration::from_secs(3)) {
            self.msg = None;
        }
        self.pump_sizes();
        self.pump_listing();
        self.pump_previews();
        self.pictures.pump();
        self.animate();
        self.pump_web();
        self.sel_edge();
        if let Some(rx) = &self.git_rx {
            match rx.try_recv() {
                Ok((dir, map)) if dir == self.dir => {
                    self.git = map;
                    self.git_rx = None;
                }
                Ok(_) | Err(mpsc::TryRecvError::Disconnected) => self.git_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Mode::Jump { q, at, hits, .. } = &mut self.mode {
            // 2 s to get going, then 500 ms between letters; running out cancels
            let limit = if q.chars().count() <= 1 { 2000 } else { 500 };
            if at.elapsed() > Duration::from_millis(limit) {
                // a folder's whole name, typed out, goes there; anything else just closes
                let to = exact(q, hits).map(|(p, _)| p);
                self.mode = Mode::Browse;
                if let Some(p) = to {
                    self.go(p, None, true);
                }
            } else if hits.is_empty() && self.index.ready.load(std::sync::atomic::Ordering::Relaxed) {
                let q = q.clone();
                self.search(&q); // the index finished loading after the last letter
            }
        }
    }

    fn selected(&self) -> Option<&Entry> {
        self.entries.get(self.sel)
    }

    /// Reads the folder again (after a command may have changed it), keeping the cursor's file.
    /// What it held may have changed size too.
    fn refresh(&mut self) {
        let dir = self.dir.clone();
        self.sizes.retain(|p, _| !p.starts_with(&dir));
        self.counts.retain(|p, _| !p.starts_with(&dir));
        self.forget_size(&dir);
        self.previews.1.clear();
        self.pictures.clear();
        self.pic_sizes.clear();
        self.reload(self.selected().map_or(Select::Top, |e| Select::Keep(e.name.clone(), self.sel)));
    }

    /// Reads the folder you're in again, keeping its rows on screen until the new ones are in.
    fn reload(&mut self, select: Select) {
        let dir = self.dir.clone();
        self.load(dir, select);
        self.git_rx = Some(git_status(self.dir.clone()));
    }

    /// Goes into a folder, with the cursor on `select` (a name in it) or the top.
    fn go(&mut self, dir: PathBuf, select: Option<String>, remember: bool) {
        self.go_to(dir, select.map_or(Select::Top, Select::Name), remember);
    }

    /// Goes into a folder. It's read on the lister's thread: a quick one is in before the next
    /// frame, and a slow one shows `reading…` while keys still work.
    fn go_to(&mut self, dir: PathBuf, select: Select, remember: bool) {
        if dir == self.dir {
            return self.reload(select);
        }
        let id = self.lister.ask(&dir, self.cfg.hidden);
        let quick = self.lister.answer(id, Duration::from_millis(40));
        if let Some(Err(e)) = quick.as_ref().map(|l| &l.entries) {
            return self.flash(format!("can't open {}: {}", tilde(&dir), e.kind()));
        }
        if remember {
            self.back.push(self.dir.clone());
            self.fwd.clear(); // a new way forward forgets the old one, like a browser
        }
        self.dir = dir.clone();
        self.hover = None; // the crumbs moved under the pointer
        self.scroll = 0;
        self.git.clear();
        self.read_err = None;
        // walks of folders that don't show here any more stop; one of this folder (started from
        // the folder above) is kept, since it brings the totals of everything in here
        let here = self.dir.clone();
        let keep = |r: &Path| r == here || r.parent() == Some(here.as_path());
        self.walker.stop(keep);
        self.walking.retain(|r| keep(r));
        self.git_rx = Some(git_status(dir.clone()));
        jump::record(&dir);
        match quick {
            Some(l) => self.land(l.entries.unwrap_or_default(), select),
            None => {
                self.entries.clear();
                self.sel = 0;
                self.widths = None;
                self.reading = Some((id, select));
            }
        }
    }

    /// Asks for this folder's entries and takes them if they come quickly, or else when they do.
    fn load(&mut self, dir: PathBuf, select: Select) {
        let id = self.lister.ask(&dir, self.cfg.hidden);
        match self.lister.answer(id, Duration::from_millis(40)) {
            Some(l) => match l.entries {
                Ok(v) => self.land(v, select),
                Err(e) => self.read_err = Some(e.kind().to_string()),
            },
            None => self.reading = Some((id, select)),
        }
    }

    /// The folder's entries are in: show them, with the cursor where it was asked to go.
    fn land(&mut self, entries: Vec<Entry>, select: Select) {
        let last = entries.len().saturating_sub(1);
        self.sel = match select {
            Select::Top => 0,
            Select::Name(n) => entries.iter().position(|e| e.name == n).unwrap_or(0),
            Select::Path(p) => entries.iter().position(|e| e.path == p).unwrap_or(0),
            Select::Index(i) => i.min(last),
            Select::Keep(n, i) => entries.iter().position(|e| e.name == n).unwrap_or(i.min(last)),
        };
        self.entries = entries;
        self.reading = None;
        self.read_err = None;
        self.widths = None;
    }

    /// A folder that took a while to read has come in.
    fn pump_listing(&mut self) {
        let Some((id, _)) = &self.reading else { return };
        let Some(l) = self.lister.answer(*id, Duration::ZERO) else { return };
        let select = self.reading.take().map_or(Select::Top, |r| r.1);
        if l.dir != self.dir {
            return;
        }
        match l.entries {
            Ok(v) => self.land(v, select),
            Err(e) => self.read_err = Some(e.kind().to_string()),
        }
    }

    /// The fullscreen preview pane's contents that have been made since the last frame.
    fn pump_previews(&mut self) {
        while let Ok(m) = self.previewer.rx.try_recv() {
            if m.width != self.previews.0 {
                continue;
            }
            // the newest 32 are kept
            let (_, cache, order) = &mut self.previews;
            cache.insert(m.path.clone(), m.lines);
            order.retain(|p| *p != m.path);
            order.push_back(m.path);
            while order.len() > 32 {
                if let Some(old) = order.pop_front() {
                    cache.remove(&old);
                }
            }
        }
    }

    /// Back to where you were (backspace, or the mouse's back button). The cursor lands on the
    /// folder you came out of when it is in there. Folders deleted since are skipped.
    fn go_back(&mut self) {
        let Some(prev) = pop_live(&mut self.back, &self.dir) else { return };
        let here = self.dir.clone();
        self.go_to(prev, Select::Path(here.clone()), false);
        if self.dir != here {
            self.fwd.push(here);
        }
    }

    /// Undoes a go_back (the mouse's forward button).
    fn go_forward(&mut self) {
        let Some(next) = pop_live(&mut self.fwd, &self.dir) else { return };
        let here = self.dir.clone();
        self.go_to(next, Select::Path(here.clone()), false);
        if self.dir != here {
            self.back.push(here);
        }
    }

    fn step(&mut self, by: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.sel = (self.sel as isize + by).clamp(0, last.max(0)) as usize;
    }

    fn key(&mut self, k: KeyEvent) {
        // any key skips the launch animation, and still does what it does
        self.intro = None;
        self.cascade = None;
        let combo = KeyCombination::from(k);
        if combo == key!(ctrl - c) {
            // in the viewer with text selected, it copies, the way it does everywhere else
            if matches!(self.mode, Mode::View { .. }) && self.view_sel.is_some() {
                return self.copy_selection();
            }
            self.done = true;
            return;
        }
        let ch = match k.code {
            KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => Some(c),
            _ => None,
        };
        match &mut self.mode {
            Mode::View { path, .. } => {
                let (pic, p, page) = (preview::is_image(path), path.clone(), self.view_rows.saturating_sub(1).max(1) as isize);
                let zoomed = pic && self.pic_view.zoom.is_some();
                let animated = pic && self.pictures.get(&p).is_some_and(|x| x.frames.len() > 1);
                match (ch, combo) {
                    (Some('q'), _) => self.close_view(),
                    // zoomed in, the arrows (and hjkl) move around the picture instead
                    (Some('h'), _) | (_, key!(left)) if zoomed => self.pan(-1.0, 0.0),
                    (Some('l'), _) | (_, key!(right)) if zoomed => self.pan(1.0, 0.0),
                    (Some('k'), _) | (_, key!(up)) if zoomed => self.pan(0.0, -1.0),
                    (Some('j'), _) | (_, key!(down)) if zoomed => self.pan(0.0, 1.0),
                    (Some('+' | '='), _) if pic => self.zoom_by(1.25),
                    (Some('-'), _) if pic => self.zoom_by(0.8),
                    (Some('0'), _) if pic => self.pic_view.zoom = None,
                    (Some('1'), _) if pic => self.zoom_to(1.0),
                    (Some(' '), _) if animated => {
                        self.pic_view.paused = !self.pic_view.paused;
                        self.pic_view.next = None;
                    }
                    (_, key!(esc)) if self.view_sel.is_some() => self.view_sel = None,
                    (Some('y'), _) if self.view_sel.is_some() => self.copy_selection(),
                    (_, key!(esc) | key!(left) | key!(backspace)) => self.view_back(),
                    (Some('o'), _) => {
                        self.close_view();
                        self.open(p, false);
                    }
                    (Some('n'), _) | (_, key!(right)) if pic => self.view_step(true),
                    (Some('p'), _) if pic => self.view_step(false),
                    (_, key!(down)) => self.view_scroll(1),
                    (_, key!(up)) => self.view_scroll(-1),
                    (Some(' '), _) | (_, key!(pagedown)) => self.view_scroll(page),
                    (_, key!(pageup)) => self.view_scroll(-page),
                    (Some('g'), _) | (_, key!(home)) => self.view_scroll(isize::MIN),
                    (Some('G'), _) | (_, key!(end)) => self.view_scroll(isize::MAX),
                    (_, key!(ctrl - d)) => self.view_scroll(page / 2),
                    (_, key!(ctrl - u)) => self.view_scroll(-page / 2),
                    _ => {}
                }
            }
            Mode::Help => match combo {
                key!(down) => self.help_scroll += 1,
                key!(up) => self.help_scroll = self.help_scroll.saturating_sub(1),
                key!(pagedown) => self.help_scroll += 10,
                key!(pageup) => self.help_scroll = self.help_scroll.saturating_sub(10),
                _ => {
                    self.help_scroll = 0;
                    self.mode = Mode::Browse;
                }
            },
            Mode::Confirm(path) => {
                let p = path.clone();
                self.mode = Mode::Browse;
                if ch == Some('y') {
                    self.trash(p);
                }
            }
            Mode::Cmd { text, back } => match (ch, combo) {
                (Some(c), _) => {
                    text.push(c);
                    *back = 0;
                }
                (_, key!(backspace)) => {
                    if text.pop().is_none() {
                        self.mode = Mode::Browse;
                    }
                }
                (_, key!(tab) | key!(right)) => {
                    if let Some(more) = complete(&self.dir, text) {
                        text.push_str(&more);
                    }
                }
                (_, key!(up) | key!(down)) => {
                    let hist = history();
                    *back = if combo == key!(up) { (*back + 1).min(hist.len()) } else { back.saturating_sub(1) };
                    *text = if *back == 0 { String::new() } else { hist[hist.len() - *back].clone() };
                }
                (_, key!(enter)) => {
                    let line = text.trim().to_string();
                    self.mode = Mode::Browse;
                    self.command(&line);
                }
                (_, key!(esc)) => self.mode = Mode::Browse,
                _ => {}
            },
            Mode::Menu { items, sel, .. } => {
                let n = items.len();
                match (ch, combo) {
                    (_, key!(up)) => *sel = (*sel + n - 1) % n,
                    (_, key!(down)) => *sel = (*sel + 1) % n,
                    (_, key!(enter) | key!(right)) => {
                        let it = items[*sel];
                        self.menu_run(it);
                    }
                    (Some(c), _) => {
                        if let Some(it) = items.iter().copied().find(|it| it.label().0 == c) {
                            self.menu_run(it);
                        }
                    }
                    (_, key!(esc) | key!(left)) => self.mode = Mode::Browse,
                    _ => {}
                }
            }
            Mode::Rename { from, text } => match (ch, combo) {
                (Some(c), _) => text.push(c),
                (_, key!(backspace)) => {
                    text.pop();
                }
                (_, key!(enter)) => {
                    let (from, to) = (from.clone(), text.trim().to_string());
                    self.mode = Mode::Browse;
                    self.rename(&from, &to);
                }
                (_, key!(esc)) => self.mode = Mode::Browse,
                _ => {}
            },
            Mode::Name { text, then } => match (ch, combo) {
                (Some(c), _) => text.push(c),
                (_, key!(backspace)) => {
                    text.pop();
                }
                (_, key!(enter)) => {
                    let (name, then) = (text.trim().to_string(), then.clone());
                    self.mode = Mode::Browse;
                    self.mkdir(&name, then);
                }
                (_, key!(esc)) => self.mode = Mode::Browse,
                _ => {}
            },
            Mode::Jump { q, at, sel, hits } => {
                *at = Instant::now();
                match (ch, combo) {
                    (Some(c), _) => {
                        q.push(c);
                        let q = q.clone();
                        self.search(&q);
                        // the whole name of a folder, and no longer one starting with it: go now
                        if let Mode::Jump { q, hits, .. } = &self.mode
                            && let Some((p, true)) = exact(q, hits)
                        {
                            self.mode = Mode::Browse;
                            self.go(p, None, true);
                        }
                    }
                    (_, key!(backspace)) => {
                        q.pop();
                        let q = q.clone();
                        self.search(&q);
                    }
                    (_, key!(up)) => *sel = sel.saturating_sub(1),
                    (_, key!(down)) => *sel = (*sel + 1).min(hits.len().saturating_sub(1)),
                    (_, key!(tab) | key!(enter) | key!(right)) => {
                        if let Some(p) = hits.get(*sel).cloned() {
                            self.mode = Mode::Browse;
                            self.go(p, None, true);
                        }
                    }
                    _ => self.mode = Mode::Browse,
                }
            }
            Mode::Pick { file, mime, apps, handles, used, filter, sel, more, current } => {
                let rows = pick_rows(apps, *handles, used, filter, *more);
                let step = |from: usize, down: bool| {
                    let mut i = from;
                    loop {
                        i = if down { i + 1 } else { i.wrapping_sub(1) };
                        match rows.get(i) {
                            Some(PickRow::Heading(_)) => continue,
                            Some(_) => return i,
                            None => return from,
                        }
                    }
                };
                match (ch, combo) {
                    (Some(c), _) => {
                        filter.push(c);
                        *sel = first_choice(&pick_rows(apps, *handles, used, filter, *more));
                    }
                    (_, key!(backspace)) => {
                        filter.pop();
                        *sel = first_choice(&pick_rows(apps, *handles, used, filter, *more));
                    }
                    (_, key!(up)) => *sel = step(*sel, false),
                    (_, key!(down)) => *sel = step(*sel, true),
                    (_, key!(enter) | key!(right) | key!(tab)) => match rows.get(*sel) {
                        Some(PickRow::More(_)) => *more = true,
                        Some(&PickRow::App(i)) => {
                            let (a, f, m) = (apps[i].clone(), file.clone(), mime.clone());
                            let once = combo == key!(tab);
                            if !once {
                                config::set_opener(&m, &a.path);
                                self.cfg.openers.insert(m.clone(), a.path.clone());
                            }
                            self.mode = Mode::Browse;
                            self.launch(&a, &f, &m);
                            if once && self.msg.is_none() {
                                self.flash(format!("opened in {} just this once", a.name));
                            }
                        }
                        _ => {}
                    },
                    (_, key!(esc) | key!(left)) => self.mode = Mode::Browse,
                    (_, key!(delete)) => {
                        // forgets the app on this row for this kind of file: picked with Enter,
                        // and learned from using it
                        let Some(&PickRow::App(i)) = rows.get(*sel) else { return };
                        let (m, a) = (mime.clone(), apps[i].clone());
                        if current.as_ref() == Some(&a.path) {
                            config::forget_opener(&m);
                            self.cfg.openers.remove(&m);
                            *current = None;
                        }
                        opens::forget(&m, &a.path);
                        used.retain(|u| u.0 != i);
                        *sel = first_choice(&pick_rows(apps, *handles, used, filter, *more));
                        self.flash(format!("forgot {} for {m}", a.name));
                    }
                    _ => {}
                }
            }
            Mode::Browse => match (ch, combo) {
                (Some(':'), _) => {
                    self.pending.clear();
                    self.mode = Mode::Cmd { text: String::new(), back: 0 };
                }
                (Some('/'), _) => {
                    self.pending.clear();
                    self.mode = Mode::Jump { q: String::new(), at: Instant::now(), sel: 0, hits: Vec::new() };
                    self.search(""); // your most-visited folders, before you type anything
                }
                (Some(c), _) => self.feed(c),
                (_, key!(up)) => self.step(-1),
                (_, key!(down)) => self.step(1),
                (_, key!(ctrl - up)) => self.step(-5),
                (_, key!(ctrl - down)) => self.step(5),
                (_, key!(pageup)) => self.step(-(self.rows as isize)),
                (_, key!(pagedown)) => self.step(self.rows as isize),
                (_, key!(home)) => self.sel = 0,
                (_, key!(end)) => self.step(isize::MAX / 2),
                (_, key!(enter)) if !self.pending.is_empty() => {
                    if !self.fire_pending() {
                        self.pending.clear();
                    }
                }
                (_, key!(right) | key!(enter)) => self.enter(),
                (_, key!(left)) => {
                    // ~ is the top, unless you started somewhere outside it
                    let at_home = self.dir == jump::home();
                    if let Some(parent) = self.dir.parent().map(Path::to_path_buf).filter(|_| !at_home) {
                        let name = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
                        self.go(parent, name, true);
                    }
                }
                (_, key!(backspace)) => self.go_back(),
                (_, key!(esc)) => {
                    if !self.pending.is_empty() {
                        self.pending.clear();
                    } else if self.esc_at.take().is_some() {
                        self.done = true; // esc esc: leave without moving the shell
                    } else {
                        self.esc_at = Some(Instant::now());
                    }
                }
                _ => {}
            },
        }
    }

    /// What you typed after `:`. cd moves (by path, or by / jump when it isn't a path from here),
    /// q quits, and anything else runs in the shell here, with ll back after.
    fn command(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        remember_command(line);
        let (word, arg) = line.split_once(' ').map_or((line, ""), |(w, a)| (w, a.trim()));
        match word {
            "q" | "quit" | "exit" => self.act(Action::Quit),
            "cd" => {
                if arg.is_empty() || arg == "~" {
                    return self.go(jump::home(), None, true);
                }
                let path = match arg.strip_prefix("~/") {
                    Some(rest) => jump::home().join(rest),
                    None => self.dir.join(arg),
                };
                if let Some(p) = fs::canonicalize(&path).ok().filter(|p| p.is_dir()) {
                    let from = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
                    let select = if arg.trim_end_matches('/') == ".." { from } else { None };
                    return self.go(p, select, true);
                }
                let local: Vec<PathBuf> = self.entries.iter().filter(|e| e.dir).map(|e| e.path.clone()).collect();
                match self.index.search(arg.trim_end_matches('/'), &self.dir, &local).into_iter().next() {
                    Some(p) => self.go(p, None, true),
                    None => self.flash(format!("no folder called {arg}")),
                }
            }
            _ => {
                let mut c = Command::new("sh");
                c.arg("-c").arg(line).current_dir(&self.dir).env("PWD", &self.dir);
                self.tty_cmd = Some(c);
                self.tty_wait = true; // it runs on its own screen, so wait while its output is read
            }
        }
    }

    /// Opens the right-click menu for the selected row, `at` columns and rows from the view's
    /// top left.
    fn menu(&mut self, at: (u16, u16)) {
        let Some(e) = self.selected() else { return };
        let items = menu_items(e.dir, !e.dir && viewable(&e.path, e.size));
        self.pending.clear();
        self.mode = Mode::Menu { items, sel: 0, at };
    }

    fn menu_run(&mut self, it: Item) {
        self.mode = Mode::Browse;
        let Some(e) = self.selected() else { return };
        let (path, dir) = (e.path.clone(), e.dir);
        match it {
            Item::View => self.view(path),
            Item::Open if dir => self.go(path, None, true),
            Item::Open => self.open(path, false),
            Item::OpenWith => self.open(path, true),
            Item::Rename => {
                let text = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                self.mode = Mode::Rename { from: path, text };
            }
            Item::CopyPath => self.copy(&path),
            Item::Trash => self.mode = Mode::Confirm(path),
        }
    }

    /// Renames `from` to `to` in the same folder, with the cursor following it.
    fn rename(&mut self, from: &Path, to: &str) {
        let old = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if to.is_empty() || to == old {
            return;
        }
        if to.contains('/') || to == "." || to == ".." {
            return self.flash(format!("{to} isn't a name; rename only renames, it doesn't move"));
        }
        let dest = from.with_file_name(to);
        if fs::symlink_metadata(&dest).is_ok() {
            return self.flash(format!("there's already a {to} here"));
        }
        if let Err(e) = fs::rename(from, &dest) {
            return self.flash(format!("couldn't rename it: {}", e.kind()));
        }
        // its total carries over to the new name
        if let Some(t) = self.sizes.remove(from) {
            self.sizes.insert(dest.clone(), t);
        }
        if let Some(n) = self.counts.remove(from) {
            self.counts.insert(dest, n);
        }
        self.previews.1.remove(from);
        self.pictures.forget(from);
        self.reload(Select::Name(to.to_string()));
    }

    /// Puts the full path on the clipboard.
    fn copy(&mut self, path: &Path) {
        match platform::copy(path.as_os_str()) {
            Ok(()) => self.flash(format!("copied {}", tilde(path))),
            Err(e) => self.flash(format!("couldn't copy it: {e}")),
        }
    }

    /// Reads a file or shows a picture fullscreen. From the inline view it takes the whole
    /// terminal, and gives it back when it closes.
    fn view(&mut self, path: PathBuf) {
        if !self.full {
            self.toggle_full = true;
            self.view_from_inline = true;
        }
        self.view_lines = None;
        self.doc_pics.clear();
        self.view_back.clear();
        self.mode = Mode::View { path, scroll: 0 };
    }

    /// Back to the document a link was followed from, or out of the viewer if there's none.
    fn view_back(&mut self) {
        match self.view_back.pop() {
            Some((path, scroll)) => self.show_doc(path, scroll),
            None => self.close_view(),
        }
    }

    /// Switches the viewer to another file, laid out afresh.
    fn show_doc(&mut self, path: PathBuf, scroll: usize) {
        self.view_lines = None;
        self.doc_pics.clear();
        self.view_hover = None;
        self.mode = Mode::View { path, scroll };
    }

    /// Follows a link clicked in the markdown being read: #heading scrolls there, a file opens in
    /// the viewer (back comes back) or its app, a folder closes the viewer and goes in, and
    /// anything on the web goes to the browser.
    fn follow(&mut self, url: &str) {
        let Mode::View { path, scroll } = &self.mode else { return };
        let (here, scroll) = (path.clone(), *scroll);
        let url = url.trim();
        if let Some(anchor) = url.strip_prefix('#') {
            return self.goto_anchor(anchor);
        }
        if url.contains("://") && !url.starts_with("file://") || url.starts_with("mailto:") {
            let mut c = Command::new(platform::opener());
            c.arg(url);
            return match detach(c) {
                Ok(()) => self.flash(format!("opened {}", fit(url, 50).trim_end())),
                Err(e) => self.flash(format!("couldn't open the link: {e}")),
            };
        }
        let base = here.parent().unwrap_or(Path::new("/")).to_path_buf();
        let Some(target) = local_path(url, &base) else { return self.flash(format!("{} isn't there", fit(url, 50).trim_end())) };
        let anchor = url.split_once('#').map(|(_, a)| a.to_string()).filter(|a| !a.is_empty());
        if target == here {
            if let Some(a) = anchor {
                self.goto_anchor(&a);
            }
        } else if target.is_dir() {
            self.close_view();
            self.go(target, None, true);
        } else if viewable(&target, fs::metadata(&target).map_or(0, |m| m.len())) {
            self.view_back.push((here, scroll));
            self.show_doc(target, 0);
            self.view_goto = anchor;
        } else {
            self.open(target, false);
        }
    }

    /// Scrolls to a heading by its anchor (once the document is laid out, if it isn't yet).
    fn goto_anchor(&mut self, anchor: &str) {
        let line = self.view_anchors.iter().find(|(a, _)| a == anchor).map(|(_, l)| *l);
        match (line, &mut self.mode) {
            (Some(l), Mode::View { scroll, .. }) if self.view_lines.is_some() => *scroll = l,
            _ if self.view_lines.is_none() => self.view_goto = Some(anchor.to_string()),
            _ => self.flash(format!("no heading #{anchor} here")),
        }
    }

    fn view_button(&mut self, b: ViewBtn) {
        let page = self.view_rows.saturating_sub(1).max(1) as isize;
        let path = match &self.mode {
            Mode::View { path, .. } => path.clone(),
            _ => return,
        };
        match b {
            ViewBtn::Up => self.view_scroll(-1),
            ViewBtn::Down => self.view_scroll(1),
            ViewBtn::PageUp => self.view_scroll(-page),
            ViewBtn::PageDown => self.view_scroll(page),
            ViewBtn::Top => self.view_scroll(isize::MIN),
            ViewBtn::End => self.view_scroll(isize::MAX),
            ViewBtn::Prev => self.view_step(false),
            ViewBtn::Next => self.view_step(true),
            ViewBtn::ZoomIn => self.zoom_by(1.25),
            ViewBtn::ZoomOut => self.zoom_by(0.8),
            ViewBtn::Fit => self.pic_view.zoom = None,
            ViewBtn::Open => {
                self.close_view();
                self.open(path, false);
            }
            ViewBtn::Back => self.view_back(),
        }
    }

    /// Reads a text file for the code layout the first time it's shown, and starts bat colouring
    /// it on the side; takes the colours in once they're done.
    fn pump_code(&mut self, path: &Path) {
        if self.code_src.as_ref().is_none_or(|c| c.0 != path) {
            let src = code::read(path, VIEW_MAX as usize);
            self.code_src = Some((path.to_path_buf(), src.lines, src.status));
            let (tx, rx) = mpsc::channel();
            let p = path.to_path_buf();
            thread::spawn(move || {
                let coloured = code::colour(&p);
                let _ = tx.send((p, coloured));
            });
            self.code_rx = Some(rx);
        }
        let Some(Ok((p, coloured))) = self.code_rx.as_ref().map(|rx| rx.try_recv()) else { return };
        self.code_rx = None;
        if let (Some(lines), Some(c)) = (coloured, self.code_src.as_mut().filter(|c| c.0 == p)) {
            // bat drops a last empty line, and gives up on a file that isn't text; then keep plain
            if lines.len() + 1 >= c.1.len() {
                c.1 = lines;
                self.view_lines = None;
            }
        }
    }

    fn close_view(&mut self) {
        self.mode = Mode::Browse;
        self.view_sel = None;
        self.code_src = None;
        self.code_rx = None;
        self.view_info.clear();
        self.view_hover_row = None;
        self.view_lines = None;
        self.view_back.clear();
        self.view_goto = None;
        self.view_hover = None;
        self.view_links.clear();
        self.doc_rect = Rect::default();
        self.scrollbar = None;
        self.dragging = false;
        self.doc_pics.clear();
        self.pic_sizes.clear();
        self.pic_paths.clear();
        self.relayout_at = None;
        self.view_keep = None;
        self.pic_view = PicView::default();
        if std::mem::take(&mut self.view_from_inline) {
            self.toggle_full = true;
        }
    }

    /// Zooms the picture in the viewer by `f`, about the middle of the screen. Zooming out stops
    /// once it fits again.
    fn zoom_by(&mut self, f: f64) {
        let Mode::View { path, .. } = &self.mode else { return };
        let Some(pic) = self.pictures.get(path) else { return };
        let fit = pictures::fit_scale(self.view_area, cell_px(), pic.full, true);
        let now = self.pic_view.zoom.unwrap_or(fit);
        let next = (now * f).min(32.0);
        self.pic_view.zoom = if f < 1.0 && next <= fit * 1.01 { None } else { Some(next) };
        self.keep_in_view();
    }

    /// Zooms to `scale` screen pixels per picture pixel (1 shows it pixel for pixel).
    fn zoom_to(&mut self, scale: f64) {
        self.pic_view.zoom = Some(scale);
        self.keep_in_view();
    }

    /// Moves around a zoomed picture by a fifth of the screen, `dx` and `dy` being -1, 0 or 1.
    fn pan(&mut self, dx: f64, dy: f64) {
        let Mode::View { path, .. } = &self.mode else { return };
        let (Some(pic), Some(scale)) = (self.pictures.get(path), self.pic_view.zoom) else { return };
        let (cw, ch) = cell_px();
        let a = self.view_area;
        let step = |cells: u16, cell: f64, own: u32| a_fraction(cells as f64 * cell / scale / own.max(1) as f64);
        let (sx, sy) = (step(a.width, cw, pic.full.0), step(a.height, ch, pic.full.1));
        self.pic_view.center = (self.pic_view.center.0 + dx * sx, self.pic_view.center.1 + dy * sy);
        self.keep_in_view();
    }

    /// Moves a zoomed picture along with the pointer, from where the drag started.
    fn drag_picture(&mut self, col: u16, row: u16) {
        let Mode::View { path, .. } = &self.mode else { return };
        let (Some((c0, r0, start)), Some(scale), Some(pic)) = (self.pic_view.drag, self.pic_view.zoom, self.pictures.get(path)) else { return };
        let (cw, ch) = cell_px();
        let dx = (col as f64 - c0 as f64) * cw / scale / pic.full.0.max(1) as f64;
        let dy = (row as f64 - r0 as f64) * ch / scale / pic.full.1.max(1) as f64;
        self.pic_view.center = (start.0 - dx, start.1 - dy);
        self.keep_in_view();
    }

    /// Keeps a zoomed picture's middle where the picture still fills the screen.
    fn keep_in_view(&mut self) {
        let Mode::View { path, .. } = &self.mode else { return };
        let Some(pic) = self.pictures.get(path) else { return };
        let scale = self.pic_view.zoom.unwrap_or(1.0);
        self.pic_view.center = pictures::clamp_center(self.view_area, cell_px(), pic.full, scale, self.pic_view.center);
    }

    /// Pictures fetched from the web: once a few have come in (or a moment has passed), the page
    /// is laid out again with room for them, keeping your place.
    fn pump_web(&mut self) {
        let got = self.web.pump();
        if !got.is_empty() {
            for url in got {
                // a copy fetched again replaces the old one
                if let Some(p) = self.pic_paths.get(&url).cloned() {
                    self.pictures.forget(&p);
                    self.pic_sizes.remove(&p);
                }
            }
            self.relayout_at.get_or_insert_with(Instant::now);
        }
        if self.relayout_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(150)) {
            self.relayout_at = None;
            let Mode::View { scroll, .. } = &self.mode else { return };
            let scroll = *scroll;
            self.view_keep = self.view_anchors.iter().rev().find(|(_, l)| *l <= scroll).map(|(a, l)| (a.clone(), scroll - l));
            self.view_lines = None;
        }
    }

    /// Moves an animation on to its next frame when it's time.
    fn animate(&mut self) {
        let Mode::View { path, .. } = &self.mode else { return };
        if self.pic_view.paused || self.pic_view.path.as_ref() != Some(path) {
            return;
        }
        let Some(pic) = self.pictures.get(path).filter(|p| p.frames.len() > 1) else { return };
        let now = Instant::now();
        let delay = |i: usize| Duration::from_millis(pic.frames[i % pic.frames.len()].1.max(20) as u64);
        match self.pic_view.next {
            None => self.pic_view.next = Some(now + delay(self.pic_view.frame)),
            Some(t) if now >= t => {
                self.pic_view.frame = (self.pic_view.frame + 1) % pic.frames.len();
                // a slow terminal falls behind rather than racing to catch up
                self.pic_view.next = Some(t.max(now - Duration::from_millis(50)) + delay(self.pic_view.frame));
            }
            Some(_) => {}
        }
    }

    /// Whether the viewer is playing an animation.
    fn animating(&self) -> bool {
        matches!(&self.mode, Mode::View { path, .. } if !self.pic_view.paused && self.pictures.get(path).is_some_and(|p| p.frames.len() > 1))
    }

    /// The next or previous picture in the folder, with the listing's cursor following along.
    fn view_step(&mut self, forward: bool) {
        let pics: Vec<bool> = self.entries.iter().map(|e| !e.dir && preview::is_image(&e.path)).collect();
        if let Some(i) = neighbour(&pics, self.sel, forward) {
            self.sel = i;
            self.mode = Mode::View { path: self.entries[i].path.clone(), scroll: 0 };
        }
    }

    fn view_scroll(&mut self, by: isize) {
        if let Mode::View { scroll, .. } = &mut self.mode {
            *scroll = scroll.saturating_add_signed(by); // the draw clamps it to the end
        }
    }

    /// Opens what the cursor is on: into a folder, a picture or something readable in the
    /// viewer, or a file with its app.
    fn enter(&mut self) {
        match self.selected() {
            Some(e) if e.dir && platform::is_bundle(&e.path) => {
                // an app on macOS is a folder, but it opens like an app
                let mut c = Command::new("open");
                c.arg(&e.path);
                if let Err(err) = detach(c) {
                    self.flash(format!("couldn't open it: {err}"));
                }
            }
            Some(e) if e.dir => self.go(e.path.clone(), None, true),
            Some(e) if cfg!(target_os = "linux") && e.name.ends_with(".desktop") => {
                let mut c = Command::new("gio");
                c.arg("launch").arg(&e.path);
                if let Err(err) = detach(c) {
                    self.flash(format!("couldn't launch it: {err}"));
                }
            }
            Some(e) if e.exec && platform::quarantined(&e.path) => {
                let name = e.name.clone();
                self.flash(format!("macOS quarantined {name} as a download; xattr -d com.apple.quarantine {name} lets it run"));
            }
            Some(e) if e.exec => {
                // programs and scripts run here, and wait for a key after so the output can be read
                let mut c = Command::new(&e.path);
                c.current_dir(&self.dir);
                self.tty_cmd = Some(c);
                self.tty_wait = true;
            }
            Some(e) if viewable(&e.path, e.size) => self.view(e.path.clone()),
            Some(e) => self.open(e.path.clone(), false),
            None => {}
        }
    }

    /// Click picks a row, a second click on it within 400 ms opens it, the wheel moves. A click
    /// on a breadcrumb goes up to that folder, and the side buttons go back and forward.
    fn mouse(&mut self, m: MouseEvent) {
        if !matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Drag(_)) {
            self.intro = None;
            self.cascade = None;
        }
        if let Mode::View { path, .. } = &self.mode {
            let pic = preview::is_image(path);
            let button = self.view_buttons.iter().find(|(a, b, _)| m.row == self.view_foot && (*a..*b).contains(&m.column)).map(|t| t.2);
            let on_bar = self.scrollbar.filter(|&(x, y, rows, _)| m.column + 1 >= x && m.column <= x + 1 && m.row >= y && usize::from(m.row - y) < rows);
            let link = self.link_at(m.column, m.row).map(|l| (l.id, l.url.clone()));
            let r = self.view_area;
            let on_pic = pic && m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
            match m.kind {
                MouseEventKind::Moved => {
                    self.view_btn_hover = button;
                    self.view_hover = link.map(|l| l.0);
                    self.view_hover_row = self.doc_row(m.column, m.row);
                }
                // ctrl and the wheel zoom; the wheel alone steps through the folder
                MouseEventKind::ScrollUp if pic && m.modifiers.contains(KeyModifiers::CONTROL) => self.zoom_by(1.25),
                MouseEventKind::ScrollDown if pic && m.modifiers.contains(KeyModifiers::CONTROL) => self.zoom_by(0.8),
                MouseEventKind::ScrollDown if pic => self.view_step(true),
                MouseEventKind::ScrollUp if pic => self.view_step(false),
                MouseEventKind::ScrollDown => self.view_scroll(1),
                MouseEventKind::ScrollUp => self.view_scroll(-1),
                MouseEventKind::Down(MouseButton::Left) if button.is_some() => self.view_button(button.unwrap()),
                MouseEventKind::Down(MouseButton::Left) if on_bar.is_some() => {
                    self.dragging = true;
                    self.drag_to(m.row);
                }
                MouseEventKind::Drag(MouseButton::Left) if self.dragging => self.drag_to(m.row),
                // zoomed in, dragging moves the picture under the pointer
                MouseEventKind::Down(MouseButton::Left) if on_pic && self.pic_view.zoom.is_some() => self.pic_view.drag = Some((m.column, m.row, self.pic_view.center)),
                MouseEventKind::Drag(MouseButton::Left) if self.pic_view.drag.is_some() => self.drag_picture(m.column, m.row),
                // text: a press starts a selection (two picks a word, three a line), a drag
                // grows it, and letting go copies it; a press and release on a link follows it
                MouseEventKind::Down(MouseButton::Left) if !pic && self.doc_cell(m.column, m.row).is_some() => self.sel_press(m.column, m.row, link.map(|l| l.1)),
                MouseEventKind::Drag(MouseButton::Left) if self.view_sel.as_ref().is_some_and(|s| s.held) => self.sel_drag(m.column, m.row),
                MouseEventKind::Up(_) => {
                    self.dragging = false;
                    self.pic_view.drag = None;
                    self.sel_release();
                }
                MouseEventKind::Down(MouseButton::Left) if link.is_some() => self.follow(&link.unwrap().1),
                // the left half of a picture goes back one, the right half on one
                MouseEventKind::Down(MouseButton::Left) if on_pic => self.view_step(m.column >= r.x + r.width / 2),
                MouseEventKind::Down(MouseButton::Right | MouseButton::X1) => self.view_back(),
                _ => {}
            }
            return;
        }
        if let Mode::Menu { items, sel, .. } = &mut self.mode {
            let a = self.menu_area;
            // the rows inside the border
            let inside = m.column > a.x && m.column + 1 < a.x + a.width && m.row > a.y && m.row + 1 < a.y + a.height;
            let row = usize::from(m.row.saturating_sub(a.y + 1));
            match m.kind {
                MouseEventKind::Moved if inside && row < items.len() => *sel = row,
                MouseEventKind::Down(MouseButton::Left) if inside && row < items.len() => {
                    let it = items[row];
                    self.menu_run(it);
                }
                MouseEventKind::Down(MouseButton::Right) => {
                    // somewhere else: the menu moves there
                    self.mode = Mode::Browse;
                    self.mouse(m);
                }
                MouseEventKind::Down(_) if !inside => self.mode = Mode::Browse,
                _ => {}
            }
            return;
        }
        if !matches!(self.mode, Mode::Browse) {
            self.hover = None;
            return;
        }
        match m.kind {
            MouseEventKind::Moved => self.hover = self.crumb_hit(&m),
            MouseEventKind::ScrollUp => self.step(-1),
            MouseEventKind::ScrollDown => self.step(1),
            MouseEventKind::Down(MouseButton::X1) => self.go_back(),
            MouseEventKind::Down(MouseButton::X2) => self.go_forward(),
            MouseEventKind::Down(MouseButton::Left) if m.row == self.head_at.y => {
                // a breadcrumb: go up to that folder, with the cursor on the way back down
                if let Some(i) = self.crumb_hit(&m) {
                    let parts = self.crumb_parts();
                    let child = parts[i + 1].1.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.go(parts[i].1.clone(), child, true);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(row) = m.row.checked_sub(self.body_top).map(usize::from).filter(|&r| r < self.rows) else { return };
                let i = self.scroll + row;
                if i >= self.entries.len() {
                    return;
                }
                let again = i == self.sel && self.click_at.is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                self.sel = i;
                self.click_at = if again { None } else { Some(Instant::now()) };
                if again {
                    self.enter();
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let Some(row) = m.row.checked_sub(self.body_top).map(usize::from).filter(|&r| r < self.rows) else { return };
                let i = self.scroll + row;
                if i < self.entries.len() {
                    self.sel = i;
                    self.click_at = None;
                    // from the view's top left, which sits three rows above the listing
                    self.menu((m.column, m.row - self.body_top.saturating_sub(3)));
                }
            }
            _ => {}
        }
    }

    /// The row of the document and its column at this cell of the viewer, when it's on the text.
    fn doc_cell(&self, col: u16, row: u16) -> Option<(usize, u16)> {
        let r = self.doc_rect;
        let len = self.view_lines.as_ref().map_or(0, |l| l.2.len());
        let at = self.doc_row(col, row).filter(|&i| i < len)?;
        Some((at, col - r.x))
    }

    fn sel_press(&mut self, col: u16, row: u16, link: Option<String>) {
        let Some((r, c)) = self.doc_cell(col, row) else { return };
        let count = match self.view_click {
            Some((t, x, y, n)) if t.elapsed() < Duration::from_millis(400) && (x, y) == (col, row) => n % 3 + 1,
            _ => 1,
        };
        self.view_click = Some((Instant::now(), col, row, count));
        let lines = self.view_lines.as_ref().map_or(&[][..], |l| &l.2[..]);
        let (anchor, head) = match count {
            2 => {
                let (a, b) = code::word_at(&lines[r], c);
                ((r, a), (r, b.saturating_sub(1)))
            }
            3 => {
                // the whole line, wrapped rows and all
                let info = &self.view_info;
                let mut top = r;
                while top > 0 && info.get(top).is_some_and(|i| i.soft) {
                    top -= 1;
                }
                let mut end = r;
                while info.get(end + 1).is_some_and(|i| i.soft) {
                    end += 1;
                }
                ((top, 0), (end, u16::MAX - 1))
            }
            _ => ((r, c), (r, c)),
        };
        let moved = count > 1;
        self.view_sel = Some(DocSel { anchor, head, held: true, moved, link: link.filter(|_| !moved), edge: 0, edge_at: Instant::now() });
    }

    fn sel_drag(&mut self, col: u16, row: u16) {
        let Mode::View { scroll, .. } = &self.mode else { return };
        let (scroll, r) = (*scroll, self.doc_rect);
        let len = self.view_lines.as_ref().map_or(0, |l| l.2.len());
        let Some(s) = &mut self.view_sel else { return };
        // past the top or bottom of the text, it scrolls (in tick) for as long as it's held there
        s.edge = if row < r.y {
            -1
        } else if row >= r.y + r.height {
            1
        } else {
            0
        };
        let y = row.clamp(r.y, (r.y + r.height).saturating_sub(1)) - r.y;
        let x = col.clamp(r.x, (r.x + r.width).saturating_sub(1)) - r.x;
        let head = ((scroll + y as usize).min(len.saturating_sub(1)), x);
        if head != s.head {
            s.head = head;
            s.moved = true;
            s.link = None;
        }
    }

    fn sel_release(&mut self) {
        let Some(s) = &mut self.view_sel else { return };
        if !s.held {
            return;
        }
        s.held = false;
        s.edge = 0;
        if !s.moved {
            let link = s.link.take();
            self.view_sel = None;
            if let Some(url) = link {
                self.follow(&url);
            }
            return;
        }
        self.copy_selection();
    }

    /// Scrolls while a selection is dragged past the top or bottom of the text.
    fn sel_edge(&mut self) {
        let rows = self.view_rows;
        let Some(s) = &mut self.view_sel else { return };
        if !s.held || s.edge == 0 || s.edge_at.elapsed() < Duration::from_millis(50) {
            return;
        }
        s.edge_at = Instant::now();
        let edge = s.edge as isize;
        self.view_scroll(edge);
        let (Mode::View { scroll, .. }, Some(s)) = (&self.mode, &mut self.view_sel) else { return };
        let len = self.view_lines.as_ref().map_or(0, |l| l.2.len());
        s.head.0 = if edge < 0 { *scroll } else { (*scroll + rows).saturating_sub(1).min(len.saturating_sub(1)) };
        s.moved = true;
    }

    /// The selected text, in order, without gutters, bullets or bars; rows that wrap are joined.
    fn selection_text(&self) -> String {
        let (Some(s), Some((path, _, lines))) = (&self.view_sel, &self.view_lines) else { return String::new() };
        let (a, b) = if s.anchor <= s.head { (s.anchor, s.head) } else { (s.head, s.anchor) };
        // markdown wraps at a space, which goes back in; code wraps anywhere
        let join = if is_markdown(path) { " " } else { "" };
        code::selected_text(lines, &self.view_info, a, (b.0, b.1.saturating_add(1)), join)
    }

    /// Puts the selection on the clipboard: wl-copy, xclip or pbcopy, or the terminal itself
    /// (OSC 52) when there's none of them.
    fn copy_selection(&mut self) {
        let text = self.selection_text();
        if text.is_empty() {
            return;
        }
        let n = text.chars().count();
        let what = format!("{n} character{}", if n == 1 { "" } else { "s" });
        match platform::copy(std::ffi::OsStr::new(&text)) {
            Ok(()) => self.flash(format!("copied {what}")),
            Err(_) => {
                let mut out = io::stdout();
                let sent = out.write_all(format!("\x1b]52;c;{}\x07", preview::base64(text.as_bytes())).as_bytes()).and_then(|_| out.flush());
                match sent {
                    Ok(()) => self.flash(format!("copied {what} through the terminal")),
                    Err(e) => self.flash(format!("couldn't copy it: {e}")),
                }
            }
        }
    }

    /// The document's row at this cell of the viewer, if the cell is on its text.
    fn doc_row(&self, col: u16, row: u16) -> Option<usize> {
        let Mode::View { scroll, .. } = &self.mode else { return None };
        let r = self.doc_rect;
        (col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height).then(|| scroll + usize::from(row - r.y))
    }

    /// The link drawn at this cell of the viewer, if there is one.
    fn link_at(&self, col: u16, row: u16) -> Option<&markdown::Link> {
        let Mode::View { scroll, .. } = &self.mode else { return None };
        let r = self.doc_rect;
        if col < r.x || row < r.y || row >= r.y + r.height {
            return None;
        }
        let (line, x) = (scroll + usize::from(row - r.y), col - r.x);
        self.view_links.iter().find(|l| l.line == line && (l.x0..l.x1).contains(&x))
    }

    /// Moves the document so the scrollbar's thumb is centred on this row.
    fn drag_to(&mut self, row: u16) {
        let Some((_, top, rows, len)) = self.scrollbar else { return };
        if let Mode::View { scroll, .. } = &mut self.mode {
            *scroll = scroll_for(usize::from(row.saturating_sub(top)), rows, len);
        }
    }

    fn search(&mut self, q: &str) {
        self.typed.clear();
        let local: Vec<PathBuf> = self.entries.iter().filter(|e| e.dir).map(|e| e.path.clone()).collect();
        let found = self.index.search(q, &self.dir, &local);
        if let Mode::Jump { sel, hits, .. } = &mut self.mode {
            *hits = found;
            *sel = 0;
        }
    }

    /// Runs the chord typed so far, if it is one. True when it ran.
    fn fire_pending(&mut self) -> bool {
        let p = self.pending.clone();
        match self.chords.iter().find(|c| c.keys == p).map(|c| c.act.clone()) {
            Some(act) => {
                self.pending.clear();
                self.act(act);
                true
            }
            None => false,
        }
    }

    /// A chord left waiting for a longer one fires once the gap has passed.
    fn expire(&mut self) {
        if !self.typed.is_empty() && self.pending_at.elapsed() > self.cfg.gap {
            let t = std::mem::take(&mut self.typed);
            if let Some((p, _)) = self.typed_folder(&t) {
                self.pending.clear();
                return self.go(p, None, true);
            }
        }
        if !self.pending.is_empty() && self.pending_at.elapsed() > self.cfg.gap {
            let p = std::mem::take(&mut self.pending);
            if let Some(act) = self.chords.iter().find(|c| c.keys == p).map(|c| c.act.clone()) {
                self.act(act);
            }
        }
    }

    fn feed(&mut self, c: char) {
        self.expire();
        if c == ' ' && self.fire_pending() {
            return;
        }
        if self.pending_at.elapsed() > self.cfg.gap {
            self.typed.clear();
        }
        // D: straight to the trash, unless it's partway through a name or a chord of your own uses it
        if c == 'D' && self.typed.is_empty() && self.pending.is_empty() && !self.chords.iter().any(|ch| ch.keys.starts_with('D')) {
            if let Some(e) = self.selected() {
                let (path, name) = (e.path.clone(), e.name.clone());
                if self.trash(path) {
                    self.flash(format!("trashed {name}"));
                }
            }
            return;
        }
        self.pending_at = Instant::now();
        self.typed.push(c);
        let chord_ahead = self.chords.iter().any(|ch| ch.keys.starts_with(&self.typed));
        // a folder here typed out in full goes into it, unless a chord is spelled the same way
        if !chord_ahead && let Some((p, true)) = self.typed_folder(&self.typed.clone()) {
            self.typed.clear();
            self.pending.clear();
            return self.go(p, None, true);
        }
        // spelling out a folder's name ("vfios"): its letters don't set off chords ("fi") on the way
        let t = self.typed.to_lowercase();
        if !chord_ahead && self.typed.chars().count() > 1 && self.entries.iter().any(|e| e.dir && e.name.to_lowercase().trim_start_matches('.').starts_with(&t)) {
            self.pending.clear();
            return;
        }
        self.pending.push(c);
        let starts = |p: &str| self.chords.iter().any(|ch| ch.keys.starts_with(p));
        if !starts(&self.pending) {
            self.pending = c.to_string(); // the old chord went nowhere; maybe this key starts a new one
            if !starts(&self.pending) {
                self.pending.clear();
                return;
            }
        }
        let longer = self.chords.iter().any(|ch| ch.keys.len() > self.pending.len() && ch.keys.starts_with(&self.pending));
        if let Some(ch) = self.chords.iter().find(|ch| ch.keys == self.pending).filter(|_| !longer) {
            let act = ch.act.clone();
            self.pending.clear();
            self.act(act);
        }
    }

    /// The folder here whose name is `t` (case and a leading dot aside), and whether it's the only
    /// folder whose name starts that way.
    fn typed_folder(&self, t: &str) -> Option<(PathBuf, bool)> {
        let t = t.to_lowercase();
        let name = |e: &Entry| e.name.to_lowercase().trim_start_matches('.').to_string();
        let hit = self.entries.iter().find(|e| e.dir && t.len() > 1 && name(e) == t)?;
        let longer = self.entries.iter().any(|e| e.dir && name(e).len() > t.len() && name(e).starts_with(&t));
        Some((hit.path.clone(), !longer))
    }

    fn act(&mut self, act: Action) {
        self.typed.clear();
        let here = self.dir.to_string_lossy().into_owned();
        match act {
            Action::Quit => {
                self.answer = Some(here);
                self.done = true;
            }
            Action::Exit(cmd) => {
                self.answer = Some(format!("{here}\n{cmd}"));
                self.done = true;
            }
            Action::Help => {
                self.mode = Mode::Help;
                // this machine's card, found out on the side: some of it means running programs
                if self.sys.is_none() && self.sys_rx.is_none() {
                    let (tx, rx) = mpsc::channel();
                    thread::spawn(move || {
                        let _ = tx.send(sysinfo::lines(&sysinfo::all(false), true));
                    });
                    self.sys_rx = Some(rx);
                }
            }
            Action::Full => self.toggle_full = true,
            Action::OpenWith => {
                if let Some(e) = self.selected() {
                    self.open(e.path.clone(), true);
                }
            }
            Action::Mkdir(then) => self.mode = Mode::Name { text: String::new(), then },
            Action::Trash => {
                if let Some(e) = self.selected() {
                    self.mode = Mode::Confirm(e.path.clone());
                }
            }
            Action::Spawn(cmd) => {
                let mut c = Command::new("sh");
                c.arg("-c").arg(&cmd).current_dir(&self.dir).env("PWD", &self.dir);
                if let Some(e) = self.selected() {
                    c.env("f", &e.path);
                }
                if let Err(e) = detach(c) {
                    self.flash(format!("{cmd}: {e}"));
                }
            }
        }
    }

    fn mkdir(&mut self, name: &str, then: Option<String>) {
        if name.is_empty() {
            return;
        }
        let path = self.dir.join(name);
        if let Err(e) = fs::create_dir_all(&path) {
            return self.flash(format!("couldn't make {name}: {}", e.kind()));
        }
        match then {
            Some(cmd) => {
                jump::record(&path);
                self.answer = Some(format!("{}\n{cmd}", path.display()));
                self.done = true;
            }
            None => {
                let first = name.split('/').next().unwrap_or(name).to_string();
                self.forget_size(&self.dir.clone());
                self.reload(Select::Name(first));
            }
        }
    }

    /// Into the desktop trash (Dolphin or Finder can put it back), not deleted.
    fn trash(&mut self, path: PathBuf) -> bool {
        if let Err(why) = platform::trash(&path) {
            self.flash(format!("couldn't trash it: {why}"));
            return false;
        }
        self.forget_size(&path);
        self.sizes.retain(|p, _| !p.starts_with(&path));
        self.previews.1.remove(&path);
        self.pictures.forget(&path);
        self.reload(Select::Index(self.sel));
        true
    }

    /// Opens a file (or with op, a folder) with the app picked for its type, or the one you've
    /// used most for that kind of file, or asks which app that should be.
    fn open(&mut self, file: PathBuf, ask: bool) {
        let mime = apps::mime(&file);
        if !ask
            && let Some(a) = self.cfg.openers.get(&mime).and_then(|p| apps::parse(p))
        {
            self.launch(&a, &file, &mime);
            if self.msg.is_none() {
                self.flash(format!("opened in {}, op picks another", a.name));
            }
            return;
        }
        let ext = opens::ending(&file);
        let standing = opens::standings(&mime, &apps::ancestors(&mime), &ext, &self.cfg.openers);
        if !ask
            && let Some((path, s)) = opens::best(&standing)
            && let Some(a) = apps::parse(&path)
        {
            self.launch(&a, &file, &mime);
            if self.msg.is_none() {
                let why = match &s.endings[..] {
                    [] => String::new(),
                    [one] => format!(" (you use it for .{one})"),
                    [one, two, ..] => format!(" (you use it for .{one} and .{two})"),
                };
                self.flash(format!("opened in {}{why}, op picks another", a.name));
            }
            return;
        }
        if !ask && cfg!(target_os = "macos") {
            // a Mac has a default app for everything; op picks a different one
            let mut c = Command::new("open");
            c.arg(&file);
            return match detach(c) {
                Ok(()) => self.flash("opened in its default app, op picks another"),
                Err(e) => self.flash(format!("couldn't open it: {e}")),
            };
        }
        let (apps, handles) = apps::list(&mime, &file);
        if apps.is_empty() {
            return self.flash("no apps found");
        }
        // the apps you've used for this kind of file, best first
        let current = self.cfg.openers.get(&mime).cloned();
        let mut used: Vec<(usize, f64, usize)> = apps
            .iter()
            .enumerate()
            .filter_map(|(i, a)| standing.get(&a.path).filter(|s| s.uses > 0 || current.as_ref() == Some(&a.path)).map(|s| (i, s.score, s.uses)))
            .collect();
        used.sort_by(|a, b| b.1.total_cmp(&a.1));
        let used: Vec<(usize, usize)> = used.into_iter().map(|(i, _, n)| (i, n)).collect();
        let sel = first_choice(&pick_rows(&apps, handles, &used, "", handles == 0));
        self.mode = Mode::Pick { file, mime, apps, handles, used, filter: String::new(), sel, current, more: handles == 0 };
    }

    /// Opens a file with an app, and remembers that it did, for learning.
    fn launch(&mut self, a: &apps::App, file: &Path, mime: &str) {
        if !a.path.as_os_str().is_empty() {
            opens::record(mime, &opens::ending(file), &a.path);
        }
        let mut c = apps::command(a, file);
        c.current_dir(&self.dir);
        if a.terminal {
            self.tty_cmd = Some(c); // runs here, in this terminal, and ll comes back after
        } else if let Err(e) = detach(c) {
            self.flash(format!("{}: {e}", a.name));
        }
    }

    /// How many things are in a folder, as the walk that adds it up found; … until then.
    fn count(&self, p: &Path) -> String {
        let Some(n) = self.counts.get(p) else { return "…".into() };
        match *n {
            None => "-".into(),
            Some(0) => "empty".into(),
            Some(1) => "1 item".into(),
            Some(n) => format!("{n} items"),
        }
    }

    // ---------- drawing ----------

    fn draw(&mut self, f: &mut Frame) {
        if let Some(t) = self.intro {
            return self.draw_intro(f, t.elapsed().as_millis());
        }
        if matches!(self.mode, Mode::View { .. }) {
            return self.draw_view(f);
        }
        self.draw_main(f);
        self.draw_menu(f);
        if let Some(t) = self.outro {
            fold(f, t.elapsed().as_millis());
        }
    }

    /// The viewer: the file's name on top, then the text (centred, at most 100 wide so lines stay
    /// readable) or the picture, and the keys along the bottom.
    fn draw_view(&mut self, f: &mut Frame) {
        let Mode::View { path, scroll } = &self.mode else { return };
        let (path, mut scroll) = (path.clone(), *scroll);
        let area = f.area();
        let head = Rect { y: area.y + 1, height: 1, ..area };
        let rule = Rect { x: area.x + 2, y: area.y + 2, width: area.width.saturating_sub(4), height: 1 };
        let body = Rect { x: area.x + 2, y: area.y + 3, width: area.width.saturating_sub(4), height: area.height.saturating_sub(CHROME) };
        let foot = Rect { y: area.y + area.height.saturating_sub(1), height: 1, ..area };
        let rows = (body.height as usize).max(1);
        self.view_rows = rows;
        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let size = human(fs::metadata(&path).map_or(0, |m| m.len()));
        let (info, keys) = if preview::is_image(&path) {
            self.view_area = body;
            // a picture has no links or scrollbar; forget the last document's
            self.view_links.clear();
            self.scrollbar = None;
            self.doc_rect = Rect::default();
            if self.pic_view.path.as_ref() != Some(&path) {
                self.pic_view = PicView { path: Some(path.clone()), center: (0.5, 0.5), ..PicView::default() };
            }
            let boxed = self.pic_box(&path, body, true);
            let pic = self.pictures.want(&path, boxed, true);
            // read ahead: the next two and the one before, so stepping through doesn't wait
            let pics: Vec<PathBuf> = self.entries.iter().filter(|e| !e.dir && preview::is_image(&e.path)).map(|e| e.path.clone()).collect();
            let here = pics.iter().position(|p| *p == path);
            if let Some(i) = here {
                let (cw, ch) = cell_px();
                let fit = ((body.width as f64 * cw) as u32, (body.height as f64 * ch) as u32);
                for j in [i + 1, i + 2, i.wrapping_sub(1)] {
                    if let Some(p) = pics.get(j) {
                        self.pictures.want(p, fit, false);
                    }
                }
            }
            let at = here.map_or(String::new(), |i| format!("  ·  {} / {}", i + 1, pics.len()));
            let info = match &pic {
                Some(p) => {
                    let scale = self.pic_view.zoom.unwrap_or_else(|| pictures::fit_scale(body, cell_px(), p.full, true));
                    let how = if self.pic_view.zoom.is_some() { format!("{:.0}%", scale * 100.0) } else { format!("fit, {:.0}%", scale * 100.0) };
                    let frames = match p.frames.len() {
                        1 => String::new(),
                        n => format!("  ·  frame {} / {n}{}", self.pic_view.frame.min(n - 1) + 1, if self.pic_view.paused { ", paused" } else { "" }),
                    };
                    format!("{} × {}  ·  {how}  ·  {size}{at}{frames} ", p.full.0, p.full.1)
                }
                None => {
                    let say = if self.pictures.failed.contains(&path) { "ImageMagick couldn't read this picture" } else { "loading…" };
                    f.render_widget(Paragraph::new(say.fg(pal::DIM)), body);
                    format!("{size}{at} ")
                }
            };
            let keys = vec![
                ("← p previous", ViewBtn::Prev),
                ("→ n next", ViewBtn::Next),
                ("+ zoom in", ViewBtn::ZoomIn),
                ("− out", ViewBtn::ZoomOut),
                ("0 fit", ViewBtn::Fit),
                ("o opens it in an app", ViewBtn::Open),
                ("esc back", ViewBtn::Back),
            ];
            (info, keys)
        } else {
            let md = is_markdown(&path);
            // markdown is read like a page: centred, at most 100 wide so lines stay readable. Code
            // sits at the left like in an editor, with a row of margin above and below.
            let text = if md {
                let w = body.width.min(100);
                Rect { x: body.x + (body.width - w) / 2, width: w, ..body }
            } else {
                Rect { y: body.y + 1, height: body.height.saturating_sub(2).max(1), width: body.width.saturating_sub(1), ..body }
            };
            let rows = text.height as usize;
            self.view_rows = rows;
            let w = text.width;
            if !md {
                self.pump_code(&path);
            }
            if self.view_lines.as_ref().is_none_or(|(p, lw, _)| *p != path || *lw != w) {
                let page = if md {
                    self.markdown_with_pictures(&path, w)
                } else {
                    let src = self.code_src.as_ref().map_or(&[][..], |c| &c.1[..]);
                    let (lines, info) = code::layout(src, w);
                    self.view_info = info;
                    markdown::Page { lines, ..Default::default() }
                };
                self.doc_pics = page.placed.into_iter().filter_map(|pl| self.pic_paths.get(&pl.url).cloned().map(|p| (pl, p))).collect();
                self.view_links = page.links;
                self.view_anchors = page.anchors;
                if md {
                    self.view_info = page.info;
                }
                self.view_lines = Some((path.clone(), w, page.lines));
                self.view_sel = None;
                // laid out again after a picture came in: back to the same place under the same heading
                if let Some((a, off)) = self.view_keep.take()
                    && let Some((_, l)) = self.view_anchors.iter().find(|(x, _)| *x == a)
                {
                    scroll = l + off;
                }
                if let Some(a) = self.view_goto.take() {
                    match self.view_anchors.iter().find(|(x, _)| *x == a) {
                        Some((_, l)) => scroll = *l,
                        None => self.flash(format!("no heading #{a} there")),
                    }
                }
            }
            self.doc_rect = Rect { height: rows as u16, ..text };
            let lines = self.view_lines.as_ref().map_or(&[][..], |(_, _, l)| &l[..]);
            let len = lines.len();
            scroll = scroll.min(len.saturating_sub(rows));
            f.render_widget(Paragraph::new(lines[scroll..(scroll + rows).min(len)].to_vec()), text);
            // the link under the pointer lights up, all of its pieces
            if let Some(id) = self.view_hover {
                let buf = f.buffer_mut();
                for l in self.view_links.iter().filter(|l| l.id == id && l.line >= scroll && l.line < scroll + rows) {
                    for x in l.x0..l.x1.min(text.width) {
                        buf[(text.x + x, text.y + (l.line - scroll) as u16)].set_style(Style::new().fg(pal::TEXT).bg(pal::SEL).add_modifier(Modifier::BOLD));
                    }
                }
            }
            // the selection, from where it was pressed to the pointer
            if let Some(sel) = &self.view_sel {
                let (a, b) = if sel.anchor <= sel.head { (sel.anchor, sel.head) } else { (sel.head, sel.anchor) };
                let buf = f.buffer_mut();
                for row in a.0.max(scroll)..=b.0.min((scroll + rows).saturating_sub(1)) {
                    let start = self.view_info.get(row).map_or(0, |r| r.start);
                    let from = if row == a.0 { a.1 } else { 0 }.max(start);
                    let to = if row == b.0 { b.1.saturating_add(1) } else { text.width }.min(text.width);
                    for x in from..to {
                        buf[(text.x + x, text.y + (row - scroll) as u16)].set_bg(pal::PICK);
                    }
                }
            }
            // in code, the number of the line under the pointer is brighter
            if let Some(hover) = self.view_hover_row.and_then(|r| self.view_info.get(r)).map(|r| r.src) {
                let buf = f.buffer_mut();
                for (i, r) in self.view_info.iter().enumerate().skip(scroll).take(rows) {
                    if r.src == hover && !r.soft {
                        for x in 0..r.start.saturating_sub(3).min(text.width) {
                            buf[(text.x + x, text.y + (i - scroll) as u16)].set_fg(pal::TEXT);
                        }
                    }
                }
            }
            // a scrollbar at the right edge when it doesn't all fit: click or drag it
            self.scrollbar = None;
            if len > rows {
                let x = area.x + area.width.saturating_sub(2);
                let (from, size) = thumb(rows, len, scroll);
                let buf = f.buffer_mut();
                for i in 0..rows {
                    let on = i >= from && i < from + size;
                    let cell = &mut buf[(x, text.y + i as u16)];
                    cell.set_symbol(if on { "┃" } else { "│" });
                    cell.set_style(Style::new().fg(if on || self.dragging { pal::DIR } else { pal::FAINT }));
                }
                self.scrollbar = Some((x, text.y, rows, len));
            }
            let back = if self.view_back.is_empty() { "esc back" } else { "esc back a page" };
            if md {
                let at = if len > rows { format!("{}–{} of {len} lines", scroll + 1, (scroll + rows).min(len)) } else { format!("{len} line{}", if len == 1 { "" } else { "s" }) };
                (format!("{at}  ·  {size} "), vec![("↑", ViewBtn::Up), ("↓", ViewBtn::Down), ("pgup", ViewBtn::PageUp), ("pgdn", ViewBtn::PageDown), ("o opens it in an app", ViewBtn::Open), (back, ViewBtn::Back)])
            } else {
                // lines of the file, not rows on screen, which wrapping makes more of
                let n = self.code_src.as_ref().map_or(0, |c| c.1.len());
                let first = self.view_info.get(scroll).map_or(0, |r| r.src) + 1;
                let last = self.view_info.get((scroll + rows).min(len).saturating_sub(1)).map_or(0, |r| r.src) + 1;
                let at = if len > rows { format!("lines {first}–{last} of {}", thousands(n)) } else { format!("{} line{}", thousands(n), if n == 1 { "" } else { "s" }) };
                let what = self.code_src.as_ref().map_or(String::new(), |c| c.2.clone());
                let keys = vec![("↑", ViewBtn::Up), ("↓", ViewBtn::Down), ("pgup", ViewBtn::PageUp), ("pgdn", ViewBtn::PageDown), ("g top", ViewBtn::Top), ("G end", ViewBtn::End), ("o opens it in an app", ViewBtn::Open), (back, ViewBtn::Back)];
                (format!("{at}  ·  {what}  ·  {size} "), keys)
            }
        };
        if let Mode::View { scroll: s, .. } = &mut self.mode {
            *s = scroll;
        }
        let left = Line::from(vec![
            Span::styled(CRUMB_LOGO[0], Style::new().fg(pal::DIR)),
            Span::styled(CRUMB_LOGO[1], Style::new().fg(pal::DIR).add_modifier(Modifier::ITALIC)),
            Span::raw(CRUMB_LOGO[2]),
            Span::styled(name, Style::new().fg(pal::TEXT).bold()),
        ]);
        let right = Line::from(info.fg(pal::DIM));
        let rw = right.width() as u16 + 1;
        f.render_widget(Paragraph::new(left), Rect { width: head.width.saturating_sub(rw + 1), ..head });
        f.render_widget(Paragraph::new(right), Rect { x: head.x + head.width.saturating_sub(rw), width: rw.min(head.width), ..head });
        f.render_widget(Paragraph::new("─".repeat(rule.width as usize).fg(pal::FAINT)), rule);
        // the footer's keys are buttons too
        let mut spans = vec![Span::raw("    ")];
        let mut x = foot.x + 4;
        self.view_buttons.clear();
        self.view_foot = foot.y;
        for (i, (label, b)) in keys.into_iter().enumerate() {
            if i > 0 {
                let sep = if matches!(b, ViewBtn::Down | ViewBtn::PageDown | ViewBtn::End | ViewBtn::ZoomOut) { " " } else { "  ·  " };
                x += sep.width() as u16;
                spans.push(sep.fg(pal::FAINT));
            }
            let w = label.width() as u16;
            let st = if self.view_btn_hover == Some(b) { Style::new().fg(pal::TEXT).add_modifier(Modifier::UNDERLINED) } else { Style::new().fg(pal::DIM) };
            spans.push(Span::styled(label, st));
            self.view_buttons.push((x, x + w, b));
            x += w;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), foot);
    }

    /// The right-click menu, over the listing next to where the click was.
    fn draw_menu(&mut self, f: &mut Frame) {
        let Mode::Menu { items, sel, at } = &self.mode else { return };
        let area = f.area();
        let w = items.iter().map(|i| i.label().1.width()).max().unwrap_or(0) as u16 + 8;
        let r = menu_rect((area.x + at.0, area.y + at.1), w, items.len() as u16 + 2, area);
        let lines: Vec<Line> = items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                let (k, name) = it.label();
                let l = Line::from(vec![format!(" {k}  ").fg(pal::AMBER), name.fg(if *it == Item::Trash { pal::RED } else { pal::TEXT })]);
                if i == *sel { l.style(Style::new().bg(pal::SEL)) } else { l }
            })
            .collect();
        let block = ratatui::widgets::Block::bordered().border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::new().fg(pal::FAINT));
        f.render_widget(ratatui::widgets::Clear, r);
        f.render_widget(Paragraph::new(lines).block(block), r);
        self.menu_area = r;
    }

    fn draw_main(&mut self, f: &mut Frame) {
        let area = f.area();
        let (main, side) = if self.full && area.width >= 70 {
            let w = area.width * 11 / 20;
            (Rect { width: w, ..area }, Some(Rect { x: area.x + w, width: area.width - w, ..area }))
        } else {
            // inline, the view takes the terminal's width; the rows still sit right after the names
            (area, None)
        };
        let head = Rect { y: main.y + 1, height: 1, ..main };
        let rule = Rect { x: main.x + 2, y: main.y + 2, width: main.width.saturating_sub(4), height: 1 };
        let body = Rect { y: main.y + 3, height: main.height.saturating_sub(CHROME), width: main.width.saturating_sub(2), ..main };
        let foot = Rect { y: main.y + main.height.saturating_sub(1), height: 1, ..main };
        self.body_top = body.y;
        let mut lines: Vec<Line> = Vec::new();
        let right: Line;
        let left: Line;
        let rows = body.height as usize;
        match &self.mode {
            Mode::Browse | Mode::Name { .. } | Mode::Rename { .. } | Mode::Confirm(_) | Mode::Cmd { .. } | Mode::Menu { .. } | Mode::View { .. } => {
                (left, right) = self.head();
                if self.sel < self.scroll {
                    self.scroll = self.sel;
                }
                if self.sel >= self.scroll + rows {
                    self.scroll = self.sel + 1 - rows;
                }
                self.rows = rows.max(1);
                if self.entries.is_empty() {
                    let say = match (&self.reading, &self.read_err) {
                        (Some(_), _) => "   reading…".to_string(),
                        (_, Some(e)) => format!("   can't read it: {e}"),
                        _ => "   empty".to_string(),
                    };
                    lines.push(Line::from(say.fg(pal::DIM)));
                }
                let (names, flags) = self.widths();
                let name_w = names.min((body.width as usize).saturating_sub(ROW_FIXED + flags)).max(8);
                let shown = self.cascade.map_or(rows, |t| (t.elapsed().as_millis() / ROW_STEP) as usize + 1);
                for i in self.scroll..(self.scroll + rows.min(shown)).min(self.entries.len()) {
                    lines.push(self.row(i, name_w));
                }
            }
            Mode::Help => {
                left = Line::from(vec![
                    "   \u{f06c} ".fg(pal::DIR),
                    Span::styled("lealand", Style::new().fg(pal::DIR).add_modifier(Modifier::ITALIC)),
                    "   chords, keys and this machine".fg(pal::TEXT).bold(),
                ]);
                right = Line::from("? again or esc closes ".fg(pal::DIM));
                let all = self.help_lines(body.width as usize);
                self.help_scroll = self.help_scroll.min(all.len().saturating_sub(rows));
                lines = all.into_iter().skip(self.help_scroll).collect();
            }
            Mode::Jump { q, sel, hits, .. } => {
                let top = hits.get(*sel);
                let ghost = top.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let rest = match ghost.get(..q.len()) {
                    Some(start) if start.eq_ignore_ascii_case(q) => ghost[q.len()..].to_string(),
                    _ if ghost.is_empty() => String::new(),
                    _ => format!("  → {ghost}"),
                };
                left = Line::from(vec!["   /".fg(pal::AMBER).bold(), q.clone().bold(), rest.fg(pal::DIM)]);
                right = Line::from(top.map(|p| tilde(p)).unwrap_or_default().fg(pal::DIM));
                if hits.is_empty() {
                    let ready = self.index.ready.load(std::sync::atomic::Ordering::Relaxed);
                    let say = if q.is_empty() { "type part of a folder name" } else if ready { "no match" } else { "still indexing ~" };
                    lines.push(Line::from(format!("   {say}").fg(pal::DIM)));
                }
                for (i, p) in hits.iter().enumerate().take(rows) {
                    let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                    let parent = p.parent().map(tilde).unwrap_or_default();
                    let mark = if i == *sel { " ▎ " } else { "   " };
                    let mut l = Line::from(vec![mark.fg(pal::DIR), "\u{f07b}  ".fg(pal::DIR), name.fg(pal::DIR).bold(), format!("    {parent}").fg(pal::DIM)]);
                    if i == *sel {
                        l = l.style(Style::new().bg(pal::SEL));
                    }
                    lines.push(l);
                }
            }
            Mode::Pick { file, mime, apps, handles, used, filter, sel, current, more } => {
                let name = file.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                left = Line::from(vec!["   open ".fg(pal::TEXT), name.fg(pal::TEXT).bold(), " with".fg(pal::TEXT)]);
                right = if let Some((m, _)) = &self.msg {
                    Line::from(format!("{m} ").fg(pal::AMBER))
                } else if filter.is_empty() {
                    Line::from(format!("{mime} ").fg(pal::DIM))
                } else {
                    Line::from(vec!["search ".fg(pal::DIM), filter.clone().fg(pal::AMBER).bold(), "▏ ".fg(pal::AMBER)])
                };
                let list = pick_rows(apps, *handles, used, filter, *more);
                let name_w = list.iter().filter_map(|r| if let PickRow::App(i) = r { Some(apps[*i].name.chars().count()) } else { None }).max().unwrap_or(0).min(28);
                let start = sel.saturating_sub(rows.saturating_sub(2));
                for (row, item) in list.iter().enumerate().skip(start).take(rows) {
                    let chosen = row == *sel;
                    let mark = if chosen { " ▎ ".fg(pal::DIR) } else { "   ".into() };
                    let mut l = match item {
                        PickRow::Heading(t) => Line::from(Span::styled(format!("   {t}"), Style::new().fg(pal::DIR).add_modifier(Modifier::ITALIC))),
                        PickRow::More(n) => Line::from(vec![mark, "\u{f141}  ".fg(pal::DIM), format!("other apps ({n})").fg(pal::TEXT), "    enter shows them, or type to search".fg(pal::FAINT)]),
                        PickRow::App(i) => {
                            let a = &apps[*i];
                            let icon = if a.terminal { "\u{f489}  " } else { "\u{f2d0}  " };
                            let mut spans = vec![mark, icon.fg(pal::DIR), fit(&a.name, name_w).fg(pal::TEXT).bold(), format!("   {}", a.generic).fg(pal::DIM)];
                            if *i == 0 && *i < *handles {
                                spans.push("   default".fg(pal::DIR));
                            }
                            if current.as_ref() == Some(&a.path) {
                                spans.push("   current".fg(pal::AMBER));
                            }
                            if let Some((_, n)) = used.iter().find(|u| u.0 == *i).filter(|u| u.1 > 0) {
                                spans.push(format!("   used {n}×").fg(pal::DIM));
                            }
                            if a.terminal {
                                spans.push("   terminal".fg(pal::LINK));
                            }
                            Line::from(spans)
                        }
                    };
                    if chosen {
                        l = l.style(Style::new().bg(pal::SEL));
                    }
                    lines.push(l);
                }
                if list.is_empty() {
                    lines.push(Line::from("   nothing matches".fg(pal::DIM)));
                }
            }
        }
        let rw = right.width() as u16 + 1;
        self.head_at = Rect { width: head.width.saturating_sub(rw + 1), ..head };
        f.render_widget(Paragraph::new(left), self.head_at);
        f.render_widget(Paragraph::new(right), Rect { x: head.x + head.width.saturating_sub(rw), width: rw.min(head.width), ..head });
        f.render_widget(Paragraph::new(lines), body);
        f.render_widget(Paragraph::new("─".repeat(rule.width as usize).fg(pal::FAINT)), rule);
        f.render_widget(Paragraph::new(self.footer(foot.width as usize)), foot);
        if let Some(side) = side {
            let side = Rect { y: side.y + 1, height: side.height.saturating_sub(1), ..side };
            let lines = self.preview_lines(side.height.saturating_sub(2) as usize, side.width.saturating_sub(2));
            let title = self.selected().map(|e| {
                let what = if e.dir { format!("{}/", e.name) } else { e.name.clone() };
                Line::from(vec![" ".into(), what.fg(pal::TEXT).bold(), " ".into()])
            });
            let info = self.selected().map(|e| (e.dir, e.path.clone(), e.size, e.mtime));
            let about = info.map(|(dir, path, size, mtime)| {
                let size = if dir { self.folder_size(&path).map_or("…".into(), |(b, _)| human(b)) } else { human(size) };
                Line::from(format!(" {size}  ·  {} ", ago(mtime)).fg(pal::DIM)).right_aligned()
            });
            self.image_area = Rect { x: side.x + 2, y: side.y + 1, width: side.width.saturating_sub(3), height: side.height.saturating_sub(2) };
            let mut block = ratatui::widgets::Block::new()
                .borders(ratatui::widgets::Borders::LEFT | ratatui::widgets::Borders::TOP)
                .border_type(ratatui::widgets::BorderType::Rounded)
                .border_style(Style::new().fg(pal::FAINT));
            if let Some(t) = title {
                block = block.title(t);
            }
            if let Some(a) = about {
                block = block.title(a);
            }
            f.render_widget(Paragraph::new(lines).block(block), side);
        }
    }

    fn head(&self) -> (Line<'static>, Line<'static>) {
        match &self.mode {
            Mode::Rename { text, .. } => (
                Line::from(vec!["   rename to: ".fg(pal::AMBER), text.clone().bold(), "▏".into()]),
                Line::from("enter renames it, esc keeps the name ".fg(pal::DIM)),
            ),
            Mode::Name { text, then } => {
                let after = then.as_ref().map_or("enter makes it".into(), |c| format!("enter makes it and runs {c}"));
                (Line::from(vec!["   new folder: ".fg(pal::AMBER), text.clone().bold(), "▏".into()]), Line::from(format!("{after}, esc cancels ").fg(pal::DIM)))
            }
            Mode::Cmd { text, .. } => {
                let ghost = complete(&self.dir, text).unwrap_or_default();
                (
                    Line::from(vec!["   : ".fg(pal::AMBER).bold(), text.clone().fg(pal::TEXT), ghost.fg(pal::FAINT), "▏".fg(pal::AMBER)]),
                    Line::from(format!("{} ", tilde(&self.dir)).fg(pal::DIM)),
                )
            }
            Mode::Confirm(p) => {
                let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                (Line::from(vec!["   trash ".fg(pal::RED), name.bold(), "?".into()]), Line::from("y moves it to the trash, any other key keeps it ".fg(pal::DIM)))
            }
            _ => (self.crumbs(), self.status()),
        }
    }

    /// Real log lines, then the willow wipes in from the top and dissolves into the listing.
    fn draw_intro(&mut self, f: &mut Frame, t: u128) {
        let ready = self.index.ready.load(std::sync::atomic::Ordering::Relaxed);
        let (places, dirs) = self.index.counts();
        let logs = [
            format!("lealand {}", env!("CARGO_PKG_VERSION")),
            format!("read {}, {} entries", tilde(&self.dir), self.entries.len()),
            format!("{} chords", self.chords.len()),
            if places > 0 { format!("{} places you've been", thousands(places)) } else { "no places yet".into() },
            if ready { format!("{} folders indexed", thousands(dirs)) } else { "indexing ~ in the background".into() },
        ];
        let gone = if t > DISSOLVE_AT { (t - DISSOLVE_AT) as f64 / (INTRO_END - DISSOLVE_AT) as f64 } else { 0.0 };
        let mut lines: Vec<Line> = Vec::new();
        for (i, l) in logs.iter().enumerate().take((t / LOG_STEP) as usize + 1) {
            if noise(i, 99) < gone {
                lines.push(Line::default());
                continue;
            }
            let (mark, color) = if i == 0 { (" \u{f06c} ", pal::TEXT) } else { ("  ✓ ", pal::DIM) };
            lines.push(Line::from(vec![mark.fg(pal::DIR), Span::styled(l.clone(), Style::new().fg(color))]));
        }
        lines.resize(LOG_LINES + 1, Line::default());
        if t >= LOGO_AT {
            let rows = ((t - LOGO_AT) / WIPE_STEP) as usize + 1;
            for (y, row) in logo::LOGO.iter().enumerate().take(rows) {
                let mut spans = vec![Span::raw("  ")];
                for (x, &(c, fg, bg)) in row.iter().enumerate() {
                    if c == ' ' || noise(x, y) < gone {
                        spans.push(Span::raw(" "));
                    } else {
                        let mut st = Style::new().fg(rgb(fg));
                        if let Some(b) = bg {
                            st = st.bg(rgb(b));
                        }
                        spans.push(Span::styled(c.to_string(), st));
                    }
                }
                lines.push(Line::from(spans));
            }
        }
        f.render_widget(Paragraph::new(lines), f.area());
    }

    /// The ? screen: the wordmark with this machine beside it (or under it when it's narrow), then
    /// the chords in groups and the keys, each as a little key cap.
    fn help_lines(&mut self, width: usize) -> Vec<Line<'static>> {
        if let Some(lines) = self.sys_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.sys = Some(lines);
            self.sys_rx = None;
        }
        let info = self.sys.clone().unwrap_or_else(|| vec![Line::from("looking at this machine…".fg(pal::DIM))]);
        let indent = |l: Line<'static>, n: usize| {
            let mut spans = vec![Span::raw(" ".repeat(n))];
            spans.extend(l.spans);
            Line::from(spans)
        };
        let logo: Vec<Line<'static>> = logo::LOGO
            .iter()
            .map(|row| {
                Line::from(
                    row.iter()
                        .map(|&(c, fg, bg)| {
                            let mut st = Style::new().fg(rgb(fg));
                            if let Some(b) = bg {
                                st = st.bg(rgb(b));
                            }
                            Span::styled(c.to_string(), st)
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let logo_w = logo.iter().map(|l| l.width()).max().unwrap_or(0);
        let info_w = info.iter().map(|l| l.width()).max().unwrap_or(0);
        let mut out: Vec<Line<'static>> = Vec::new();
        if width >= 2 + logo_w + 4 + info_w {
            // side by side, the card centred against the logo
            let top = logo.len().saturating_sub(info.len()) / 2;
            for i in 0..logo.len().max(info.len() + top) {
                let mut spans = vec![Span::raw("  ")];
                let l = logo.get(i).cloned().unwrap_or_default();
                let w = l.width();
                spans.extend(l.spans);
                spans.push(Span::raw(" ".repeat(logo_w - w + 4)));
                if let Some(x) = i.checked_sub(top).and_then(|k| info.get(k)) {
                    spans.extend(x.spans.clone());
                }
                out.push(Line::from(spans));
            }
        } else {
            if width >= logo_w + 2 {
                out.extend(logo.into_iter().map(|l| indent(l, 2)));
                out.push(Line::default());
            }
            out.extend(info.into_iter().map(|l| indent(l, 2)));
        }
        out.push(Line::default());

        // chords and keys, in groups laid out as columns
        let cap = |k: &str| Span::styled(format!(" {k} "), Style::new().fg(pal::AMBER).bg(Color::Rgb(0x2a, 0x33, 0x2c)).add_modifier(Modifier::BOLD));
        let mut groups: Vec<(&str, Vec<(String, String)>)> = vec![("open and run", vec![]), ("make and tidy", vec![]), ("lealand", vec![])];
        for c in &self.chords {
            let g = match c.act {
                Action::Mkdir(_) | Action::Trash => 1,
                Action::Quit | Action::Help | Action::Full => 2,
                _ => 0,
            };
            groups[g].1.push((c.keys.clone(), describe(&c.act)));
        }
        groups.insert(
            2,
            (
                "move around",
                [
                    ("← →", "up a folder, or open / run"),
                    ("↑ ↓", "move, ctrl for 5 at a time"),
                    ("pgup pgdn", "a page at a time"),
                    ("backspace", "back to the last folder"),
                    ("/", "jump to any folder"),
                    (":", "cd, or a shell command"),
                    ("D", "to the trash, no questions"),
                    ("enter", "read it, or see the picture"),
                    ("", "↑ ↓ space scroll, n p pictures"),
                    ("", "g G top and end, ctrl d u half a page"),
                    ("", "+ − 0 1 zoom a picture, drag to move"),
                    ("", "drag over text to copy it, y again"),
                    ("", "o opens it in its app, esc back"),
                    ("", "click links, the scrollbar, the keys"),
                    ("mouse", "click, click again, wheel"),
                    ("", "right-click: a menu for that row"),
                    ("", "click a crumb to go up to it"),
                    ("", "side buttons: back, forward"),
                    ("esc esc", "quit, shell stays put"),
                ]
                .iter()
                .map(|(k, d)| (k.to_string(), d.to_string()))
                .collect(),
            ),
        );
        let cols: Vec<Vec<Line<'static>>> = groups
            .into_iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(title, items)| {
                let kw = items.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
                let mut col = vec![Line::from(Span::styled(title.to_string(), Style::new().fg(pal::DIR).add_modifier(Modifier::ITALIC)))];
                for (k, d) in items {
                    col.push(Line::from(vec![cap(&k), Span::raw(" ".repeat(kw - k.chars().count() + 2)), d.fg(pal::TEXT)]));
                }
                col
            })
            .collect();
        // as many columns side by side as fit, then the next row of them
        let mut row: Vec<&Vec<Line<'static>>> = Vec::new();
        let mut used = 2;
        let flush = |row: &mut Vec<&Vec<Line<'static>>>, out: &mut Vec<Line<'static>>| {
            if row.is_empty() {
                return;
            }
            let widths: Vec<usize> = row.iter().map(|c| c.iter().map(|l| l.width()).max().unwrap_or(0) + 4).collect();
            for i in 0..row.iter().map(|c| c.len()).max().unwrap_or(0) {
                let mut spans = vec![Span::raw("  ")];
                for (c, w) in row.iter().zip(&widths) {
                    let l = c.get(i).cloned().unwrap_or_default();
                    let lw = l.width();
                    spans.extend(l.spans);
                    spans.push(Span::raw(" ".repeat(w - lw)));
                }
                out.push(Line::from(spans));
            }
            out.push(Line::default());
            row.clear();
        };
        for c in &cols {
            let w = c.iter().map(|l| l.width()).max().unwrap_or(0) + 4;
            if used + w > width && !row.is_empty() {
                flush(&mut row, &mut out);
                used = 2;
            }
            row.push(c);
            used += w;
        }
        flush(&mut row, &mut out);
        out
    }

    /// While a chord is half typed: the keys that can come next and what they do.
    fn chord_hints(&self) -> Line<'static> {
        let mut spans: Vec<Span<'static>> = vec!["    ".into()];
        for c in self.chords.iter().filter(|c| c.keys.starts_with(&self.pending)) {
            if spans.len() > 1 {
                spans.push("   ·   ".fg(pal::FAINT));
            }
            let rest = &c.keys[self.pending.len()..];
            let key = if rest.is_empty() { "enter".to_string() } else { rest.to_string() };
            spans.push(key.fg(pal::AMBER).bold());
            spans.push(format!("  {}", describe(&c.act)).fg(pal::DIM));
        }
        Line::from(spans)
    }

    /// The quiet line at the bottom: what's here, or the keys for the screen you're on.
    fn footer(&self, width: usize) -> Line<'static> {
        let say = match &self.mode {
            Mode::Jump { .. } => "tab or enter goes  ·  ↑ ↓ picks  ·  esc cancels".to_string(),
            Mode::Cmd { .. } => "cd somewhere, or any shell command here  ·  tab completes  ·  ↑ ↓ earlier ones  ·  esc".to_string(),
            Mode::Pick { .. } => "enter opens and remembers  ·  tab just this once  ·  del forgets the app for this kind of file  ·  esc".to_string(),
            Mode::Menu { .. } => "↑ ↓ and enter, or the letter  ·  esc closes".to_string(),
            Mode::Help => "↑ ↓ scroll  ·  any other key closes  ·  chords in ~/.config/lealand/lealand.csv, settings in lealand.toml".to_string(),
            _ if !self.pending.is_empty() => return self.chord_hints(),
            _ => {
                let folders = self.entries.iter().filter(|e| e.dir).count();
                let hidden = self.entries.iter().filter(|e| e.hidden).count();
                let n = self.entries.len();
                let mut v = Vec::new();
                if let Some(e) = self.selected() {
                    v.push(self.about(e, width));
                }
                v.push(format!("{n} item{}", if n == 1 { "" } else { "s" }));
                if folders > 0 {
                    v.push(format!("{folders} folder{}", if folders == 1 { "" } else { "s" }));
                }
                if hidden > 0 {
                    v.push(format!("{hidden} hidden"));
                }
                if n > self.rows {
                    v.push(format!("{} of {n}", self.sel + 1));
                }
                // the selected item comes first; the folder's counts follow while they fit
                let mut out = v.remove(0);
                for part in v {
                    if 4 + out.width() + 5 + part.width() > width {
                        break;
                    }
                    out = format!("{out}  ·  {part}");
                }
                out
            }
        };
        Line::from(format!("    {say}").fg(pal::FAINT))
    }

    /// The selected file's exact size, or the folder's total and how many files are in it.
    fn about(&self, e: &Entry, width: usize) -> String {
        let name = fit(&format!("{}{}", e.name, if e.dir { "/" } else { "" }), (width / 2).max(40)).trim_end().to_string();
        let size = if e.dir {
            match self.sizes.get(&e.path) {
                Some((Some((b, files)), _)) => format!("{}  ·  {} file{}", exact_size(*b), thousands(*files as usize), if *files == 1 { "" } else { "s" }),
                Some((None, _)) => "no real size".into(),
                None => "counting…".into(),
            }
        } else {
            exact_size(e.size)
        };
        format!("{name}  {size}")
    }

    /// lealand, then the path as ~ › utils › lealand with the folder you're in brightest.
    fn crumb_parts(&self) -> Vec<(String, PathBuf)> {
        crumb_parts(&self.dir, &jump::home())
    }

    fn crumbs(&self) -> Line<'static> {
        crumb_line(self.crumb_parts(), self.hover, git_summary(&self.git))
    }

    /// The crumb a mouse event is over, if it is one you can go up to (not the folder you're in).
    fn crumb_hit(&self, m: &MouseEvent) -> Option<usize> {
        let h = self.head_at;
        if m.row != h.y || m.column < h.x || m.column >= h.x + h.width {
            return None;
        }
        let parts = self.crumb_parts();
        crumb_at(&parts, usize::from(m.column - h.x)).filter(|&i| i + 1 < parts.len())
    }

    fn status(&self) -> Line<'static> {
        if !self.pending.is_empty() {
            return Line::from(format!("{}… ", self.pending).fg(pal::AMBER).bold());
        }
        if self.esc_at.is_some() {
            return Line::from("esc again to leave ".fg(pal::AMBER));
        }
        if let Some((m, _)) = &self.msg {
            return Line::from(format!("{m} ").fg(pal::RED));
        }
        Line::from("? help ".fg(pal::DIM))
    }

    /// Widest name (with its link target) and widest flags in this folder, so columns sit right
    /// after the names like eza instead of across the whole terminal.
    fn widths(&mut self) -> (usize, usize) {
        if let Some(w) = self.widths {
            return w;
        }
        let mut w = (0, 0);
        for e in &self.entries {
            let link = e.link.as_ref().map_or(0, |t| 3 + t.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>());
            let slash = usize::from(e.dir);
            w.0 = w.0.max(e.name.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + link + slash);
            w.1 = w.1.max(e.flags.chars().count());
        }
        self.widths = Some(w);
        w
    }

    fn row(&mut self, i: usize, name_w: usize) -> Line<'static> {
        let flags = self.entries[i].flags.clone();
        let size = {
            let e = &self.entries[i];
            if e.dir {
                // the item count until the walk says how big it is
                let p = e.path.clone();
                match self.folder_size(&p) {
                    Some((b, files)) if files > 0 => human(b),
                    _ => self.count(&p), // still counting, or no files in it ("empty", "2 items")
                }
            } else {
                human(e.size)
            }
        };
        let e = &self.entries[i];
        let git = self.git.get(&e.name).copied();
        let base = if e.hidden {
            Style::new().fg(pal::FAINT)
        } else if e.dir {
            Style::new().fg(pal::DIR).add_modifier(Modifier::BOLD)
        } else if e.link.is_some() {
            Style::new().fg(pal::LINK)
        } else if e.exec {
            Style::new().fg(pal::LEAF)
        } else {
            Style::new().fg(pal::TEXT)
        };
        let mut name = e.name.clone();
        if e.dir {
            name.push('/');
        }
        if let Some(t) = &e.link {
            name += &format!(" → {t}");
        }
        let dim = Style::new().fg(pal::FAINT);
        let (gc, gs) = match git {
            Some('?') => ("?", Style::new().fg(pal::LILAC)),
            Some('D') => ("D", Style::new().fg(pal::RED)),
            Some('A') => ("A", Style::new().fg(pal::LEAF)),
            Some(c) => (if c == 'M' { "M" } else { "~" }, Style::new().fg(pal::ROSE)),
            None => (" ", dim),
        };
        let selected = i == self.sel;
        let mut l = Line::from(vec![
            Span::raw(" "),
            Span::styled(if selected { "▎ " } else { "  " }, Style::new().fg(pal::DIR)),
            Span::styled(format!("{}  ", icons::icon(&e.name, e.dir, e.link.is_some(), e.exec, selected)), base.remove_modifier(Modifier::BOLD)),
            Span::styled(fit(&name, name_w), base),
            Span::styled(format!("    {size:>9}"), dim),
            Span::styled(format!("    {:<9}", ago(e.mtime)), dim),
            Span::styled(format!("   {gc}"), gs),
            Span::styled(format!("  {flags}"), Style::new().fg(pal::AMBER)),
        ]);
        if selected {
            l = l.style(Style::new().bg(pal::SEL));
        }
        l
    }

    /// The fullscreen preview pane: made on the previewer's thread once the cursor has rested on
    /// something for a moment, and kept for when it comes back.
    fn preview_lines(&mut self, n: usize, width: u16) -> Vec<Line<'static>> {
        let Some(path) = self.selected().map(|e| e.path.clone()) else { return Vec::new() };
        if self.previews.0 != width {
            self.previews = (width, HashMap::new(), Default::default());
        }
        let have = self.previews.1.get(&path);
        if let Some(lines) = have {
            return lines.clone();
        }
        match &mut self.preview_want {
            Some((p, at, asked)) if *p == path => {
                if !*asked && at.elapsed() >= Duration::from_millis(60) {
                    *asked = true;
                    self.previewer.ask(&path, n, width, self.cfg.hidden);
                }
            }
            _ => self.preview_want = Some((path, Instant::now(), false)),
        }
        vec![Line::from(" …".fg(pal::FAINT))]
    }
}

/// The logo's colours, used everywhere.
mod pal {
    use ratatui::style::Color::{self, Rgb};
    pub const TEXT: Color = Rgb(0xe8, 0xe1, 0xcf); // cream, like the wordmark
    pub const DIR: Color = Rgb(0x9e, 0xd3, 0x8a); // willow
    pub const LEAF: Color = Rgb(0xc8, 0xe0, 0x7c); // young leaf, for things that run
    pub const LINK: Color = Rgb(0x7b, 0xc4, 0xb8);
    pub const DIM: Color = Rgb(0x86, 0x94, 0x82); // sage
    pub const FAINT: Color = Rgb(0x5d, 0x66, 0x5a);
    pub const AMBER: Color = Rgb(0xe0, 0xa8, 0x5c);
    pub const ROSE: Color = Rgb(0xe0, 0x8a, 0x9a);
    pub const LILAC: Color = Rgb(0xb7, 0x9f, 0xd9);
    pub const RED: Color = Rgb(0xe0, 0x6c, 0x6c);
    pub const SEL: Color = Rgb(0x22, 0x30, 0x25); // the selected row
    pub const GUTTER: Color = Rgb(0x3a, 0x43, 0x3b); // the bar between line numbers and code
    pub const PICK: Color = Rgb(0x3a, 0x4d, 0x3e); // text selected with the mouse
}

/// Launch animation, in ms: log lines, then the wordmark wipes in, holds, dissolves, and the
/// listing's rows come in one after another.
const LOG_STEP: u128 = 30;
const LOGO_AT: u128 = 160;
const WIPE_STEP: u128 = 16;
const DISSOLVE_AT: u128 = 760;
const INTRO_END: u128 = 1060;
const ROW_STEP: u128 = 14;
const LOG_LINES: usize = 5;
/// Goodbye, the opening in reverse: rows fold away from the bottom up until FOLD_ROWS, then the
/// rule shrinks to its middle and the header fades, until OUTRO_END.
const FOLD_ROWS: u128 = 160;
const OUTRO_END: u128 = 300;
/// Rows around the list: a blank line, the header, the rule, then a blank line and the footer.
const CHROME: u16 = 5;
/// Columns around the name in a row: margin, marker, gap, icon, 2, then 4 before the size (9),
/// 4 before the date (9), 3 before git (1) and 2 before the flags.
const ROW_FIXED: usize = 38;
/// The header: the logo before the first breadcrumb, and what goes between them.
const CRUMB_LOGO: [&str; 3] = ["   \u{f06c} ", "lealand", "   "];
const CRUMB_SEP: &str = " › ";


fn rgb(v: u32) -> Color {
    Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Fixed per-cell noise in 0..1, for the dissolve.
fn noise(x: usize, y: usize) -> f64 {
    let h = (x as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (y as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    (h >> 40) as f64 / (1u64 << 24) as f64
}

/// The goodbye: the rows fold up from the bottom, then the rule draws in to its middle and the
/// header fades out. The view is a blank line, the header, the rule, the rows and the footer.
fn fold(f: &mut Frame, t: u128) {
    let area = f.area();
    let buf = f.buffer_mut();
    let (top, bottom) = (area.top(), area.bottom());
    let below_rule = top + 3;
    // rows and footer, cleared from the bottom up
    let rows = bottom.saturating_sub(below_rule) as u128;
    let gone = (rows * t.min(FOLD_ROWS) / FOLD_ROWS) as u16;
    for y in bottom.saturating_sub(gone)..bottom {
        for x in area.left()..area.right() {
            buf[(x, y)].reset();
        }
    }
    if t <= FOLD_ROWS {
        return;
    }
    let k = ((t - FOLD_ROWS) as f64 / (OUTRO_END - FOLD_ROWS) as f64).min(1.0);
    // the rule keeps a shrinking piece in its middle
    let rule_y = top + 2;
    if rule_y < bottom {
        // where the rule actually is: the view can be narrower than the terminal
        let drawn: Vec<u16> = (area.left()..area.right()).filter(|&x| buf[(x, rule_y)].symbol() == "─").collect();
        let (l, r) = (*drawn.first().unwrap_or(&area.left()), *drawn.last().unwrap_or(&area.left()));
        let mid = (l + r) / 2;
        let half = (((r - l) / 2) as f64 * (1.0 - k)) as u16;
        for x in area.left()..area.right() {
            if x < mid.saturating_sub(half) || x > mid + half {
                buf[(x, rule_y)].reset();
            }
        }
    }
    // the header goes grey, then goes
    let head_y = top + 1;
    if head_y < bottom {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, head_y)];
            if k > 0.75 {
                cell.reset();
            } else if k > 0.3 {
                cell.set_fg(pal::FAINT).set_bg(Color::Reset);
            }
        }
    }
}

/// 4.2M · 4,404,019 bytes, or just 512 bytes when that's all it is.
fn exact_size(n: u64) -> String {
    let bytes = format!("{} byte{}", thousands(n as usize), if n == 1 { "" } else { "s" });
    if n < 1000 { bytes } else { format!("{}  ·  {bytes}", human(n)) }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

enum PickRow {
    Heading(String),
    App(usize),
    More(usize),
}

/// The picker's rows: the apps you've used for this kind of file, then the apps made for it,
/// then the rest folded into one row until you open it or search.
fn pick_rows(apps: &[apps::App], handles: usize, used: &[(usize, usize)], filter: &str, more: bool) -> Vec<PickRow> {
    let f = filter.to_lowercase();
    let hit = |i: &usize| {
        let a = &apps[*i];
        let name = a.name.to_lowercase();
        let initials: String = name.split_whitespace().filter_map(|w| w.chars().next()).collect();
        let command = a.exec.split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("").to_lowercase();
        f.is_empty() || name.contains(&f) || initials.starts_with(&f) || command.starts_with(&f) || a.generic.to_lowercase().contains(&f)
    };
    // when searching, names that start with it (or whose initials or command do) come first
    let rank = |i: &usize| {
        let a = &apps[*i];
        let name = a.name.to_lowercase();
        let initials: String = name.split_whitespace().filter_map(|w| w.chars().next()).collect();
        !(name.starts_with(&f) || initials.starts_with(&f) || a.exec.to_lowercase().starts_with(&f))
    };
    let is_used = |i: &usize| used.iter().any(|u| u.0 == *i);
    let mut yours: Vec<usize> = used.iter().map(|u| u.0).filter(hit).collect();
    let mut mine: Vec<usize> = (0..handles).filter(|i| !is_used(i)).filter(hit).collect();
    let mut rest: Vec<usize> = (handles..apps.len()).filter(|i| !is_used(i)).filter(hit).collect();
    if !f.is_empty() {
        yours.sort_by_key(rank);
        mine.sort_by_key(rank);
        rest.sort_by_key(rank);
    }
    let mut rows = Vec::new();
    if !yours.is_empty() {
        rows.push(PickRow::Heading("you use".into()));
        rows.extend(yours.into_iter().map(PickRow::App));
    }
    if !mine.is_empty() {
        rows.push(PickRow::Heading("made for this kind of file".into()));
        rows.extend(mine.into_iter().map(PickRow::App));
    }
    if !rest.is_empty() {
        if more || !f.is_empty() {
            rows.push(PickRow::Heading("other apps".into()));
            rows.extend(rest.into_iter().map(PickRow::App));
        } else {
            rows.push(PickRow::More(rest.len()));
        }
    }
    rows
}

fn first_choice(rows: &[PickRow]) -> usize {
    rows.iter().position(|r| !matches!(r, PickRow::Heading(_))).unwrap_or(0)
}

fn describe(a: &Action) -> String {
    match a {
        Action::Quit => "quit and cd here".into(),
        Action::Help => "this list".into(),
        Action::Full => "fullscreen with a preview, on and off".into(),
        Action::OpenWith => "pick the app for this kind of file again".into(),
        Action::Mkdir(None) => "make a folder here".into(),
        Action::Mkdir(Some(c)) => format!("make a folder, cd into it and run {}", friendly(c)),
        Action::Trash => "move to the trash (asks first)".into(),
        Action::Exit(c) => format!("quit, cd here and run {}", friendly(c)),
        Action::Spawn(c) => format!("open {} here", friendly(c)),
    }
}

/// "dolphin ." reads better as Dolphin; anything unknown is shown as typed.
fn friendly(cmd: &str) -> String {
    let first = cmd.split_whitespace().next().unwrap_or("");
    let name = match first {
        "claude" => "Claude Code",
        "dolphin" => "Dolphin",
        "open" if cmd == "open ." => "Finder",
        "open" if cmd.contains("Ghostty") => "a new Ghostty window",
        "code" => "VS Code",
        "ghostty" if cmd.contains("+new-tab") => "a new Ghostty tab",
        "ghostty" => "Ghostty",
        "konsole" => "Konsole",
        "kate" => "Kate",
        "lazygit" => "lazygit",
        _ => return format!("`{cmd}`"),
    };
    name.into()
}

/// The rest of a folder name for the last word typed after `cd `, if one starts that way.
fn complete(dir: &Path, text: &str) -> Option<String> {
    let arg = text.strip_prefix("cd ")?;
    let (base, part) = match arg.rfind('/') {
        Some(i) => (&arg[..=i], &arg[i + 1..]),
        None => ("", arg),
    };
    let root = match base.strip_prefix("~/") {
        Some(rest) => jump::home().join(rest),
        None if base.starts_with('/') => PathBuf::from(base),
        None => dir.join(base),
    };
    let lower = part.to_lowercase();
    let mut names: Vec<String> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_lowercase().starts_with(&lower) && (part.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort_by(|a, b| scan::natural(a, b));
    let name = names.first()?;
    Some(format!("{}/", &name[part.len()..])).filter(|s| s != "/" || !part.is_empty())
}

fn history_file() -> PathBuf {
    env::var_os("XDG_DATA_HOME").map_or_else(|| jump::home().join(".local/share"), PathBuf::from).join("lealand/history")
}

fn history() -> Vec<String> {
    fs::read_to_string(history_file()).unwrap_or_default().lines().map(String::from).collect()
}

fn remember_command(line: &str) {
    let mut h = history();
    h.retain(|l| l != line);
    h.push(line.to_string());
    let keep = h.len().saturating_sub(200);
    let _ = fs::write(history_file(), h[keep..].join("\n") + "\n");
}

/// The chords from lealand.csv, one row each: keys, action, command.
fn load_chords() -> (Vec<Chord>, Option<String>) {
    let (mut v, mut err): (Vec<Chord>, _) = (Vec::new(), None);
    for (keys, kind, rest) in config::chord_rows() {
        v.retain(|c| c.keys != keys);
        let act = match kind.as_str() {
            "quit" => Action::Quit,
            "help" => Action::Help,
            "full" => Action::Full,
            "open-with" => Action::OpenWith,
            "mkdir" => Action::Mkdir(None),
            "mkdir-exit" => Action::Mkdir(Some(rest)),
            "trash" => Action::Trash,
            "exit" => Action::Exit(rest),
            "spawn" => Action::Spawn(config::native_command(&rest)),
            "none" => continue,
            _ => {
                err = Some(format!("lealand.csv: {keys} has an action I don't know, {kind:?}"));
                continue;
            }
        };
        v.push(Chord { keys, act });
    }
    (v, err)
}

fn git_status(dir: PathBuf) -> mpsc::Receiver<(PathBuf, HashMap<String, char>)> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let git = |args: &[&str]| {
            let o = Command::new("git").arg("-C").arg(&dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
            o.status.success().then_some(o.stdout)
        };
        let Some(prefix) = git(&["rev-parse", "--show-prefix"]) else { return };
        let prefix = String::from_utf8_lossy(&prefix).trim_end().to_string();
        let Some(out) = git(&["status", "--porcelain=v1", "-z", "--no-renames", "--", "."]) else { return };
        let mut map = HashMap::new();
        for rec in out.split(|&b| b == 0).filter(|r| r.len() > 3) {
            let (x, y) = (rec[0] as char, rec[1] as char);
            let path = String::from_utf8_lossy(&rec[3..]);
            let Some(rel) = path.strip_prefix(prefix.as_str()) else { continue };
            let c = if x == '?' { '?' } else if y != ' ' { y } else { x };
            map.entry(rel.split('/').next().unwrap_or("").to_string()).and_modify(|o: &mut char| if *o == '?' { *o = c }).or_insert(c);
        }
        let _ = tx.send((dir, map));
    });
    rx
}

fn git_summary(git: &HashMap<String, char>) -> Span<'static> {
    if git.is_empty() { "".into() } else { format!("   {} changed", git.len()).fg(pal::ROSE) }
}

/// Runs something in its own session with no terminal, so it can't scribble on the view or die with it.
fn detach(mut c: Command) -> io::Result<()> {
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop)
}

/// Each breadcrumb's name and the folder it stands for: ~ (or / outside home), then each folder
/// down to `dir`.
fn crumb_parts(dir: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    let (mut at, rest) = match dir.strip_prefix(home) {
        Ok(rest) => (home.to_path_buf(), rest),
        Err(_) => (PathBuf::from("/"), dir.strip_prefix("/").unwrap_or(dir)),
    };
    let mut parts = vec![(if at == home { "~" } else { "/" }.to_string(), at.clone())];
    for c in rest.components() {
        at.push(c);
        parts.push((c.as_os_str().to_string_lossy().into_owned(), at.clone()));
    }
    parts
}

/// The header: the logo, then the crumbs. The one under the pointer is underlined.
fn crumb_line(parts: Vec<(String, PathBuf)>, hover: Option<usize>, git: Span<'static>) -> Line<'static> {
    let mut spans = vec![
        Span::styled(CRUMB_LOGO[0], Style::new().fg(pal::DIR)),
        Span::styled(CRUMB_LOGO[1], Style::new().fg(pal::DIR).add_modifier(Modifier::ITALIC)),
        Span::raw(CRUMB_LOGO[2]),
    ];
    let last = parts.len().saturating_sub(1);
    for (i, (p, _)) in parts.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(CRUMB_SEP, Style::new().fg(pal::FAINT)));
        }
        let style = if i == last {
            Style::new().fg(pal::TEXT).bold()
        } else if hover == Some(i) {
            Style::new().fg(pal::TEXT).underlined()
        } else {
            Style::new().fg(pal::DIM)
        };
        spans.push(Span::styled(p, style));
    }
    spans.push(git);
    Line::from(spans)
}

/// Which crumb is at column `x` of the header (as laid out by crumb_line), if any.
fn crumb_at(parts: &[(String, PathBuf)], x: usize) -> Option<usize> {
    let mut at: usize = CRUMB_LOGO.iter().map(|s| s.width()).sum();
    for (i, (name, _)) in parts.iter().enumerate() {
        let w = name.width();
        if (at..at + w).contains(&x) {
            return Some(i);
        }
        at += w + CRUMB_SEP.width();
    }
    None
}

/// Takes the newest place off a back or forward list that is worth going to: one that is still
/// a folder and isn't where you are now. Dead ones are dropped on the way.
fn pop_live(stack: &mut Vec<PathBuf>, here: &Path) -> Option<PathBuf> {
    while let Some(p) = stack.pop() {
        if p != here && p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn is_markdown(p: &Path) -> bool {
    p.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

/// Biggest file the viewer reads; bigger text goes to its app.
const VIEW_MAX: u64 = 4 << 20;

/// Whether the viewer can show this file: markdown, a picture this terminal can draw, or text.
fn viewable(p: &Path, size: u64) -> bool {
    if preview::is_image(p) {
        return preview::can_draw_images();
    }
    if size > VIEW_MAX {
        return false;
    }
    is_markdown(p) || {
        let mut buf = vec![0; 8192];
        let got = File::open(p).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
        !buf[..got].contains(&0) // empty files count as text
    }
}

/// What the right-click menu offers for a folder, or a file (with View when the viewer can show it).
fn menu_items(dir: bool, viewable: bool) -> Vec<Item> {
    match (dir, viewable) {
        (true, _) => vec![Item::Open, Item::Rename, Item::CopyPath, Item::Trash],
        (false, true) => vec![Item::View, Item::Open, Item::OpenWith, Item::Rename, Item::CopyPath, Item::Trash],
        (false, false) => vec![Item::Open, Item::OpenWith, Item::Rename, Item::CopyPath, Item::Trash],
    }
}

/// A pan step: a fifth of what shows, as a fraction of the picture.
fn a_fraction(shown: f64) -> f64 {
    (shown / 5.0).min(0.5)
}

/// Where a `w` by `h` menu goes for a click at `at`: just below and right of it, or above it
/// when there's no room below, and always inside `area`.
fn menu_rect(at: (u16, u16), w: u16, h: u16, area: Rect) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let x = at.0.min(area.x + area.width - w);
    let below = at.1 + 1;
    let y = if below + h <= area.y + area.height { below } else { at.1.saturating_sub(h).max(area.y) };
    Rect { x, y, width: w, height: h }
}

/// Tallest a picture in markdown gets, in rows.
const PICTURE_ROWS: u16 = 40;

/// A terminal cell's size in pixels (a guess when the terminal won't say).
fn cell_px() -> (f64, f64) {
    terminal::window_size()
        .ok()
        .filter(|s| s.width > 0 && s.columns > 0 && s.height > 0 && s.rows > 0)
        .map_or((10.0, 20.0), |s| (s.width as f64 / s.columns as f64, s.height as f64 / s.rows as f64))
}

/// A `w` by `h` pixel picture in cells: as wide as it is (never blown up) up to `avail`
/// columns, at most `max_rows` tall, keeping its shape.
fn fit_cells(w: u32, h: u32, avail: usize, cw: f64, ch: f64, max_rows: u16) -> (u16, u16) {
    let (w, h) = (w.max(1) as f64, h.max(1) as f64);
    let mut cols = (w / cw).ceil().min(avail as f64).max(1.0);
    let mut rows = (h * cols * cw / w / ch).round().max(1.0);
    if rows > max_rows as f64 {
        rows = max_rows as f64;
        cols = (w * rows * ch / h / cw).round().clamp(1.0, avail as f64);
    }
    (cols as u16, rows as u16)
}

/// The local picture a markdown image link in `base` points at, if it is one. Links to the web
/// are left as their alt text.
fn picture_path(url: &str, base: &Path) -> Option<PathBuf> {
    local_path(url, base).filter(|p| p.is_file() && preview::is_image(p))
}

/// Where a link in a document points on this machine: relative to the document's folder,
/// absolute, or file://, with %20 and the like decoded and any #anchor dropped. None for web
/// links and for things that aren't there.
fn local_path(url: &str, base: &Path) -> Option<PathBuf> {
    let url = url.trim();
    if url.is_empty() || url.contains("://") && !url.starts_with("file://") || url.starts_with("data:") {
        return None;
    }
    let url = url.strip_prefix("file://").unwrap_or(url);
    let url = url.split(['?', '#']).next().unwrap_or_default();
    // %20 and friends, as browsers read them
    let mut bytes = Vec::new();
    let mut it = url.bytes();
    while let Some(b) = it.next() {
        if b == b'%' {
            let hex: Vec<u8> = it.clone().take(2).collect();
            if let Some(v) = std::str::from_utf8(&hex).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                bytes.push(v);
                it.nth(1);
                continue;
            }
        }
        bytes.push(b);
    }
    let path = PathBuf::from(String::from_utf8(bytes).ok()?);
    let full = if path.is_absolute() { path } else { base.join(path) };
    fs::canonicalize(full).ok()
}

/// Where the scrollbar's thumb is, and how long it is, for `rows` of `len` lines scrolled down
/// `scroll`.
fn thumb(rows: usize, len: usize, scroll: usize) -> (usize, usize) {
    if len <= rows {
        return (0, rows);
    }
    let size = (rows * rows / len).clamp(1, rows);
    let room = rows - size;
    ((((scroll * room) as f64 / (len - rows) as f64).round() as usize).min(room), size)
}

/// How far down to scroll so the thumb is centred on row `y` of the scrollbar.
fn scroll_for(y: usize, rows: usize, len: usize) -> usize {
    if len <= rows {
        return 0;
    }
    let size = (rows * rows / len).clamp(1, rows);
    let room = (rows - size).max(1);
    let top = y.saturating_sub(size / 2).min(room);
    ((top as f64 * (len - rows) as f64 / room as f64).round() as usize).min(len - rows)
}

/// Which part of a picture `rows` tall at `line` shows with the page scrolled to `scroll` and
/// `height` rows on screen: rows cut off its top, rows showing, and the screen row it starts at.
fn visible(line: usize, rows: u16, scroll: usize, height: usize) -> Option<(u16, u16, usize)> {
    let (start, end) = (line.max(scroll), (line + rows as usize).min(scroll + height));
    (start < end).then(|| ((start - line) as u16, (end - start) as u16, start - scroll))
}

/// The next (or previous) index after `from` whose flag is set.
fn neighbour(flags: &[bool], from: usize, forward: bool) -> Option<usize> {
    if forward {
        (from + 1..flags.len()).find(|&i| flags[i])
    } else {
        (0..from.min(flags.len())).rev().find(|&i| flags[i])
    }
}

fn tilde(p: &Path) -> String {
    let home = jump::home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

fn fit(s: &str, w: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let total: usize = s.chars().map(|c| c.width().unwrap_or(0)).sum();
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if total > w && used + cw >= w {
            out.push('…');
            used += 1;
            break;
        }
        out.push(c);
        used += cw;
    }
    out + &" ".repeat(w.saturating_sub(used))
}

fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["", "k", "M", "G", "T"];
    let (mut f, mut i) = (n as f64, 0);
    while f >= 1000.0 && i < 4 {
        f /= 1024.0;
        i += 1;
    }
    match i {
        0 => n.to_string(),
        _ if f < 10.0 => format!("{f:.1}{}", UNITS[i]),
        _ => format!("{f:.0}{}", UNITS[i]),
    }
}

fn ago(t: Option<SystemTime>) -> String {
    let Some(s) = t.and_then(|t| t.elapsed().ok()).map(|d| d.as_secs()) else { return String::new() };
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        86400..172800 => "yesterday".into(),
        172800..2592000 => format!("{}d ago", s / 86400),
        2592000..31536000 => format!("{}mo ago", s / 2592000),
        _ => format!("{}y ago", s / 31536000),
    }
}

/// The top hit when its name is the whole of `q`, and whether no longer name among the hits starts with `q`.
fn exact(q: &str, hits: &[PathBuf]) -> Option<(PathBuf, bool)> {
    let q = q.to_lowercase();
    let q = q.trim_start_matches('.');
    let name = |p: &PathBuf| p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase().trim_start_matches('.').to_string());
    let top = hits.first().filter(|p| !q.is_empty() && name(p) == q)?;
    // the same name deeper down doesn't count: the top one is the one you meant
    let unique = !hits[1..].iter().any(|p| name(p).len() > q.len() && name(p).starts_with(q));
    Some((top.clone(), unique))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(parts: &[(String, PathBuf)]) -> Vec<&str> {
        parts.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn crumbs_under_home() {
        let home = Path::new("/home/me");
        let parts = crumb_parts(Path::new("/home/me/utils/lealand"), home);
        assert_eq!(names(&parts), ["~", "utils", "lealand"]);
        assert_eq!(parts[0].1, home);
        assert_eq!(parts[1].1, Path::new("/home/me/utils"));
        assert_eq!(parts[2].1, Path::new("/home/me/utils/lealand"));
        assert_eq!(names(&crumb_parts(home, home)), ["~"]);
    }

    #[test]
    fn crumbs_outside_home() {
        let home = Path::new("/home/me");
        let parts = crumb_parts(Path::new("/etc/systemd"), home);
        assert_eq!(names(&parts), ["/", "etc", "systemd"]);
        assert_eq!(parts[1].1, Path::new("/etc"));
        assert_eq!(names(&crumb_parts(Path::new("/"), home)), ["/"]);
        // a sibling that only shares a prefix with home isn't in it
        assert_eq!(names(&crumb_parts(Path::new("/home/me2"), home)), ["/", "home", "me2"]);
        assert_eq!(names(&crumb_parts(Path::new("/home"), home)), ["/", "home"]);
    }

    /// crumb_at must agree with what crumb_line draws, column for column.
    #[test]
    fn clicks_land_on_the_drawn_crumbs() {
        let home = Path::new("/home/me");
        for dir in ["/home/me/a/日本語/c", "/home/me", "/", "/usr/local/share"] {
            let parts = crumb_parts(Path::new(dir), home);
            let line = crumb_line(parts.clone(), None, Span::raw(" +3"));
            let mut x = 0;
            for (s, span) in line.spans.iter().enumerate() {
                let crumb = s.checked_sub(CRUMB_LOGO.len()).filter(|k| k % 2 == 0).map(|k| k / 2).filter(|&i| i < parts.len());
                for col in x..x + span.width() {
                    assert_eq!(crumb_at(&parts, col), crumb, "{dir} column {col}");
                }
                x += span.width();
            }
            assert_eq!(crumb_at(&parts, x + 5), None);
        }
    }

    #[test]
    fn picture_stepping() {
        let pics = [true, false, true, false, false, true];
        assert_eq!(neighbour(&pics, 0, true), Some(2));
        assert_eq!(neighbour(&pics, 2, true), Some(5));
        assert_eq!(neighbour(&pics, 5, true), None);
        assert_eq!(neighbour(&pics, 5, false), Some(2));
        assert_eq!(neighbour(&pics, 0, false), None);
        assert_eq!(neighbour(&pics, 99, false), Some(5)); // a cursor past the end still finds one
        assert_eq!(neighbour(&[], 0, true), None);
    }

    #[test]
    fn what_the_viewer_opens() {
        let root = env::temp_dir().join(format!("lealand-view-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let (md, txt, bin, empty) = (root.join("a.MD"), root.join("b.conf"), root.join("c.bin"), root.join("d"));
        fs::write(&md, "# hi").unwrap();
        fs::write(&txt, "x = 1\n").unwrap();
        fs::write(&bin, [0x7f, b'E', b'L', b'F', 0, 1, 2]).unwrap();
        fs::write(&empty, "").unwrap();
        assert!(is_markdown(&md));
        assert!(viewable(&md, 4));
        assert!(viewable(&txt, 6));
        assert!(viewable(&empty, 0));
        assert!(!viewable(&bin, 7));
        assert!(!viewable(&txt, VIEW_MAX + 1)); // too big to read here
        assert_eq!(markdown::render(&fs::read_to_string(&md).unwrap(), 40).len(), 2); // the heading and the rule under it
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn menu_offers_the_right_things() {
        assert_eq!(menu_items(true, false), [Item::Open, Item::Rename, Item::CopyPath, Item::Trash]);
        assert_eq!(menu_items(false, true)[0], Item::View);
        assert!(!menu_items(false, false).contains(&Item::View));
        // every item's key is different, so a letter always means one thing
        let keys: Vec<char> = menu_items(false, true).iter().map(|i| i.label().0).collect();
        assert!(keys.iter().all(|k| keys.iter().filter(|o| *o == k).count() == 1));
    }

    #[test]
    fn menu_stays_on_screen() {
        let area = Rect { x: 0, y: 10, width: 80, height: 12 };
        // room below: just under the click
        assert_eq!(menu_rect((5, 11), 20, 8, area), Rect { x: 5, y: 12, width: 20, height: 8 });
        // near the bottom: above the click instead
        assert_eq!(menu_rect((5, 20), 20, 8, area), Rect { x: 5, y: 12, width: 20, height: 8 });
        // near the right edge: pulled left
        assert_eq!(menu_rect((75, 11), 20, 8, area).x, 60);
        // taller than the view: squeezed into it
        let r = menu_rect((5, 15), 20, 30, area);
        assert!(r.y >= area.y && r.y + r.height <= area.y + area.height);
    }

    #[test]
    fn pictures_fit_in_cells() {
        // 640 × 350 at 10 × 20 pixel cells: its own size, 64 × 18 (17.5 rounds up)
        assert_eq!(fit_cells(640, 350, 100, 10.0, 20.0, 40), (64, 18));
        // narrower page: scaled down, keeping its shape
        assert_eq!(fit_cells(640, 350, 32, 10.0, 20.0, 40), (32, 9));
        // a tall one stops at the most rows, and narrows to keep its shape
        assert_eq!(fit_cells(100, 2000, 100, 10.0, 20.0, 40), (4, 40));
        // never nothing
        assert_eq!(fit_cells(1, 1, 100, 10.0, 20.0, 40), (1, 1));
    }

    #[test]
    fn only_the_part_on_screen_shows() {
        // a 10-row picture at line 5, 20 rows on screen
        assert_eq!(visible(5, 10, 0, 20), Some((0, 10, 5))); // all of it
        assert_eq!(visible(5, 10, 8, 20), Some((3, 7, 0))); // top 3 rows scrolled off
        assert_eq!(visible(5, 10, 0, 8), Some((0, 3, 5))); // bottom cut by the screen's edge
        assert_eq!(visible(5, 10, 15, 20), None); // scrolled past
        assert_eq!(visible(30, 10, 0, 20), None); // not reached yet
    }

    #[test]
    fn picture_links() {
        let root = env::temp_dir().join(format!("lealand-pics-{}", std::process::id()));
        fs::create_dir_all(root.join("img")).unwrap();
        fs::write(root.join("img/a b.png"), b"x").unwrap();
        fs::write(root.join("notes.txt"), b"x").unwrap();
        let want = fs::canonicalize(root.join("img/a b.png")).ok();
        assert_eq!(picture_path("img/a b.png", &root), want);
        assert_eq!(picture_path("img/a%20b.png?raw=1", &root), want);
        assert_eq!(picture_path(&format!("file://{}/img/a b.png", root.display()), Path::new("/")), want);
        assert_eq!(picture_path("./img/../img/a b.png", &root), want);
        assert_eq!(picture_path("https://example.com/a.png", &root), None);
        assert_eq!(picture_path("data:image/png;base64,AAAA", &root), None);
        assert_eq!(picture_path("notes.txt", &root), None); // not a picture
        assert_eq!(picture_path("missing.png", &root), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(exact_size(512), "512 bytes");
        assert_eq!(exact_size(4_404_019), "4.2M  ·  4,404,019 bytes");
    }

    #[test]
    fn scrollbar_maths() {
        assert_eq!(thumb(10, 5, 0), (0, 10));
        assert_eq!(thumb(10, 100, 0), (0, 1));
        assert_eq!(thumb(10, 100, 90), (9, 1));
        assert_eq!(thumb(10, 20, 5), (3, 5)); // half the lines show, half way down
        assert_eq!(scroll_for(0, 10, 100), 0);
        assert_eq!(scroll_for(9, 10, 100), 90);
        assert_eq!(scroll_for(99, 10, 100), 90);
        // a click puts the thumb there, and the thumb drawn for that scroll is back under it
        for y in 0..10 {
            let s = scroll_for(y, 10, 100);
            assert_eq!(thumb(10, 100, s).0, y);
        }
    }

    #[test]
    fn links_resolve_to_files_here() {
        let root = std::env::temp_dir().join(format!("lealand-links-{}", std::process::id()));
        fs::create_dir_all(root.join("docs dir")).unwrap();
        fs::write(root.join("docs dir/b.md"), "# B\n").unwrap();
        let canon = fs::canonicalize(root.join("docs dir/b.md")).unwrap();
        assert_eq!(local_path("docs%20dir/b.md#b", &root), Some(canon.clone()));
        assert_eq!(local_path(&format!("file://{}", canon.display()), Path::new("/")), Some(canon));
        assert_eq!(local_path("https://example.com/b.md", &root), None);
        assert_eq!(local_path("missing.md", &root), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn history_skips_dead_and_current_folders() {
        let root = env::temp_dir().join(format!("lealand-test-{}", std::process::id()));
        let (a, b, gone) = (root.join("a"), root.join("b"), root.join("gone"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let mut stack = vec![a.clone(), b.clone(), gone.clone(), b.clone()];
        // b is where we are and gone was deleted, so all three on top are dropped to reach a
        assert_eq!(pop_live(&mut stack, &b), Some(a.clone()));
        assert!(stack.is_empty());
        let mut stack = vec![a.clone(), gone];
        assert_eq!(pop_live(&mut stack, &b), Some(a));
        assert_eq!(pop_live(&mut stack, &b), None);
        let _ = fs::remove_dir_all(&root);
    }
}
