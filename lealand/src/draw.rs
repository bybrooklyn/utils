//! Drawing the listing, the ? screen, the launch animation and the menus.

use super::*;

impl App {
    pub(crate) fn draw(&mut self, f: &mut Frame) {
        self.frame = f.area();
        if let Some(t) = self.intro {
            return self.draw_intro(f, t.elapsed().as_millis());
        }
        if matches!(self.mode, Mode::View { .. }) {
            self.draw_view(f);
            return self.draw_menu(f);
        }
        self.draw_main(f);
        self.draw_menu(f);
        if let Some(t) = self.outro {
            fold(f, t.elapsed().as_millis());
        }
    }

    pub(crate) fn draw_main(&mut self, f: &mut Frame) {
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
            Mode::Browse | Mode::Name { .. } | Mode::Rename { .. } | Mode::Confirm(_) | Mode::Cmd { .. } | Mode::View { .. } | Mode::Filter => {
                (left, right) = self.head();
                if self.sel < self.scroll {
                    self.scroll = self.sel;
                }
                if self.sel >= self.scroll + rows {
                    self.scroll = self.sel + 1 - rows;
                }
                self.rows = rows.max(1);
                if self.entries.is_empty() {
                    let say = match (&self.reading, &self.read_err, &self.filter) {
                        (Some(_), _, _) => "   reading…".to_string(),
                        (_, Some(e), _) => format!("   can't read it: {e}"),
                        (_, _, Some(f)) if !f.is_empty() && !self.all.is_empty() => format!("   nothing here has “{f}” in its name"),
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

    pub(crate) fn head(&self) -> (Line<'static>, Line<'static>) {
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
            Mode::Filter => (
                Line::from(vec!["   filter: ".fg(pal::AMBER), self.filter.clone().unwrap_or_default().bold(), "▏".into()]),
                Line::from("enter opens  ·  tab keeps it  ·  esc clears it ".fg(pal::DIM)),
            ),
            Mode::Confirm(paths) => {
                let what = match &paths[..] {
                    [one] => one.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
                    many => format!("{} marked items", many.len()),
                };
                let it = if paths.len() == 1 { "it" } else { "them" };
                (Line::from(vec!["   trash ".fg(pal::RED), what.bold(), "?".into()]), Line::from(format!("y moves {it} to the trash, any other key keeps {it} ").fg(pal::DIM)))
            }
            _ => (self.crumbs(), self.status()),
        }
    }

    /// Real log lines, then the willow wipes in from the top and dissolves into the listing.
    pub(crate) fn draw_intro(&mut self, f: &mut Frame, t: u128) {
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
    pub(crate) fn help_lines(&mut self, width: usize) -> Vec<Line<'static>> {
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
                Action::Mkdir(_) | Action::Trash | Action::Copy | Action::Cut | Action::Paste => 1,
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
                    ("space", "mark, for yy dd D and rm"),
                    ("ctrl a", "mark everything here"),
                    ("ctrl z", "undo a trash, move, copy, rename"),
                    ("ctrl s", "sort by name, size, date"),
                    ("ctrl f", "show only names with…"),
                    ("enter", "read it, or see the picture"),
                    ("", "↑ ↓ space scroll, n p pictures"),
                    ("", "g G top and end, ctrl d u half a page"),
                    ("", "+ − 0 1 zoom a picture, drag to move"),
                    ("", "drag over text to copy it, y again"),
                    ("", "/ search, n N, d what git changed"),
                    ("", "o opens it in its app, esc back"),
                    ("", "click links, the scrollbar, the keys"),
                    ("mouse", "click, click again, wheel"),
                    ("", "right-click: a menu, on a row or not"),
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
    pub(crate) fn chord_hints(&self) -> Line<'static> {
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
    pub(crate) fn footer(&self, width: usize) -> Line<'static> {
        let say = match &self.mode {
            Mode::Jump { .. } => "tab or enter goes  ·  ↑ ↓ picks  ·  esc cancels".to_string(),
            Mode::Cmd { .. } => "cd somewhere, or any shell command here  ·  tab completes  ·  ↑ ↓ earlier ones  ·  esc".to_string(),
            Mode::Pick { .. } => "enter opens and remembers  ·  tab just this once  ·  del forgets the app for this kind of file  ·  esc".to_string(),
            _ if self.menu.is_some() => "↑ ↓ and enter, or the letter  ·  esc closes".to_string(),
            Mode::Filter => "type part of a name  ·  ↑ ↓ pick  ·  enter opens  ·  tab keeps the filter  ·  esc clears it".to_string(),
            Mode::Help => "↑ ↓ scroll  ·  any other key closes  ·  chords in ~/.config/lealand/lealand.csv, settings in lealand.toml".to_string(),
            _ if !self.pending.is_empty() => return self.chord_hints(),
            _ if self.file_hints().is_some() => return Line::from(format!("    {}", self.file_hints().unwrap_or_default()).fg(pal::AMBER)),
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
    pub(crate) fn about(&self, e: &Entry, width: usize) -> String {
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
    pub(crate) fn crumb_parts(&self) -> Vec<(String, PathBuf)> {
        crumb_parts(&self.dir, &jump::home())
    }

    pub(crate) fn crumbs(&self) -> Line<'static> {
        crumb_line(self.crumb_parts(), self.hover, git_summary(&self.git))
    }

    /// The crumb a mouse event is over, if it is one you can go up to (not the folder you're in).
    pub(crate) fn crumb_hit(&self, m: &MouseEvent) -> Option<usize> {
        let h = self.head_at;
        if m.row != h.y || m.column < h.x || m.column >= h.x + h.width {
            return None;
        }
        let parts = self.crumb_parts();
        crumb_at(&parts, usize::from(m.column - h.x)).filter(|&i| i + 1 < parts.len())
    }

    pub(crate) fn status(&self) -> Line<'static> {
        if !self.pending.is_empty() {
            return Line::from(format!("{}… ", self.pending).fg(pal::AMBER).bold());
        }
        if self.esc_at.is_some() {
            return Line::from("esc again to leave ".fg(pal::AMBER));
        }
        if let Some((m, _)) = &self.msg {
            return Line::from(format!("{m} ").fg(pal::RED));
        }
        // how the listing is narrowed and sorted, when it isn't the usual
        let mut spans = Vec::new();
        if let Some(f) = self.filter.as_ref().filter(|f| !f.is_empty()) {
            spans.push(format!("only “{f}”  ·  ").fg(pal::AMBER));
        }
        match self.sort {
            Sort::Size => spans.push("biggest first  ·  ".fg(pal::AMBER)),
            Sort::Date => spans.push("newest first  ·  ".fg(pal::AMBER)),
            Sort::Name => {}
        }
        spans.push("? help ".fg(pal::DIM));
        Line::from(spans)
    }

    /// Widest name (with its link target) and widest flags in this folder, so columns sit right
    /// after the names like eza instead of across the whole terminal.
    pub(crate) fn widths(&mut self) -> (usize, usize) {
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

    pub(crate) fn row(&mut self, i: usize, name_w: usize) -> Line<'static> {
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
        // marked with space: a dot in the margin, and the name in amber
        let marked = self.marked.contains(&e.path);
        let base = if marked { base.fg(pal::AMBER) } else { base };
        let mut l = Line::from(vec![
            Span::styled(if marked { "•" } else { " " }, Style::new().fg(pal::AMBER)),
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
    pub(crate) fn preview_lines(&mut self, n: usize, width: u16) -> Vec<Line<'static>> {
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
