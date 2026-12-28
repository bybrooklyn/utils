//! Drawing: a line saying where you are, the rows with their bars, and a line of help.

use crate::{
    text::{self, bar, count, fit, fit_end, human, pct, thousands},
    tree::{Kind, ROOT},
    tui::{App, Mode, Row, Sort, View},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::Paragraph,
};

/// lealand's colours.
mod pal {
    use ratatui::style::Color::{self, Rgb};
    pub const TEXT: Color = Rgb(0xe8, 0xe1, 0xcf); // cream
    pub const DIR: Color = Rgb(0x9e, 0xd3, 0x8a); // willow
    pub const DIM: Color = Rgb(0x86, 0x94, 0x82); // sage
    pub const FAINT: Color = Rgb(0x5d, 0x66, 0x5a);
    pub const AMBER: Color = Rgb(0xe0, 0xa8, 0x5c);
    pub const ROSE: Color = Rgb(0xe0, 0x8a, 0x9a);
    pub const SEL: Color = Rgb(0x22, 0x30, 0x25); // the selected row
}

const KEYS: [(&str, &str); 17] = [
    ("← →", "up a folder, or into the one under the cursor (enter goes in too)"),
    ("↑ ↓", "move; with ctrl, five at a time; pgup pgdn home end"),
    ("backspace", "the folder you were in before"),
    ("tab", "folders, then the biggest files in here, then space by file ending"),
    ("/", "only names with this in them; tab keeps it, esc clears it"),
    ("ctrl s", "sort by size, number of files, date or name"),
    ("a", "space on disk, or the length of the files"),
    ("r", "scan this folder again"),
    ("space", "mark, for D; esc lets go of the marks"),
    ("D", "to the trash, no questions: the marked ones, or the one under the cursor"),
    ("ctrl z", "put the last ones trashed back"),
    ("mouse", "click a row, click it again to open it; click a folder in the top line"),
    ("qq  esc esc", "quit"),
    ("", ""),
    ("", "Files under 1 MiB aren't in the biggest files. A file with several names (hard links) counts once."),
    ("", "btrfs doesn't say what's compressed or shared between copies and snapshots, so deleting can free"),
    ("", "less than the size shown. Trashing frees nothing until the trash is emptied."),
];

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let (w, h) = (area.width as usize, area.height);
        if h < 5 || w < 20 {
            f.render_widget(Paragraph::new("too small"), area);
            return;
        }
        self.body_top = 3;
        self.height = h as usize - 5;
        let line = |y: u16| Rect { x: 0, y, width: area.width, height: 1 };
        let right = self.status();
        let room = w.saturating_sub(right.width() + 5);
        let left = self.head(room);
        f.render_widget(Paragraph::new(left), line(1));
        let rw = (right.width() as u16 + 1).min(area.width);
        f.render_widget(Paragraph::new(right), Rect { x: area.width - rw, width: rw, ..line(1) });
        f.render_widget(Paragraph::new("─".repeat(w.saturating_sub(4)).fg(pal::FAINT)), Rect { x: 2, width: area.width - 2, ..line(2) });
        let body = Rect { x: 0, y: self.body_top, width: area.width, height: self.height as u16 };
        let lines = if self.mode == Mode::Help { self.help() } else { self.body(w) };
        f.render_widget(Paragraph::new(lines), body);
        f.render_widget(Paragraph::new(self.footer(w)), line(h - 1));
    }

    /// Where you are, a folder at a time, each one clickable.
    fn head(&mut self, room: usize) -> Line<'static> {
        self.crumbs.clear();
        if self.mode == Mode::Filter {
            return Line::from(vec!["   filter: ".fg(pal::AMBER), fit_end(&self.filter, room.saturating_sub(12)).bold(), "▏".into()]);
        }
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
        // when it doesn't fit, the folders in the middle go first
        let long = |p: &[(u32, String)]| p.iter().map(|x| text::width(&x.1) + 3).sum::<usize>();
        let mut cut = false;
        while parts.len() > 2 && long(&parts) + 4 > room {
            parts.remove(parts.len() - 2);
            cut = true;
        }
        let one = room.saturating_sub(4) / parts.len();
        let mut spans = vec![Span::raw("   ")];
        let mut x = 3;
        for (i, (id, name)) in parts.iter().rev().enumerate() {
            if i > 0 {
                let sep = if cut && i == 1 { " › … › " } else { " › " };
                x += text::width(sep);
                spans.push(sep.fg(pal::FAINT));
            }
            let name = if long(&parts) > room { fit_end(name, one.saturating_sub(3)) } else { name.clone() };
            let end = x + text::width(&name);
            self.crumbs.push((x as u16, end as u16, *id));
            x = end;
            spans.push(if i + 1 == parts.len() { name.fg(pal::TEXT).bold() } else { name.fg(pal::DIR) });
        }
        Line::from(spans)
    }

    /// The folder's total, and how the scan is going.
    fn status(&self) -> Line<'static> {
        let what = if self.apparent { " long" } else { " on disk" };
        let mut v = vec![
            human(self.total.by(self.apparent)).fg(pal::TEXT).bold(),
            what.fg(pal::DIM),
            format!("  ·  {}", count(self.total.files, "file")).fg(pal::DIM),
        ];
        if let Some(s) = &self.scan {
            const SPIN: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
            let t = s.began().elapsed();
            v.push(format!("  {} {:.1} s ", SPIN[t.as_millis() as usize / 100 % 8], t.as_secs_f64()).fg(pal::AMBER));
        } else {
            v.push(format!("  ·  {:.1} s ", self.took.as_secs_f64()).fg(pal::FAINT));
        }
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
        // don't leave the bottom empty when there are rows above to fill it
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(rows));
        if self.rows.is_empty() {
            let say = match self.view {
                _ if !self.filter.is_empty() => format!("nothing here has “{}” in its name", self.filter),
                View::Types if self.scan.is_some() || self.types.is_some() => "adding up…".into(),
                _ if self.scan.is_some() => "scanning…".into(),
                View::Files => "no files of 1 MiB or more".into(),
                _ => "empty".into(),
            };
            return vec![Line::from(format!("     {say}").fg(pal::DIM))];
        }
        let widest = self.rows.iter().map(|r| text::width(&r.label) + 1).max().unwrap_or(0);
        // the margin and icon, the bar, size, share and file count, and the gaps between
        let bar_w = if w >= 100 { 24 } else if w >= 70 { 12 } else { 0 };
        let files_w = if w >= 60 { 16 } else { 0 };
        let fixed = 6 + bar_w + 3 + 6 + 6 + files_w;
        let name_w = widest.min(w.saturating_sub(fixed)).max(8);
        // against the biggest here, so the bars can be compared even when each is a small share
        let most = self.rows.iter().map(|r| r.sums.by(self.apparent)).max().unwrap_or(0).max(1);
        // mid-scan, the rows can be ahead of the folder's total
        let sum = if self.view == View::Folders { self.rows.iter().map(|r| r.sums.by(self.apparent)).sum() } else { 0 };
        let whole = self.total.by(self.apparent).max(sum).max(1);
        let shown = self.scroll..(self.scroll + rows).min(self.rows.len());
        shown.map(|i| self.row(i, name_w, bar_w, files_w > 0, (most, whole))).collect()
    }

    fn row(&self, i: usize, name_w: usize, bar_w: usize, files: bool, (most, whole): (u64, u64)) -> Line<'static> {
        let r: &Row = &self.rows[i];
        let (selected, marked) = (i == self.sel, self.marked.contains(&r.key));
        let out = r.kind.skipped().is_some() || r.kind == Kind::Unreadable || !r.real && self.view == View::Folders;
        let base = match r.dir {
            _ if marked => Style::new().fg(pal::AMBER),
            _ if out => Style::new().fg(pal::FAINT),
            true => Style::new().fg(pal::DIR).add_modifier(Modifier::BOLD),
            false => Style::new().fg(pal::TEXT),
        };
        let icon = if r.dir { "\u{f07b}  " } else { "\u{f15b}  " };
        let label = if r.dir { format!("{}/", r.label) } else { r.label.clone() };
        let label = if self.view == View::Files { fit(&fit_end(&label, name_w), name_w) } else { fit(&label, name_w) };
        let by = r.sums.by(self.apparent);
        let (full, left) = bar(by as f64 / most as f64, bar_w);
        let share = by as f64 / whole as f64;
        let mut v = vec![
            Span::styled(if marked { "•" } else { " " }, Style::new().fg(pal::AMBER)),
            Span::styled(if selected { "▎ " } else { "  " }, Style::new().fg(pal::DIR)),
            Span::styled(icon, base.remove_modifier(Modifier::BOLD)),
            Span::styled(label, base),
            "   ".into(),
            full.fg(pal::DIR),
            "·".repeat(left).fg(pal::FAINT),
            format!(" {:>5}", human(by)).fg(pal::TEXT),
            format!(" {:>4} ", pct(share)).fg(pal::DIM),
        ];
        let trouble = r.kind.unread();
        if !r.note.is_empty() {
            v.push(format!(" {}", r.note).fg(if trouble { pal::ROSE } else { pal::FAINT }));
        } else if self.sort == Sort::Date && r.mtime != 0 {
            v.push(format!(" {}", text::ago(r.mtime)).fg(pal::DIM));
        } else if files && (r.dir || !r.real) {
            v.push(format!(" {}", count(r.sums.files, "file")).fg(pal::DIM));
        }
        let l = Line::from(v);
        if selected { l.style(Style::new().bg(pal::SEL)) } else { l }
    }

    fn footer(&self, w: usize) -> Line<'static> {
        if let Some((m, _)) = &self.msg {
            return Line::from(format!("    {}", fit(m, w.saturating_sub(5))).fg(pal::AMBER));
        }
        if self.mode == Mode::Help {
            return Line::from("    ↑ ↓ scroll  ·  any other key closes".fg(pal::FAINT));
        }
        if self.mode == Mode::Filter {
            return Line::from("    type part of a name  ·  enter opens  ·  tab keeps the filter  ·  esc clears it".fg(pal::FAINT));
        }
        if !self.marked.is_empty() {
            let mut size = 0;
            self.rows.iter().filter(|r| self.marked.contains(&r.key)).for_each(|r| size += r.sums.by(self.apparent));
            return Line::from(format!("    {} marked, {}  ·  D trashes  ·  esc lets go", self.marked.len(), human(size)).fg(pal::AMBER));
        }
        let mut v = vec![match self.view {
            View::Folders => count(self.rows.len() as u64, "item"),
            View::Files => "biggest files".into(),
            View::Types => "by file ending".into(),
        }];
        if let Some(r) = self.rows.get(self.sel) {
            v.insert(0, format!("{} bytes", thousands(r.sums.by(self.apparent))));
        }
        if self.sort != Sort::Size {
            v.push(format!("by {}", match self.sort {
                Sort::Files => "number of files",
                Sort::Date => "date",
                _ => "name",
            }));
        }
        if !self.filter.is_empty() {
            v.push(format!("only “{}”", self.filter));
        }
        v.push("tab files and types".into());
        v.push("? keys".into());
        let mut out = String::from("    ");
        for (i, p) in v.iter().enumerate() {
            if text::width(&out) + 5 + text::width(p) > w {
                break;
            }
            out += &format!("{}{p}", if i > 0 { "  ·  " } else { "" });
        }
        Line::from(out.fg(pal::FAINT))
    }

    fn help(&mut self) -> Vec<Line<'static>> {
        self.help_scroll = self.help_scroll.min(KEYS.len().saturating_sub(self.height));
        let one = |&(k, what): &(&'static str, &'static str)| {
            if k.is_empty() {
                Line::from(format!("   {what}").fg(pal::DIM))
            } else {
                Line::from(vec![format!("   {k:<13}").fg(pal::DIR).bold(), what.fg(pal::TEXT)])
            }
        };
        KEYS.iter().skip(self.help_scroll).map(one).collect()
    }
}
