//! The fullscreen viewer: markdown read like a page, code like an editor, and pictures, with
//! their links, scrollbar, selection, zoom and animation, and the pictures sent to the terminal.

use super::*;

/// What comes back from colouring a file on the side: the file, whether it's what changed in it,
/// the lines (None when there's nothing), and a word on them.
pub(crate) type Coloured = (PathBuf, bool, Option<Vec<Line<'static>>>, String);

/// A search in the document: what's typed, whether it's still being typed, where it's found
/// (row, and the columns from and to), and which of those is the one shown.
pub(crate) struct Find {
    pub q: String,
    pub typing: bool,
    pub hits: Vec<(usize, u16, u16)>,
    pub at: usize,
}

impl App {
    /// Puts the picture in the viewer (zoomed, panned and on its current frame), or the
    /// selected one over the preview pane, or takes the old one away. Each picture is sent to the
    /// terminal once; after that, showing it again, zooming or moving to the next frame is only
    /// a new placement.
    pub(crate) fn place_image(&mut self) -> io::Result<()> {
        if !preview::can_draw_images() {
            return Ok(());
        }
        let target = match &self.mode {
            // a picture would cover the menu, so it steps aside while one is open
            _ if self.menu.is_some() => None,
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
    pub(crate) fn pic_box(&self, path: &Path, area: Rect, viewer: bool) -> (u32, u32) {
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
    pub(crate) fn term_id(&mut self, path: &Path, frame: usize, w: u32, png: &[u8], out: &mut String) -> u32 {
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
    pub(crate) fn drop_images(&mut self) -> io::Result<()> {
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
    pub(crate) fn place_doc_images(&mut self) -> io::Result<()> {
        let cell = cell_px();
        let want = match &self.mode {
            Mode::View { path, scroll } if !self.doc_pics.is_empty() && preview::can_draw_images() && self.menu.is_none() => {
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
    pub(crate) fn markdown_with_pictures(&mut self, path: &Path, width: u16) -> markdown::Page {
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

    /// Reads a file or shows a picture fullscreen. From the inline view it takes the whole
    /// terminal, and gives it back when it closes.
    pub(crate) fn view(&mut self, path: PathBuf) {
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
    pub(crate) fn view_back(&mut self) {
        match self.view_back.pop() {
            Some((path, scroll)) => self.show_doc(path, scroll),
            None => self.close_view(),
        }
    }

    /// Switches the viewer to another file, laid out afresh.
    pub(crate) fn show_doc(&mut self, path: PathBuf, scroll: usize) {
        self.view_find = None;
        self.view_diff = false;
        self.view_lines = None;
        self.doc_pics.clear();
        self.view_hover = None;
        self.mode = Mode::View { path, scroll };
    }

    /// Follows a link clicked in the markdown being read: #heading scrolls there, a file opens in
    /// the viewer (back comes back) or its app, a folder closes the viewer and goes in, and
    /// anything on the web goes to the browser.
    pub(crate) fn follow(&mut self, url: &str) {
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
    pub(crate) fn goto_anchor(&mut self, anchor: &str) {
        let line = self.view_anchors.iter().find(|(a, _)| a == anchor).map(|(_, l)| *l);
        match (line, &mut self.mode) {
            (Some(l), Mode::View { scroll, .. }) if self.view_lines.is_some() => *scroll = l,
            _ if self.view_lines.is_none() => self.view_goto = Some(anchor.to_string()),
            _ => self.flash(format!("no heading #{anchor} here")),
        }
    }

    pub(crate) fn view_button(&mut self, b: ViewBtn) {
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
            ViewBtn::Search => self.view_find = Some(Find { q: String::new(), typing: true, hits: Vec::new(), at: 0 }),
            ViewBtn::Diff => self.toggle_diff(),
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
    pub(crate) fn pump_code(&mut self, path: &Path) {
        let diff = self.view_diff;
        if self.code_src.as_ref().is_none_or(|c| c.0 != path) || self.code_diff != diff {
            self.code_diff = diff;
            let (tx, rx) = mpsc::channel();
            let p = path.to_path_buf();
            if diff {
                self.code_src = Some((p.clone(), vec![Line::from("reading what changed…".fg(pal::DIM))], "what changed".into()));
                thread::spawn(move || {
                    let (lines, say) = code::diff(&p).map_or((None, String::new()), |(l, s)| (Some(l), s));
                    let _ = tx.send((p, true, lines, say));
                });
            } else {
                let src = code::read(path, VIEW_MAX as usize);
                self.code_src = Some((p.clone(), src.lines, src.status));
                thread::spawn(move || {
                    let coloured = code::colour(&p);
                    let _ = tx.send((p, false, coloured, String::new()));
                });
            }
            self.code_rx = Some(rx);
        }
        let Some(Ok((p, was_diff, lines, say))) = self.code_rx.as_ref().map(|rx| rx.try_recv()) else { return };
        self.code_rx = None;
        let Some(c) = self.code_src.as_mut().filter(|c| c.0 == p && was_diff == self.code_diff) else { return };
        match (was_diff, lines) {
            (true, Some(lines)) => {
                c.1 = lines;
                c.2 = say;
            }
            (true, None) => {
                c.1 = vec![Line::from("nothing has changed since the last commit (or git doesn't know this folder); d shows the file".fg(pal::DIM))];
                c.2 = "what changed: nothing".into();
            }
            // bat drops a last empty line, and gives up on a file that isn't text; then keep plain
            (false, Some(lines)) if lines.len() + 1 >= c.1.len() => c.1 = lines,
            _ => return,
        }
        self.view_lines = None;
    }

    /// d: what changed in the file since the last commit, and back to the file.
    pub(crate) fn toggle_diff(&mut self) {
        self.view_diff = !self.view_diff;
        self.view_lines = None;
        self.view_sel = None;
        self.view_find = None;
        if let Mode::View { scroll, .. } = &mut self.mode {
            *scroll = 0;
        }
    }

    /// Where `q` is in the document, row by row, leaving out gutters and bullets. Capitals in it
    /// make it match case; otherwise it doesn't.
    fn find_hits(&self, q: &str) -> Vec<(usize, u16, u16)> {
        let Some((_, _, lines)) = &self.view_lines else { return Vec::new() };
        let exact = q.chars().any(char::is_uppercase);
        let fold = |c: char| if exact { c } else { c.to_lowercase().next().unwrap_or(c) };
        let want: Vec<char> = q.chars().map(fold).collect();
        let mut hits = Vec::new();
        if want.is_empty() {
            return hits;
        }
        for (row, line) in lines.iter().enumerate() {
            let start = self.view_info.get(row).map_or(0, |r| r.start);
            let cells: Vec<(u16, char)> = code::cells(line).into_iter().filter(|(x, _)| *x >= start).collect();
            let chars: Vec<char> = cells.iter().map(|(_, c)| fold(*c)).collect();
            let mut i = 0;
            while i + want.len() <= chars.len() {
                if chars[i..i + want.len()] == want[..] {
                    let (lx, lc) = cells[i + want.len() - 1];
                    hits.push((row, cells[i].0, lx + unicode_width::UnicodeWidthChar::width(lc).unwrap_or(1) as u16));
                    i += want.len();
                } else {
                    i += 1;
                }
            }
        }
        hits
    }

    /// Finds the search again (it was typed into, or the page was laid out again), and with
    /// `jump`, shows the first match from what's on screen down.
    pub(crate) fn find_update(&mut self, jump: bool) {
        let Some(q) = self.view_find.as_ref().map(|f| f.q.clone()) else { return };
        let hits = self.find_hits(&q);
        let top = match &self.mode {
            Mode::View { scroll, .. } => *scroll,
            _ => 0,
        };
        let at = hits.iter().position(|h| h.0 >= top).unwrap_or(0);
        if let Some(f) = &mut self.view_find {
            f.hits = hits;
            f.at = at;
        }
        if jump {
            self.find_show();
        }
    }

    /// n and N: the next or the previous match, round to the start or the end.
    pub(crate) fn find_step(&mut self, forward: bool) {
        let Some(f) = &mut self.view_find else { return };
        let n = f.hits.len();
        if n == 0 {
            return;
        }
        f.at = if forward { (f.at + 1) % n } else { (f.at + n - 1) % n };
        self.find_show();
    }

    /// Scrolls so the match being shown is on screen, a third of the way down.
    fn find_show(&mut self) {
        let Some(row) = self.view_find.as_ref().and_then(|f| f.hits.get(f.at)).map(|h| h.0) else { return };
        let rows = self.view_rows;
        if let Mode::View { scroll, .. } = &mut self.mode
            && (row < *scroll || row >= *scroll + rows)
        {
            *scroll = row.saturating_sub(rows / 3);
        }
    }

    pub(crate) fn close_view(&mut self) {
        self.mode = Mode::Browse;
        self.view_sel = None;
        self.view_find = None;
        self.view_diff = false;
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
    pub(crate) fn zoom_by(&mut self, f: f64) {
        let Mode::View { path, .. } = &self.mode else { return };
        let Some(pic) = self.pictures.get(path) else { return };
        let fit = pictures::fit_scale(self.view_area, cell_px(), pic.full, true);
        let now = self.pic_view.zoom.unwrap_or(fit);
        let next = (now * f).min(32.0);
        self.pic_view.zoom = if f < 1.0 && next <= fit * 1.01 { None } else { Some(next) };
        self.keep_in_view();
    }

    /// Zooms to `scale` screen pixels per picture pixel (1 shows it pixel for pixel).
    pub(crate) fn zoom_to(&mut self, scale: f64) {
        self.pic_view.zoom = Some(scale);
        self.keep_in_view();
    }

    /// Moves around a zoomed picture by a fifth of the screen, `dx` and `dy` being -1, 0 or 1.
    pub(crate) fn pan(&mut self, dx: f64, dy: f64) {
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
    pub(crate) fn drag_picture(&mut self, col: u16, row: u16) {
        let Mode::View { path, .. } = &self.mode else { return };
        let (Some((c0, r0, start)), Some(scale), Some(pic)) = (self.pic_view.drag, self.pic_view.zoom, self.pictures.get(path)) else { return };
        let (cw, ch) = cell_px();
        let dx = (col as f64 - c0 as f64) * cw / scale / pic.full.0.max(1) as f64;
        let dy = (row as f64 - r0 as f64) * ch / scale / pic.full.1.max(1) as f64;
        self.pic_view.center = (start.0 - dx, start.1 - dy);
        self.keep_in_view();
    }

    /// Keeps a zoomed picture's middle where the picture still fills the screen.
    pub(crate) fn keep_in_view(&mut self) {
        let Mode::View { path, .. } = &self.mode else { return };
        let Some(pic) = self.pictures.get(path) else { return };
        let scale = self.pic_view.zoom.unwrap_or(1.0);
        self.pic_view.center = pictures::clamp_center(self.view_area, cell_px(), pic.full, scale, self.pic_view.center);
    }

    /// Pictures fetched from the web: once a few have come in (or a moment has passed), the page
    /// is laid out again with room for them, keeping your place.
    pub(crate) fn pump_web(&mut self) {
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
    pub(crate) fn animate(&mut self) {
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
    pub(crate) fn animating(&self) -> bool {
        matches!(&self.mode, Mode::View { path, .. } if !self.pic_view.paused && self.pictures.get(path).is_some_and(|p| p.frames.len() > 1))
    }

    /// The next or previous picture in the folder, with the listing's cursor following along.
    pub(crate) fn view_step(&mut self, forward: bool) {
        let pics: Vec<bool> = self.entries.iter().map(|e| !e.dir && preview::is_image(&e.path)).collect();
        if let Some(i) = neighbour(&pics, self.sel, forward) {
            self.sel = i;
            self.mode = Mode::View { path: self.entries[i].path.clone(), scroll: 0 };
        }
    }

    pub(crate) fn view_scroll(&mut self, by: isize) {
        if let Mode::View { scroll, .. } = &mut self.mode {
            *scroll = scroll.saturating_add_signed(by); // the draw clamps it to the end
        }
    }

    /// A key in the viewer.
    pub(crate) fn view_key(&mut self, ch: Option<char>, combo: KeyCombination) {
        // typing a search: the keys are for it
        if let Some(f) = self.view_find.as_mut().filter(|f| f.typing) {
            match (ch, combo) {
                (Some(c), _) => {
                    f.q.push(c);
                    self.find_update(true);
                }
                (_, key!(backspace)) => {
                    f.q.pop();
                    if f.q.is_empty() {
                        self.view_find = None;
                    } else {
                        self.find_update(true);
                    }
                }
                (_, key!(enter)) => f.typing = false,
                (_, key!(down) | key!(tab)) => self.find_step(true),
                (_, key!(up)) => self.find_step(false),
                (_, key!(esc)) => self.view_find = None,
                _ => {}
            }
            return;
        }
        let Mode::View { path, .. } = &self.mode else { return };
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
            (Some('/'), _) if !pic => self.view_find = Some(Find { q: String::new(), typing: true, hits: Vec::new(), at: 0 }),
        (Some('n'), _) if !pic && self.view_find.is_some() => self.find_step(true),
        (Some('N'), _) if !pic && self.view_find.is_some() => self.find_step(false),
        (Some('d'), _) if !pic => self.toggle_diff(),
        (_, key!(esc)) if self.view_find.is_some() => self.view_find = None,
        (_, key!(esc)) if self.view_sel.is_some() => self.view_sel = None,
            (Some('y'), _) if self.view_sel.is_some() => self.copy_selection(),
        (_, key!(ctrl - a)) if !pic => self.select_all(),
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

    /// The mouse in the viewer: buttons, links, the scrollbar, selecting text, and pictures.
    pub(crate) fn view_mouse(&mut self, m: MouseEvent) {
        let Mode::View { path, .. } = &self.mode else { return };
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
            MouseEventKind::Down(MouseButton::Right) => {
                let items = menu::doc_items(self.view_sel.is_some(), pic, self.view_diff);
                let path = path.clone();
                self.open_menu(items, (m.column, m.row), path);
            }
            MouseEventKind::Down(MouseButton::X1) => self.view_back(),
            _ => {}
        }
    }

    /// The row of the document and its column at this cell of the viewer, when it's on the text.
    pub(crate) fn doc_cell(&self, col: u16, row: u16) -> Option<(usize, u16)> {
        let r = self.doc_rect;
        let len = self.view_lines.as_ref().map_or(0, |l| l.2.len());
        let at = self.doc_row(col, row).filter(|&i| i < len)?;
        Some((at, col - r.x))
    }

    pub(crate) fn sel_press(&mut self, col: u16, row: u16, link: Option<String>) {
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

    pub(crate) fn sel_drag(&mut self, col: u16, row: u16) {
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

    pub(crate) fn sel_release(&mut self) {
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
    pub(crate) fn sel_edge(&mut self) {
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

    /// Selects the whole document (ctrl a), ready for y to copy.
    pub(crate) fn select_all(&mut self) {
        let len = self.view_lines.as_ref().map_or(0, |l| l.2.len());
        if len == 0 {
            return;
        }
        self.view_sel = Some(DocSel { anchor: (0, 0), head: (len - 1, u16::MAX - 1), held: false, moved: true, link: None, edge: 0, edge_at: Instant::now() });
    }

    /// The selected text, in order, without gutters, bullets or bars; rows that wrap are joined.
    pub(crate) fn selection_text(&self) -> String {
        let (Some(s), Some((path, _, lines))) = (&self.view_sel, &self.view_lines) else { return String::new() };
        let (a, b) = if s.anchor <= s.head { (s.anchor, s.head) } else { (s.head, s.anchor) };
        // markdown wraps at a space, which goes back in; code wraps anywhere
        let join = if is_markdown(path) { " " } else { "" };
        code::selected_text(lines, &self.view_info, a, (b.0, b.1.saturating_add(1)), join)
    }

    /// Puts the selection on the clipboard: wl-copy, xclip or pbcopy, or the terminal itself
    /// (OSC 52) when there's none of them.
    pub(crate) fn copy_selection(&mut self) {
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
    pub(crate) fn doc_row(&self, col: u16, row: u16) -> Option<usize> {
        let Mode::View { scroll, .. } = &self.mode else { return None };
        let r = self.doc_rect;
        (col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height).then(|| scroll + usize::from(row - r.y))
    }

    /// The link drawn at this cell of the viewer, if there is one.
    pub(crate) fn link_at(&self, col: u16, row: u16) -> Option<&markdown::Link> {
        let Mode::View { scroll, .. } = &self.mode else { return None };
        let r = self.doc_rect;
        if col < r.x || row < r.y || row >= r.y + r.height {
            return None;
        }
        let (line, x) = (scroll + usize::from(row - r.y), col - r.x);
        self.view_links.iter().find(|l| l.line == line && (l.x0..l.x1).contains(&x))
    }

    /// Moves the document so the scrollbar's thumb is centred on this row.
    pub(crate) fn drag_to(&mut self, row: u16) {
        let Some((_, top, rows, len)) = self.scrollbar else { return };
        if let Mode::View { scroll, .. } = &mut self.mode {
            *scroll = scroll_for(usize::from(row.saturating_sub(top)), rows, len);
        }
    }

    /// The viewer: the file's name on top, then the text (centred, at most 100 wide so lines stay
    /// readable) or the picture, and the keys along the bottom.
    pub(crate) fn draw_view(&mut self, f: &mut Frame) {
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
            let md = is_markdown(&path) && !self.view_diff;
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
                self.find_update(false);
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
            // the search's matches, the one shown brightest
            if let Some(find) = &self.view_find {
                let buf = f.buffer_mut();
                for (k, &(row, x0, x1)) in find.hits.iter().enumerate() {
                    if row < scroll || row >= scroll + rows {
                        continue;
                    }
                    let st = if k == find.at { Style::new().fg(Color::Rgb(0x16, 0x1a, 0x17)).bg(pal::AMBER) } else { Style::new().bg(Color::Rgb(0x5a, 0x48, 0x22)) };
                    for x in x0..x1.min(text.width) {
                        buf[(text.x + x, text.y + (row - scroll) as u16)].set_style(st);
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
                (format!("{at}  ·  {size} "), vec![("↑", ViewBtn::Up), ("↓", ViewBtn::Down), ("pgup", ViewBtn::PageUp), ("pgdn", ViewBtn::PageDown), ("/ search", ViewBtn::Search), ("d changes", ViewBtn::Diff), ("o in its app", ViewBtn::Open), (back, ViewBtn::Back)])
            } else {
                // lines of the file, not rows on screen, which wrapping makes more of
                let n = self.code_src.as_ref().map_or(0, |c| c.1.len());
                let first = self.view_info.get(scroll).map_or(0, |r| r.src) + 1;
                let last = self.view_info.get((scroll + rows).min(len).saturating_sub(1)).map_or(0, |r| r.src) + 1;
                let at = if len > rows { format!("lines {first}–{last} of {}", thousands(n)) } else { format!("{} line{}", thousands(n), if n == 1 { "" } else { "s" }) };
                let what = self.code_src.as_ref().map_or(String::new(), |c| c.2.clone());
                let d = if self.view_diff { "d the file" } else { "d changes" };
                let keys = vec![("↑", ViewBtn::Up), ("↓", ViewBtn::Down), ("pgup", ViewBtn::PageUp), ("pgdn", ViewBtn::PageDown), ("g top", ViewBtn::Top), ("G end", ViewBtn::End), ("/ search", ViewBtn::Search), (d, ViewBtn::Diff), ("o in its app", ViewBtn::Open), (back, ViewBtn::Back)];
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
        // a search: what it's for and which match this is
        let info = match &self.view_find {
            Some(f) if !f.q.is_empty() && f.hits.is_empty() => format!("no “{}”  ·  {info}", f.q),
            Some(f) if !f.q.is_empty() => format!("“{}” {} of {}  ·  {info}", f.q, f.at + 1, f.hits.len()),
            _ => info,
        };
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
        // typing a search, the bottom line is where it's typed
        if let Some(find) = self.view_find.as_ref().filter(|f| f.typing) {
            self.view_buttons.clear();
            let count = if find.q.is_empty() { String::new() } else if find.hits.is_empty() { "   no match".into() } else { format!("   {} of {}", find.at + 1, find.hits.len()) };
            spans = vec![
                "    /".fg(pal::AMBER).bold(),
                find.q.clone().fg(pal::TEXT),
                "▏".fg(pal::AMBER),
                count.fg(pal::DIM),
                "   ↓ ↑ next, previous  ·  enter keeps it, n N go on  ·  esc".fg(pal::FAINT),
            ];
        }
        f.render_widget(Paragraph::new(Line::from(spans)), foot);
    }
}

/// A pan step: a fifth of what shows, as a fraction of the picture.
pub(crate) fn a_fraction(shown: f64) -> f64 {
    (shown / 5.0).min(0.5)
}

/// Tallest a picture in markdown gets, in rows.
pub(crate) const PICTURE_ROWS: u16 = 40;

/// A terminal cell's size in pixels (a guess when the terminal won't say).
pub(crate) fn cell_px() -> (f64, f64) {
    terminal::window_size()
        .ok()
        .filter(|s| s.width > 0 && s.columns > 0 && s.height > 0 && s.rows > 0)
        .map_or((10.0, 20.0), |s| (s.width as f64 / s.columns as f64, s.height as f64 / s.rows as f64))
}

/// A `w` by `h` pixel picture in cells: as wide as it is (never blown up) up to `avail`
/// columns, at most `max_rows` tall, keeping its shape.
pub(crate) fn fit_cells(w: u32, h: u32, avail: usize, cw: f64, ch: f64, max_rows: u16) -> (u16, u16) {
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
pub(crate) fn picture_path(url: &str, base: &Path) -> Option<PathBuf> {
    local_path(url, base).filter(|p| p.is_file() && preview::is_image(p))
}

/// Where a link in a document points on this machine: relative to the document's folder,
/// absolute, or file://, with %20 and the like decoded and any #anchor dropped. None for web
/// links and for things that aren't there.
pub(crate) fn local_path(url: &str, base: &Path) -> Option<PathBuf> {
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
pub(crate) fn thumb(rows: usize, len: usize, scroll: usize) -> (usize, usize) {
    if len <= rows {
        return (0, rows);
    }
    let size = (rows * rows / len).clamp(1, rows);
    let room = rows - size;
    ((((scroll * room) as f64 / (len - rows) as f64).round() as usize).min(room), size)
}

/// How far down to scroll so the thumb is centred on row `y` of the scrollbar.
pub(crate) fn scroll_for(y: usize, rows: usize, len: usize) -> usize {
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
pub(crate) fn visible(line: usize, rows: u16, scroll: usize, height: usize) -> Option<(u16, u16, usize)> {
    let (start, end) = (line.max(scroll), (line + rows as usize).min(scroll + height));
    (start < end).then(|| ((start - line) as u16, (end - start) as u16, start - scroll))
}

/// The next (or previous) index after `from` whose flag is set.
pub(crate) fn neighbour(flags: &[bool], from: usize, forward: bool) -> Option<usize> {
    if forward {
        (from + 1..flags.len()).find(|&i| flags[i])
    } else {
        (0..from.min(flags.len())).rev().find(|&i| flags[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
