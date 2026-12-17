//! lealand (the `ll` command): an eza-style listing you can walk around in, drawn inline under the prompt.
//! It prints where you ended up (and maybe a command) on stdout; the zsh `ll` function cds and runs it.

mod apps;
mod code;
mod config;
mod draw;
mod icons;
mod jump;
mod listing;
mod logo;
mod markdown;
mod opens;
mod pictures;
mod platform;
mod preview;
mod scan;
mod sysinfo;
mod viewer;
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
        if matches!(self.mode, Mode::View { .. }) {
            return self.view_key(ch, combo);
        }
        match &mut self.mode {
            Mode::View { .. } => {} // view_key, above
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
        if matches!(self.mode, Mode::View { .. }) {
            return self.view_mouse(m);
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

    // ---------- drawing ----------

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

/// Where a `w` by `h` menu goes for a click at `at`: just below and right of it, or above it
/// when there's no room below, and always inside `area`.
fn menu_rect(at: (u16, u16), w: u16, h: u16, area: Rect) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let x = at.0.min(area.x + area.width - w);
    let below = at.1 + 1;
    let y = if below + h <= area.y + area.height { below } else { at.1.saturating_sub(h).max(area.y) };
    Rect { x, y, width: w, height: h }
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
    fn sizes_read_well() {
        assert_eq!(exact_size(512), "512 bytes");
        assert_eq!(exact_size(4_404_019), "4.2M  ·  4,404,019 bytes");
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
