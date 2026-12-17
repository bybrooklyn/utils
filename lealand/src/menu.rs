//! The right-click menu: on a row (what can be done with that file or folder), on the empty part
//! of the listing (what can be done in the folder), and in the viewer (copying, opening, going
//! back). It opens next to the pointer over whatever is showing, and each item has a letter.

use super::*;

/// What a menu offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Item {
    // a row
    View,
    Open,
    OpenWith,
    Rename,
    CopyPath,
    Trash,
    Mark,
    Copy,
    Cut,
    PasteInto,
    Changes,
    // the folder
    NewFolder,
    FolderWith,
    FolderPath,
    Refresh,
    Sort(Sort),
    Filter,
    Paste,
    MarkAll,
    Undo,
    // the viewer
    CopyText,
    SelectAll,
    Search,
    Diff,
    Undiff,
    OpenApp,
    Back,
}

impl Item {
    /// The key that picks it, and its name.
    pub(crate) fn label(self) -> (char, &'static str) {
        match self {
            Item::View => ('v', "view"),
            Item::Open => ('o', "open"),
            Item::OpenWith => ('w', "open with…"),
            Item::Rename => ('r', "rename"),
            Item::CopyPath => ('p', "copy path"),
            Item::Trash => ('t', "trash"),
            Item::Mark => ('m', "mark / unmark"),
            Item::Copy => ('c', "copy"),
            Item::Cut => ('x', "cut, to move"),
            Item::PasteInto => ('v', "paste into it"),
            Item::Changes => ('d', "what changed (git)"),
            Item::NewFolder => ('n', "new folder here"),
            Item::FolderWith => ('w', "open this folder with…"),
            Item::FolderPath => ('p', "copy this folder's path"),
            Item::Refresh => ('r', "read it again"),
            Item::Sort(Sort::Name) => ('s', "sort by name"),
            Item::Sort(Sort::Size) => ('s', "sort by size"),
            Item::Sort(Sort::Date) => ('s', "sort by date"),
            Item::Filter => ('f', "show only names with…"),
            Item::Paste => ('v', "paste here"),
            Item::MarkAll => ('a', "mark everything"),
            Item::Undo => ('u', "undo"),
            Item::CopyText => ('c', "copy"),
            Item::SelectAll => ('a', "select all"),
            Item::Search => ('/', "search…"),
            Item::Diff => ('d', "what changed (git)"),
            Item::Undiff => ('d', "the file itself"),
            Item::OpenApp => ('o', "open in its app"),
            Item::Back => ('b', "back"),
        }
    }
}

/// An open menu: its items, the one picked, where it was asked for (the pointer, in the
/// terminal's cells), where it was drawn, and the file it's about.
pub(crate) struct Menu {
    pub items: Vec<Item>,
    pub sel: usize,
    pub at: (u16, u16),
    pub area: Rect,
    pub path: PathBuf,
}

/// What a row's menu offers for a folder, or a file (with View when the viewer can show it),
/// and pasting into a folder when something's waiting to be pasted.
pub(crate) fn row_items(dir: bool, viewable: bool, can_paste: bool, changed: bool) -> Vec<Item> {
    let mut v = Vec::new();
    if !dir && viewable {
        v.push(Item::View);
    }
    if !dir && changed {
        v.push(Item::Changes);
    }
    v.extend([Item::Open, Item::OpenWith, Item::Mark, Item::Copy, Item::Cut]);
    if dir && can_paste {
        v.push(Item::PasteInto);
    }
    v.extend([Item::Rename, Item::CopyPath, Item::Trash]);
    v
}

/// What the folder's menu offers, on the empty part of the listing.
pub(crate) fn folder_items(can_paste: bool, can_undo: bool, next_sort: Sort) -> Vec<Item> {
    let mut v = vec![Item::NewFolder];
    if can_paste {
        v.push(Item::Paste);
    }
    v.extend([Item::Sort(next_sort), Item::Filter, Item::MarkAll]);
    if can_undo {
        v.push(Item::Undo);
    }
    v.extend([Item::FolderWith, Item::FolderPath, Item::Refresh]);
    v
}

/// What the viewer's menu offers; copying only when something is selected.
pub(crate) fn doc_items(selected: bool, picture: bool, diff: bool) -> Vec<Item> {
    let mut v = Vec::new();
    if selected {
        v.push(Item::CopyText);
    }
    if !picture {
        v.extend([Item::SelectAll, Item::Search, if diff { Item::Undiff } else { Item::Diff }]);
    }
    v.extend([Item::OpenApp, Item::CopyPath, Item::Back]);
    v
}

/// Where a `w` by `h` menu goes for a click at `at`: just below and right of it, or above it
/// when there's no room below, and always inside `area`.
pub(crate) fn menu_rect(at: (u16, u16), w: u16, h: u16, area: Rect) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let x = at.0.clamp(area.x, area.x + area.width - w);
    let below = at.1 + 1;
    let y = if below + h <= area.y + area.height { below.max(area.y) } else { at.1.saturating_sub(h).max(area.y) };
    Rect { x, y, width: w, height: h }
}

impl App {
    /// Opens a menu at the pointer (in the terminal's cells) about `path`.
    pub(crate) fn open_menu(&mut self, items: Vec<Item>, at: (u16, u16), path: PathBuf) {
        self.pending.clear();
        self.menu = Some(Menu { items, sel: 0, at, area: Rect::default(), path });
    }

    /// A right-click in the listing: a row's menu on a row, the folder's anywhere else.
    pub(crate) fn right_click(&mut self, m: &MouseEvent) {
        // above the inline view is the shell's scrollback, not ll's
        let f = self.frame;
        if m.column < f.x || m.column >= f.x + f.width || m.row < f.y || m.row >= f.y + f.height {
            return;
        }
        let row = m.row.checked_sub(self.body_top).map(usize::from).filter(|&r| r < self.rows).map(|r| self.scroll + r).filter(|&i| i < self.entries.len());
        match row {
            Some(i) => {
                self.sel = i;
                self.click_at = None;
                let paste = self.register.is_some();
                let e = &self.entries[i];
                let changed = self.git.contains_key(&e.name);
                let items = row_items(e.dir, !e.dir && viewable(&e.path, e.size), paste, changed);
                let path = e.path.clone();
                self.open_menu(items, (m.column, m.row), path);
            }
            None => {
                let items = folder_items(self.register.is_some(), !self.undo.is_empty(), self.sort.next());
                self.open_menu(items, (m.column, m.row), self.dir.clone());
            }
        }
    }

    /// A key while the menu is open: ↑ ↓ and enter, or an item's letter; esc closes it.
    pub(crate) fn menu_key(&mut self, ch: Option<char>, combo: KeyCombination) {
        let Some(menu) = &mut self.menu else { return };
        let n = menu.items.len();
        match (ch, combo) {
            (_, key!(up)) => menu.sel = (menu.sel + n - 1) % n,
            (_, key!(down)) => menu.sel = (menu.sel + 1) % n,
            (_, key!(enter) | key!(right)) => {
                let it = menu.items[menu.sel];
                self.menu_run(it);
            }
            (Some(c), _) => {
                if let Some(it) = menu.items.iter().copied().find(|it| it.label().0 == c) {
                    self.menu_run(it);
                }
            }
            (_, key!(esc) | key!(left)) => self.menu = None,
            _ => {}
        }
    }

    /// The mouse while the menu is open. True when the menu took the event; a click outside it
    /// closes it, and a right-click somewhere else opens one there instead.
    pub(crate) fn menu_mouse(&mut self, m: &MouseEvent) -> bool {
        let Some(menu) = &mut self.menu else { return false };
        let a = menu.area;
        // the rows inside the border
        let inside = m.column > a.x && m.column + 1 < a.x + a.width && m.row > a.y && m.row + 1 < a.y + a.height;
        let row = usize::from(m.row.saturating_sub(a.y + 1));
        match m.kind {
            MouseEventKind::Moved if inside && row < menu.items.len() => menu.sel = row,
            MouseEventKind::Down(MouseButton::Left) if inside && row < menu.items.len() => {
                let it = menu.items[row];
                self.menu_run(it);
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.menu = None;
                return false; // the click goes on, and opens a menu where it is
            }
            MouseEventKind::Down(_) if !inside => self.menu = None,
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) | MouseEventKind::Moved => {}
            _ => {}
        }
        true
    }

    pub(crate) fn menu_run(&mut self, it: Item) {
        let Some(menu) = self.menu.take() else { return };
        let path = menu.path;
        let dir = path.is_dir() && !platform::is_bundle(&path);
        match it {
            Item::View => self.view(path),
            Item::Open if dir => self.go(path, None, true),
            Item::Open => self.open(path, false),
            Item::OpenWith | Item::FolderWith => self.open(path, true),
            Item::Rename => {
                let text = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                self.mode = Mode::Rename { from: path, text };
            }
            Item::CopyPath | Item::FolderPath => self.copy(&path),
            Item::Trash => self.mode = Mode::Confirm(self.targets_for(&path)),
            Item::Mark => {
                match self.marked.iter().position(|p| *p == path) {
                    Some(i) => {
                        self.marked.remove(i);
                    }
                    None => self.marked.push(path),
                }
            }
            Item::Copy => self.yank(self.targets_for(&path), false),
            Item::Cut => self.yank(self.targets_for(&path), true),
            Item::PasteInto | Item::Paste => self.paste(path),
            Item::MarkAll => self.mark_all(),
            Item::Sort(s) => self.set_sort(s),
            Item::Filter => {
                self.filter.get_or_insert_with(String::new);
                self.mode = Mode::Filter;
            }
            Item::Undo => self.undo_last(),
            Item::NewFolder => self.act(Action::Mkdir(None)),
            Item::Refresh => self.refresh(),
            Item::CopyText => self.copy_selection(),
            Item::SelectAll => self.select_all(),
            Item::Search => self.view_find = Some(viewer::Find { q: String::new(), typing: true, hits: Vec::new(), at: 0 }),
            Item::Diff | Item::Undiff => self.toggle_diff(),
            Item::Changes => {
                self.view(path);
                self.view_diff = true;
            }
            Item::OpenApp => {
                self.close_view();
                self.open(path, false);
            }
            Item::Back => self.view_back(),
        }
    }

    /// The menu, over whatever is showing, next to where it was asked for.
    pub(crate) fn draw_menu(&mut self, f: &mut Frame) {
        let Some(menu) = &mut self.menu else { return };
        let area = f.area();
        let w = menu.items.iter().map(|i| i.label().1.width()).max().unwrap_or(0) as u16 + 8;
        let r = menu_rect(menu.at, w, menu.items.len() as u16 + 2, area);
        let lines: Vec<Line> = menu
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                let (k, name) = it.label();
                let l = Line::from(vec![format!(" {k}  ").fg(pal::AMBER), name.fg(if *it == Item::Trash { pal::RED } else { pal::TEXT })]);
                if i == menu.sel { l.style(Style::new().bg(pal::SEL)) } else { l }
            })
            .collect();
        let block = ratatui::widgets::Block::bordered().border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::new().fg(pal::FAINT));
        f.render_widget(ratatui::widgets::Clear, r);
        f.render_widget(Paragraph::new(lines).block(block), r);
        menu.area = r;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_offer_the_right_things() {
        assert_eq!(row_items(true, false, false, false)[0], Item::Open);
        assert_eq!(row_items(false, true, false, false)[0], Item::View);
        assert!(!row_items(false, false, true, false).contains(&Item::View));
        assert!(row_items(true, false, true, false).contains(&Item::PasteInto));
        assert!(!row_items(false, false, true, false).contains(&Item::PasteInto)); // only into a folder
        assert!(row_items(false, true, false, true).contains(&Item::Changes));
        assert!(!row_items(true, false, false, true).contains(&Item::Changes)); // not for a folder
        assert!(!folder_items(false, false, Sort::Size).contains(&Item::Paste));
        assert!(doc_items(true, false, false).contains(&Item::CopyText));
        assert!(!doc_items(false, false, false).contains(&Item::CopyText));
        assert!(!doc_items(false, true, false).contains(&Item::SelectAll));
        assert!(doc_items(false, false, true).contains(&Item::Undiff));
        // in every menu, each item's key is different, so a letter always means one thing
        for items in [row_items(false, true, true, true), row_items(true, false, true, false), folder_items(true, true, Sort::Size), doc_items(true, false, false)] {
            let keys: Vec<char> = items.iter().map(|i| i.label().0).collect();
            assert!(keys.iter().all(|k| keys.iter().filter(|o| *o == k).count() == 1), "{items:?}");
        }
    }

    #[test]
    fn menus_stay_on_screen() {
        let area = Rect { x: 0, y: 10, width: 80, height: 12 };
        // room below: just under the click
        assert_eq!(menu_rect((5, 11), 20, 8, area), Rect { x: 5, y: 12, width: 20, height: 8 });
        // near the bottom: above the click instead
        assert_eq!(menu_rect((5, 20), 20, 8, area), Rect { x: 5, y: 12, width: 20, height: 8 });
        // near the right edge: pulled left
        assert_eq!(menu_rect((75, 11), 20, 8, area).x, 60);
        // asked for from above the area: it starts inside it
        assert_eq!(menu_rect((5, 2), 20, 8, area).y, 10);
        // taller than the view: squeezed into it
        let r = menu_rect((5, 15), 20, 30, area);
        assert!(r.y >= area.y && r.y + r.height <= area.y + area.height);
    }
}
