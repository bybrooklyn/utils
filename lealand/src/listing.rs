//! Moving between folders, and what's known about the folders in them: the listing read on
//! the lister's thread, folder sizes from the walks, and the fullscreen preview pane.

use super::*;

impl App {
    /// A folder's total size and file count, added up in the background; None until known.
    /// A total older than a few minutes still shows while it's added up again.
    pub(crate) fn folder_size(&mut self, path: &Path) -> Option<(u64, u64)> {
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
    pub(crate) fn pump_sizes(&mut self) {
        while let Ok(m) = self.walker.rx.try_recv() {
            match m {
                scan::Size::Count(p, n) => {
                    self.counts.insert(p, n);
                }
                scan::Size::Total(p, t) => {
                    self.walking.remove(&p);
                    // sorted by size, the listing moves as the totals come in (a few times a second at most)
                    if self.sort == Sort::Size && p.parent() == Some(self.dir.as_path()) {
                        self.resort_at.get_or_insert_with(Instant::now);
                    }
                    self.sizes.insert(p, (t, Instant::now()));
                }
            }
        }
    }

    /// Forgets what's known about a path and everything above it, after it changed.
    pub(crate) fn forget_size(&mut self, path: &Path) {
        for p in path.ancestors() {
            self.sizes.remove(p);
            self.counts.remove(p);
        }
    }

    /// Reads the folder again (after a command may have changed it), keeping the cursor's file.
    /// What it held may have changed size too.
    pub(crate) fn refresh(&mut self) {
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
    pub(crate) fn reload(&mut self, select: Select) {
        let dir = self.dir.clone();
        self.load(dir, select);
        self.git_rx = Some(git_status(self.dir.clone()));
    }

    /// Goes into a folder, with the cursor on `select` (a name in it) or the top.
    pub(crate) fn go(&mut self, dir: PathBuf, select: Option<String>, remember: bool) {
        self.go_to(dir, select.map_or(Select::Top, Select::Name), remember);
    }

    /// Goes into a folder. It's read on the lister's thread: a quick one is in before the next
    /// frame, and a slow one shows `reading…` while keys still work.
    pub(crate) fn go_to(&mut self, dir: PathBuf, select: Select, remember: bool) {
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
        self.filter = None; // a filter is for the folder it was typed in
        if matches!(self.mode, Mode::Filter) {
            self.mode = Mode::Browse;
        }
        self.marked.clear(); // marks are for the folder they were made in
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
                self.all.clear();
                self.sel = 0;
                self.widths = None;
                self.reading = Some((id, select));
            }
        }
    }

    /// Asks for this folder's entries and takes them if they come quickly, or else when they do.
    pub(crate) fn load(&mut self, dir: PathBuf, select: Select) {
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
    pub(crate) fn land(&mut self, entries: Vec<Entry>, select: Select) {
        self.all = entries;
        if self.sort == Sort::Size {
            self.walk_all();
        }
        self.arrange(Some(select));
        self.reading = None;
        self.read_err = None;
    }

    /// The listing as it shows: the folder sorted the way it's set to and filtered by what was
    /// typed after ctrl f, with the cursor on `select`, or on the same file as before.
    pub(crate) fn arrange(&mut self, select: Option<Select>) {
        let keep = self.selected().map(|e| e.path.clone());
        let f = self.filter.as_deref().unwrap_or("").to_lowercase();
        let mut v: Vec<Entry> = self.all.iter().filter(|e| f.is_empty() || e.name.to_lowercase().contains(&f)).cloned().collect();
        match self.sort {
            Sort::Name => {} // as read: folders, then files, then dotfiles, file2 before file10
            Sort::Size => {
                let size = |e: &Entry| if e.dir { self.sizes.get(&e.path).and_then(|s| s.0).map_or(0, |t| t.0) } else { e.size };
                v.sort_by_key(|e| std::cmp::Reverse(size(e)));
            }
            Sort::Date => v.sort_by_key(|e| std::cmp::Reverse(e.mtime)),
        }
        let last = v.len().saturating_sub(1);
        self.sel = match select {
            Some(Select::Top) => 0,
            Some(Select::Name(n)) => v.iter().position(|e| e.name == n).unwrap_or(0),
            Some(Select::Path(p)) => v.iter().position(|e| e.path == p).unwrap_or(0),
            Some(Select::Index(i)) => i.min(last),
            Some(Select::Keep(n, i)) => v.iter().position(|e| e.name == n).unwrap_or(i.min(last)),
            None => keep.and_then(|k| v.iter().position(|e| e.path == k)).unwrap_or(self.sel.min(last)),
        };
        self.entries = v;
        self.widths = None;
    }

    /// ctrl s: name, then size, then date, then name again.
    pub(crate) fn cycle_sort(&mut self) {
        self.set_sort(self.sort.next());
    }

    pub(crate) fn set_sort(&mut self, s: Sort) {
        self.sort = s;
        if s == Sort::Size {
            self.walk_all();
        }
        self.arrange(None);
    }

    /// Asks for every folder's total here, not only the ones on screen, to sort them by size.
    fn walk_all(&mut self) {
        let dirs: Vec<PathBuf> = self.all.iter().filter(|e| e.dir).map(|e| e.path.clone()).collect();
        for d in dirs {
            self.folder_size(&d);
        }
    }

    /// A folder that took a while to read has come in.
    pub(crate) fn pump_listing(&mut self) {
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
    pub(crate) fn pump_previews(&mut self) {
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
    pub(crate) fn go_back(&mut self) {
        let Some(prev) = pop_live(&mut self.back, &self.dir) else { return };
        let here = self.dir.clone();
        self.go_to(prev, Select::Path(here.clone()), false);
        if self.dir != here {
            self.fwd.push(here);
        }
    }

    /// Undoes a go_back (the mouse's forward button).
    pub(crate) fn go_forward(&mut self) {
        let Some(next) = pop_live(&mut self.fwd, &self.dir) else { return };
        let here = self.dir.clone();
        self.go_to(next, Select::Path(here.clone()), false);
        if self.dir != here {
            self.back.push(here);
        }
    }

    pub(crate) fn step(&mut self, by: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.sel = (self.sel as isize + by).clamp(0, last.max(0)) as usize;
    }

    /// How many things are in a folder, as the walk that adds it up found; … until then.
    pub(crate) fn count(&self, p: &Path) -> String {
        let Some(n) = self.counts.get(p) else { return "…".into() };
        match *n {
            None => "-".into(),
            Some(0) => "empty".into(),
            Some(1) => "1 item".into(),
            Some(n) => format!("{n} items"),
        }
    }
}
