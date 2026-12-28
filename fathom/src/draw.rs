//! Drawing: ncdu's layout (the size, a bar, the name, a line each and nothing wasted) in lealand's
//! colours. A bar's colour says how much of the folder it is, so what matters stands out.

use crate::{
    text::{self, fit, fit_end, pct, thousands},
    tree::{Kind, ROOT},
    tui::{App, Graph, Mode, Row, Sort, View},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};

mod pal {
    use ratatui::style::Color::{self, Rgb};
    pub const TEXT: Color = Rgb(0xe8, 0xe1, 0xcf); // cream
    pub const DIR: Color = Rgb(0x9e, 0xd3, 0x8a); // willow
    pub const LINK: Color = Rgb(0x7b, 0xc4, 0xb8);
    pub const DIM: Color = Rgb(0x86, 0x94, 0x82); // sage
    pub const FAINT: Color = Rgb(0x5d, 0x66, 0x5a);
    pub const TRACK: Color = Rgb(0x33, 0x3a, 0x33); // what a bar leaves empty
    pub const AMBER: Color = Rgb(0xe0, 0xa8, 0x5c);
    pub const ROSE: Color = Rgb(0xe0, 0x8a, 0x9a);
    pub const SEL: Color = Rgb(0x22, 0x30, 0x25); // the selected row
}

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

/// A size lined up the way ncdu writes it, "  2.9 MiB", always nine wide, with the unit quieter
/// than the number.
fn size(n: u64, color: Color) -> Vec<Span<'static>> {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let (mut f, mut i) = (n as f64, 0);
    while f >= 999.95 && i < 5 {
        f /= 1024.0;
        i += 1;
    }
    let num = if i == 0 { format!("{n:>5}") } else { format!("{f:>5.1}") };
    vec![num.fg(color).bold(), format!(" {:<3}", UNITS[i]).fg(if color == pal::TEXT { pal::DIM } else { color })]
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
        self.height = (h as usize - 4).max(1);
        let line = |y: u16| Rect { x: 0, y, width: area.width, height: 1 };
        let right = self.status();
        let left = self.place(w.saturating_sub(right.width() + 3));
        f.render_widget(Paragraph::new(left), line(0));
        let rw = (right.width() as u16).min(area.width);
        f.render_widget(Paragraph::new(right), Rect { x: area.width - rw, width: rw, ..line(0) });
        let part = self.scan.as_ref().map_or(0.0, |s| s.far.part());
        let full = ((w as f64 * part) as usize).min(w);
        let rule = Line::from(vec!["━".repeat(full).fg(pal::AMBER), "─".repeat(w - full).fg(pal::TRACK)]);
        f.render_widget(Paragraph::new(rule), line(1));
        let body = Rect { x: 0, y: self.body_top, width: area.width, height: self.height as u16 };
        f.render_widget(Paragraph::new(self.body(w)), body);
        if h > 4 {
            f.render_widget(Paragraph::new("─".repeat(w).fg(pal::TRACK)), line(h - 2));
        }
        f.render_widget(Paragraph::new(self.footer(w)), line(h - 1));
        match self.mode {
            Mode::Help => {
                let all = KEYS.iter().chain(&FLAGS);
                let lines: Vec<Line> = all
                    .map(|(k, what)| match k.is_empty() {
                        true => Line::from(format!("  {what}").fg(pal::DIM)),
                        false => Line::from(vec![format!("{k:>12}  ").fg(pal::DIR), (*what).fg(pal::TEXT)]),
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
                    Line::from(vec!["y".fg(pal::AMBER).bold(), " moves it      any other key ".fg(pal::DIM), "keeps it".fg(pal::TEXT)]).centered(),
                ];
                window(f, " Confirm ", "", lines);
            }
            Mode::Browse | Mode::Filter => {}
        }
    }

    /// The folder's totals, and how the scan is going.
    fn status(&self) -> Line<'static> {
        let items = self.total.files + u64::from(self.dirs);
        let mut v = size(self.total.by(self.apparent), pal::TEXT);
        v.push(if self.apparent { " apparent" } else { "" }.fg(pal::DIM));
        v.push(format!("   {} items   ", thousands(items)).fg(pal::DIM));
        v.push(match &self.scan {
            Some(s) => {
                const SPIN: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
                let t = s.began().elapsed();
                let about = if s.far.guess() { "~" } else { "" };
                format!("{} {about}{}  {:.1} s ", SPIN[t.as_millis() as usize / 100 % 8], pct(s.far.part()), t.as_secs_f64()).fg(pal::AMBER)
            }
            None => format!("{:.1} s ", self.took.as_secs_f64()).fg(pal::FAINT),
        });
        Line::from(v)
    }

    /// The folder you're in. Each folder in the path can be clicked.
    fn place(&mut self, room: usize) -> Line<'static> {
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
        let (what, color) = match (self.mode, self.view) {
            (Mode::Filter, _) => (format!("   / {}▏", self.filter), pal::AMBER),
            _ if !self.filter.is_empty() => (format!("   / {}", self.filter), pal::AMBER),
            (_, View::Files) => ("   biggest files".into(), pal::LINK),
            (_, View::Types) => ("   by extension".into(), pal::LINK),
            _ => (String::new(), pal::DIM),
        };
        let slash = |i: usize| i > 0 && !(i == 1 && parts[0].1.ends_with('/'));
        let path: String = parts.iter().enumerate().map(|(i, p)| if slash(i) { format!("/{}", p.1) } else { p.1.clone() }).collect();
        let room = room.saturating_sub(1 + text::width(&what));
        let mut v = vec![Span::raw(" ")];
        if text::width(&path) > room {
            v.push(fit_end(&path, room).fg(pal::TEXT).bold());
        } else {
            let mut x = 1;
            for (i, (id, name)) in parts.iter().enumerate() {
                if slash(i) {
                    v.push("/".fg(pal::FAINT));
                    x += 1;
                }
                let end = x + text::width(name);
                self.crumbs.push((x as u16, end as u16, *id));
                x = end;
                v.push(if i + 1 == parts.len() { name.clone().fg(pal::TEXT).bold() } else { name.clone().fg(pal::DIR) });
            }
        }
        v.push(what.fg(color));
        Line::from(v)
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
            v.push(Line::from(format!("  {say}").fg(pal::DIM)));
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
        let share = by as f64 / whole as f64;
        // big things warm, small things quiet
        let heat = match share {
            _ if self.view == View::Types || self.view == View::Files => pal::LINK,
            s if s >= 0.4 => pal::ROSE,
            s if s >= 0.15 => pal::AMBER,
            s if s >= 0.01 => pal::DIR,
            _ => pal::FAINT,
        };
        let quiet = by == 0 || r.kind.skipped().is_some();
        let mut v = vec![match (marked, r.flag) {
            (true, _) => "• ".fg(pal::AMBER),
            (_, c @ ('!' | '.')) => format!("{c} ").fg(pal::ROSE),
            (_, '@' | 'H') => format!("{} ", r.flag).fg(pal::LINK),
            (_, c) => format!("{c} ").fg(pal::FAINT),
        }];
        if r.up {
            v.push(" ".repeat(9).into());
        } else {
            v.extend(size(by, if quiet { pal::FAINT } else { pal::TEXT }));
        }
        v.push("  ".into());
        let bar_w = (w / 6).clamp(8, 28);
        if self.graph != Graph::Share && self.graph != Graph::None && w >= 40 {
            // a thin line, to half a cell
            let halves = if r.up { 0 } else { (by as f64 / most as f64 * (bar_w * 2) as f64).round() as usize };
            let line = "━".repeat(halves / 2) + if halves % 2 == 1 { "╸" } else { "" };
            let left = bar_w - halves.div_ceil(2);
            v.push(line.fg(heat));
            v.push(if r.up { " " } else { "─" }.repeat(left).fg(pal::TRACK));
            v.push("  ".into());
        }
        if self.graph != Graph::Bar && self.graph != Graph::None && w >= 40 {
            let s = if r.up { String::new() } else { pct(share) };
            v.push(format!("{s:>4}  ").fg(heat));
        }
        if self.counts {
            let n = if r.dir && !r.up || self.view == View::Types { thousands(r.sums.files + u64::from(r.dirs)) } else { String::new() };
            v.push(format!("{n:>10}  ").fg(pal::DIM));
        }
        if self.times || self.sort == Sort::Date {
            v.push(format!("{:>9}  ", if r.mtime != 0 { text::ago(r.mtime) } else { String::new() }).fg(pal::DIM));
        }
        let used: usize = v.iter().map(Span::width).sum();
        let room = w.saturating_sub(used);
        let label = if r.dir && !r.up { format!("{}/", r.label) } else { r.label.clone() };
        let name = if self.view == View::Files { fit(&fit_end(&label, room), room) } else { fit(&label, room) };
        v.push(match r.dir {
            _ if marked => name.fg(pal::AMBER),
            _ if r.up || r.kind.skipped().is_some() => name.fg(pal::FAINT),
            true => name.fg(pal::DIR).bold(),
            false if r.flag == '@' => name.fg(pal::LINK),
            false => name.fg(pal::TEXT),
        });
        let l = Line::from(v);
        if i == self.sel { l.style(Style::new().bg(pal::SEL)) } else { l }
    }

    fn footer(&self, w: usize) -> Line<'static> {
        if let Some((m, _)) = &self.msg {
            return Line::from(fit(&format!(" {m}"), w).fg(pal::AMBER));
        }
        if !self.marked.is_empty() {
            let mut all = 0;
            self.rows.iter().filter(|r| self.marked.contains(&r.key)).for_each(|r| all += r.sums.by(self.apparent));
            let n = text::count(self.marked.len() as u64, "item");
            return Line::from(fit(&format!(" {n} marked, {}   d trashes   esc clears", text::human(all)), w).fg(pal::AMBER));
        }
        if let Some(s) = self.scan.as_ref().filter(|_| self.mode == Mode::Browse) {
            let (files, t) = (s.far.files(), s.began().elapsed().as_secs_f64());
            let left = format!(" {}   {} a second   ", text::count(files, "file"), thousands((files as f64 / t.max(0.1)) as u64));
            let at = s.at().map(|p| text::tilde(&p)).unwrap_or_default();
            let at = fit_end(&at, w.saturating_sub(text::width(&left) + 1));
            return Line::from(vec![fit(&left, text::width(&left).min(w)).fg(pal::DIM), at.fg(pal::FAINT)]);
        }
        let keys: &[(&str, &str)] = match self.mode {
            Mode::Filter => &[("enter", "open"), ("tab", "keep"), ("esc", "clear")],
            _ => &[("?", "keys"), ("tab", "files, types"), ("/", "filter"), ("d", "trash"), ("i", "info"), ("g", "bars"), ("a", "disk or apparent"), ("q", "quit")],
        };
        let mut v = vec![Span::raw(" ")];
        let mut used = 1;
        for (k, what) in keys {
            used += k.len() + what.len() + 4;
            if used > w {
                break;
            }
            v.extend([k.fg(pal::DIR), format!(" {what}   ").fg(pal::FAINT)]);
        }
        Line::from(v)
    }

    fn info(&self) -> Vec<Line<'static>> {
        let Some(r) = self.rows.get(self.sel) else { return Vec::new() };
        let one = |k: &str, v: String| Line::from(vec![format!("{k:>14}  ").fg(pal::DIM), v.fg(pal::TEXT)]);
        let bytes = |n: u64| format!("{} ({})", text::human(n), thousands(n));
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
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(pal::FAINT))
        .title(title.fg(pal::DIR).bold())
        .title_bottom(Line::from(foot.fg(pal::DIM)).right_aligned());
    f.render_widget(Paragraph::new(lines).block(block), at);
}
