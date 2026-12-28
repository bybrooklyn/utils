//! Drawing, laid out like ncdu: a title, where you are, the biggest things first with a bar each,
//! and the totals along the bottom. It keeps to the terminal's own colours, as ncdu does.

use crate::{
    text::{self, fit, fit_end, thousands},
    tree::{Kind, ROOT},
    tui::{App, Graph, Mode, Row, Sort, View},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

const KEYS: [(&str, &str); 24] = [
    ("up, k", "Move cursor up (ctrl: five at a time)"),
    ("down, j", "Move cursor down"),
    ("right/enter", "Open selected directory"),
    ("left, <, h", "Open parent directory"),
    ("backspace", "Back to where you were before"),
    ("tab", "Biggest files here, then space by extension"),
    ("/", "Filter by name (tab keeps it, esc clears it)"),
    ("n", "Sort by name (ascending/descending)"),
    ("s", "Sort by size (ascending/descending)"),
    ("C", "Sort by items (ascending/descending)"),
    ("M", "Sort by time changed (ascending/descending)"),
    ("space", "Mark for d and D (esc clears the marks)"),
    ("d", "Move to the trash, asking first"),
    ("D", "Move to the trash without asking"),
    ("ctrl z", "Put the last ones trashed back"),
    ("a", "Toggle between apparent size and disk usage"),
    ("g", "Show percentage and/or graph"),
    ("c", "Toggle display of child item counts"),
    ("m", "Toggle display of the time changed"),
    ("i", "Show information about selected item"),
    ("r", "Recalculate the current directory"),
    ("q", "Quit"),
    ("", ""),
    ("", "! can't be read    . something in it can't be"),
];
const FLAGS: [(&str, &str); 4] = [
    ("", "< excluded         > another filesystem or left out"),
    ("", "@ symbolic link    H hard link, counted once"),
    ("", "e empty directory  * marked"),
    ("", "Trashing frees nothing until the trash is emptied"),
];

/// A size the way ncdu writes it: "  2.9 MiB", always nine wide.
pub fn size(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let (mut f, mut i) = (n as f64, 0);
    while f >= 999.95 && i < 5 {
        f /= 1024.0;
        i += 1;
    }
    format!("{f:>5.1} {:>3}", UNITS[i])
}

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let (w, h) = (area.width as usize, area.height);
        if h < 4 || w < 20 {
            f.render_widget(Paragraph::new("too small"), area);
            return;
        }
        self.body_top = 2;
        self.height = h as usize - 3;
        let line = |y: u16| Rect { x: 0, y, width: area.width, height: 1 };
        f.render_widget(Paragraph::new(self.title(w)).style(Style::new().reversed()), line(0));
        f.render_widget(Paragraph::new(self.place(w)), line(1));
        let body = Rect { x: 0, y: self.body_top, width: area.width, height: self.height as u16 };
        f.render_widget(Paragraph::new(self.body(w)), body);
        f.render_widget(Paragraph::new(self.footer(w)).style(Style::new().reversed()), line(h - 1));
        match self.mode {
            Mode::Help => {
                let all = KEYS.iter().chain(&FLAGS);
                let lines: Vec<Line> = all
                    .map(|(k, what)| match k.is_empty() {
                        true => Line::from(format!("  {what}")),
                        false => Line::from(vec![format!("{k:>12} ").bold(), (*what).into()]),
                    })
                    .collect();
                let room = (h as usize).saturating_sub(4);
                self.help_scroll = self.help_scroll.min(lines.len().saturating_sub(room));
                let more = self.help_scroll + room < lines.len();
                let foot = if more { " up and down scroll, any other key closes " } else { " any key closes this window " };
                window(f, " fathom help ", foot, lines.into_iter().skip(self.help_scroll).collect());
            }
            Mode::Info => window(f, " Item info ", " any key closes this window ", self.info()),
            Mode::Confirm => {
                let what = match self.marked.len() {
                    0 => self.rows.get(self.sel).map_or(String::new(), |r| format!("\"{}\"", r.label)),
                    n => text::count(n as u64, "marked item"),
                };
                let lines = vec![
                    Line::from(format!("Move {what} to the trash?")).centered(),
                    Line::default(),
                    Line::from(vec!["y".bold(), "es        ".into(), "n".bold(), "o".into()]).centered(),
                ];
                window(f, " Confirm ", "", lines);
            }
            Mode::Browse | Mode::Filter => {}
        }
    }

    fn title(&self, w: usize) -> Line<'static> {
        let right = match &self.scan {
            Some(s) => format!("Scanning... {:.1} s ", s.began().elapsed().as_secs_f64()),
            None => format!("{:.1} s ", self.took.as_secs_f64()),
        };
        let name = concat!("fathom ", env!("CARGO_PKG_VERSION"), " ~ ");
        let left = format!("{name}Use the arrow keys to navigate, press ");
        let gap = w.saturating_sub(left.len() + 10 + right.len());
        if gap == 0 {
            return Line::from(fit(&format!("{name}press ? for help"), w));
        }
        Line::from(vec![left.into(), "?".bold(), " for help".into(), " ".repeat(gap).into(), right.into()])
    }

    /// The folder you're in between dashes. Each folder in the path can be clicked.
    fn place(&mut self, w: usize) -> Line<'static> {
        self.crumbs.clear();
        let mut parts = Vec::new();
        {
            let t = self.tree.lock().unwrap();
            let mut at = self.dir;
            while at != ROOT {
                parts.push((at, text::clean(std::os::unix::ffi::OsStrExt::from_bytes(t.name(at)))));
                at = t.node(at).parent;
            }
            parts.push((ROOT, text::tilde(&t.root)));
        }
        parts.reverse();
        let what = match (self.mode, self.view) {
            (Mode::Filter, _) => format!(" filter: {}_", self.filter),
            _ if !self.filter.is_empty() => format!(" filter: {}", self.filter),
            (_, View::Files) => " biggest files".into(),
            (_, View::Types) => " by extension".into(),
            _ => String::new(),
        };
        let slash = |i: usize| i > 0 && !(i == 1 && parts[0].1.ends_with('/'));
        let path: String = parts.iter().enumerate().map(|(i, p)| if slash(i) { format!("/{}", p.1) } else { p.1.clone() }).collect();
        let room = w.saturating_sub(6 + if what.is_empty() { 0 } else { text::width(&what) + 5 });
        let shown = fit_end(&path, room);
        if shown == path {
            let mut x = 4;
            for (i, (id, name)) in parts.iter().enumerate() {
                let end = x + usize::from(slash(i)) + text::width(name);
                self.crumbs.push((x as u16, end as u16, *id));
                x = end;
            }
        }
        let line = format!("--- {shown} {}", if what.is_empty() { String::new() } else { format!("---{what} ") });
        let rest = w.saturating_sub(text::width(&line));
        Line::from(line + &"-".repeat(rest))
    }

    fn body(&mut self, w: usize) -> Vec<Line<'static>> {
        let rows = self.height;
        if self.sel < self.scroll {
            self.scroll = self.sel;
        }
        if self.sel >= self.scroll + rows {
            self.scroll = self.sel + 1 - rows;
        }
        // on the first item, show the way up above it too
        if self.sel == 1 {
            self.scroll = 0;
        }
        // don't leave the bottom empty when there are rows above to fill it
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(rows));
        if self.rows.iter().all(|r| r.up) {
            let say = match self.view {
                _ if !self.filter.is_empty() => "No matching items",
                View::Types if self.scan.is_some() || self.types.is_some() => "Adding up...",
                _ if self.scan.is_some() => "Scanning...",
                View::Files => "No files of 1 MiB or more",
                _ => "Empty directory",
            };
            let mut v: Vec<Line> = self.rows.iter().map(|_| self.row(0, w, (1, 1))).collect();
            v.push(Line::from(format!("  {say}")));
            return v;
        }
        // bars are against the biggest here, and shares are of the whole folder; mid-scan the rows
        // can be ahead of the folder's total
        let by = |r: &Row| r.sums.by(self.apparent);
        let most = self.rows.iter().map(by).max().unwrap_or(0).max(1);
        let whole = self.total.by(self.apparent).max(most);
        (self.scroll..(self.scroll + rows).min(self.rows.len())).map(|i| self.row(i, w, (most, whole))).collect()
    }

    fn row(&self, i: usize, w: usize, (most, whole): (u64, u64)) -> Line<'static> {
        let r = &self.rows[i];
        let by = r.sums.by(self.apparent);
        let marked = self.marked.contains(&r.key);
        let mut s = if r.up { " ".repeat(11) } else { format!("{} {} ", if marked { '*' } else { r.flag }, size(by)) };
        let bar_w = (w / 7).max(10);
        let share = format!("{:>5.1}%", by as f64 * 100.0 / whole as f64);
        let bar = |n: usize| {
            let full = (by as f64 / most as f64 * n as f64).round() as usize;
            "#".repeat(full.min(n)) + &" ".repeat(n - full.min(n))
        };
        let graph = match self.graph {
            _ if w < 40 => String::new(),
            Graph::Bar => format!("[{}] ", bar(bar_w)),
            Graph::Share => format!("[{share}] "),
            Graph::Both => format!("[{share} {}] ", bar(bar_w)),
            Graph::None => String::new(),
        };
        s += &if r.up { " ".repeat(graph.len()) } else { graph };
        if self.counts {
            let n = if r.dir && !r.up || self.view == View::Types { thousands(r.sums.files + u64::from(r.dirs)) } else { String::new() };
            s += &format!("{n:>10} ");
        }
        if self.times || self.sort == Sort::Date {
            s += &format!("{:>9} ", if r.mtime != 0 { text::ago(r.mtime) } else { String::new() });
        }
        s.push(if r.dir { '/' } else { ' ' });
        let room = w.saturating_sub(text::width(&s));
        s += &if self.view == View::Files { fit(&fit_end(&r.label, room), room) } else { fit(&r.label, room) };
        let l = Line::from(Span::raw(s));
        if i == self.sel { l.reversed() } else { l }
    }

    fn footer(&self, w: usize) -> Line<'static> {
        if let Some((m, _)) = &self.msg {
            return Line::from(fit(&format!(" {m}"), w));
        }
        if !self.marked.is_empty() {
            let mut all = 0;
            self.rows.iter().filter(|r| self.marked.contains(&r.key)).for_each(|r| all += r.sums.by(self.apparent));
            let n = text::count(self.marked.len() as u64, "item");
            return Line::from(fit(&format!(" {n} marked, {}   d trashes   esc clears", size(all).trim()), w));
        }
        let star = |on| if on { "*" } else { " " };
        let items = self.total.files + u64::from(self.dirs);
        let end = format!("{}   Items: {}", size(self.total.size), thousands(items));
        let used = 36 + text::width(&end);
        if used + 10 > w {
            return Line::from(fit(&format!(" Total: {}   Items: {}", size(self.total.by(self.apparent)).trim(), thousands(items)), w));
        }
        Line::from(vec![
            star(!self.apparent).into(),
            "Total disk usage: ".bold(),
            size(self.total.disk).into(),
            "  ".into(),
            star(self.apparent).into(),
            "Apparent size: ".bold(),
            end.into(),
            " ".repeat(w - used - 10).into(),
        ])
    }

    fn info(&self) -> Vec<Line<'static>> {
        let Some(r) = self.rows.get(self.sel) else { return Vec::new() };
        let one = |k: &str, v: String| Line::from(vec![format!("{k:>14}: ").bold(), v.into()]);
        let bytes = |n: u64| format!("{} ({})", size(n), thousands(n));
        let kind = match (r.dir, r.flag, r.real) {
            (_, _, false) => "Several files",
            (_, '@', _) => "Symbolic link",
            (true, ..) => "Directory",
            (_, 'H', _) => "File with several names (hard links)",
            _ => "File",
        };
        let mut v = vec![one("Name", r.label.clone()), one("Type", kind.into())];
        if let Some(t) = &r.target {
            v.push(one("Points to", text::clean(t.as_os_str())));
        }
        if !r.note.is_empty() {
            v.push(one("Note", r.note.into()));
        }
        if r.mtime != 0 {
            v.push(one("Changed", format!("{} ({})", text::iso(r.mtime).replace('T', " ").replace('Z', " UTC"), text::ago(r.mtime))));
        }
        v.push(one("Disk usage", bytes(r.sums.disk)));
        v.push(one("Apparent size", bytes(r.sums.size)));
        if r.dir || !r.real {
            v.push(one("Files", thousands(r.sums.files)));
            v.push(one("Directories", thousands(r.dirs.into())));
        }
        v
    }

    /// What ncdu's first column says about an item.
    pub fn flag(kind: Kind, bad: bool, link: bool, empty: bool) -> char {
        match kind {
            Kind::Unreadable | Kind::Partial => '!',
            Kind::Excluded => '<',
            k if k.skipped().is_some() => '>',
            _ if bad => '.',
            _ if link => '@',
            Kind::Dir if empty => 'e',
            _ => ' ',
        }
    }
}

/// A box in the middle of the screen, over what's there.
fn window(f: &mut Frame, title: &'static str, foot: &'static str, lines: Vec<Line<'static>>) {
    let area = f.area();
    let wide = lines.iter().map(Line::width).max().unwrap_or(0).max(foot.len()) as u16 + 4;
    let (w, h) = (wide.max(44).min(area.width), (lines.len() as u16 + 2).min(area.height));
    let at = Rect { x: (area.width - w) / 2, y: (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, at);
    let block = Block::bordered().title(title.bold()).title_bottom(Line::from(foot).right_aligned());
    f.render_widget(Paragraph::new(lines).block(block), at);
}
