//! Markdown for the preview pane, laid out the way GitHub shows it: headings with a rule under
//! the big ones, code in a tinted panel coloured by bat, lists, task lists, quotes, alerts and
//! tables, all wrapped to the pane. The HTML READMEs are full of (centred blocks, `<img>` and
//! `<picture>`, links around badges) is read too, the rest of it dropped.

use crate::{code::RowInfo, pal, preview};
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

const CODE_BG: Color = Color::Rgb(0x1f, 0x26, 0x21);
const INLINE_BG: Color = Color::Rgb(0x2a, 0x33, 0x2c);

pub fn render(text: &str, width: usize) -> Vec<Line<'static>> {
    render_with_images(text, width, &mut |_, _, _| None).lines
}

/// Asked a picture's size in cells, given its link, the columns there are, and the width in
/// pixels an `<img width=…>` asks for; None to leave it as its alt text.
pub type Sizer<'a> = dyn FnMut(&str, usize, Option<u32>) -> Option<(u16, u16)> + 'a;

/// A picture the page has room for: it goes at `line`, `col` cells in, `cols` by `rows` cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub line: usize,
    pub col: u16,
    pub url: String,
    pub cols: u16,
    pub rows: u16,
}

/// A piece of a link as laid out: on `line`, columns `x0` up to `x1`. A link wrapped over two
/// lines is two pieces with the same `id`.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub id: usize,
    pub line: usize,
    pub x0: u16,
    pub x1: u16,
    pub url: String,
}

/// A laid-out page: its lines, where its pictures go, its links, the line each heading starts
/// on by its GitHub anchor (`#installing-it`), and for each line where its words start (after a
/// quote's bar or a list's bullet) and whether it carries on the line before.
#[derive(Default)]
pub struct Page {
    pub lines: Vec<Line<'static>>,
    pub placed: Vec<Placed>,
    pub links: Vec<Link>,
    pub anchors: Vec<(String, usize)>,
    pub info: Vec<RowInfo>,
}

/// Like `render`, but a paragraph that is only pictures gets room for them: `size` is asked
/// each picture's size in cells (given how many columns there are), and None leaves it as its
/// alt text. Links and headings are kept track of, for clicking.
pub fn render_with_images(text: &str, width: usize, size: &mut Sizer) -> Page {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_FOOTNOTES;
    // the code blocks coloured first, all at once, rather than one after another below
    let mut blocks = Vec::new();
    let mut cur: Option<(String, String)> = None;
    for ev in Parser::new_ext(text, opts) {
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(l))) => cur = Some((l.split([',', ' ']).next().unwrap_or("").to_string(), String::new())),
            Event::Text(t) => {
                if let Some((_, c)) = &mut cur {
                    c.push_str(&t);
                }
            }
            Event::End(TagEnd::CodeBlock) => blocks.extend(cur.take()),
            _ => {}
        }
    }
    preview::highlight_all(blocks);
    let mut r = R { width: width.max(20), size: Some(size), ..R::default() };
    for ev in Parser::new_ext(text, opts) {
        r.event(ev);
    }
    r.flush();
    while r.out.last().is_some_and(|l| l.width() == 0) {
        r.out.pop();
        r.info.pop();
    }
    let n = r.out.len();
    r.links.retain(|l| l.line < n);
    Page { lines: r.out, placed: r.placed, links: r.links, anchors: r.anchors, info: r.info }
}

/// A heading's anchor the way GitHub makes it: lowercase, spaces to dashes, other punctuation
/// dropped.
pub fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct R<'a> {
    size: Option<&'a mut Sizer<'a>>,
    placed: Vec<Placed>,
    para_images: Vec<(String, Option<usize>, Option<u32>)>, // the pictures in this paragraph: link, the link they're in, a width asked for
    para_text: bool,                                       // and whether it has words besides them
    in_image: usize,
    out: Vec<Line<'static>>,
    info: Vec<RowInfo>, // for each line in `out`
    center: usize,      // inside this many align="center" blocks
    html: Option<String>, // an HTML block, gathered until it ends
    html_tags: Vec<String>, // HTML tags opened and not yet closed, with ! after one that centred
    picture: Option<Option<String>>, // inside <picture>, and the dark-mode source it offers
    width: usize,
    inline: Vec<Span<'static>>,
    styles: Vec<Style>,
    quotes: Vec<Color>,
    lists: Vec<Option<u64>>,
    bullet: Option<String>,
    heading: Option<HeadingLevel>,
    code: Option<(String, String)>, // language, text
    table: Option<Vec<Vec<Vec<Span<'static>>>>>,
    in_meta: bool,
    link: bool,
    inline_links: Vec<Option<usize>>, // which link each span of `inline` belongs to
    urls: Vec<String>,                // every link so far, by id
    links: Vec<Link>,
    heading_text: String,
    anchors: Vec<(String, usize)>,
}

impl R<'_> {
    /// Adds to the paragraph being gathered, remembering the link it's part of.
    fn push(&mut self, span: Span<'static>) {
        self.inline.push(span);
        self.inline_links.push(if self.link { Some(self.urls.len() - 1) } else { None });
    }

    fn style(&self) -> Style {
        self.styles.iter().fold(Style::new().fg(pal::TEXT), |a, s| a.patch(*s))
    }

    /// Adds a line, its words starting `start` columns in, a wrap of the one before when `soft`.
    fn line(&mut self, l: Line<'static>, start: usize, soft: bool) {
        self.info.push(RowInfo { src: self.out.len(), soft, start: start as u16 });
        self.out.push(l);
    }

    fn blank(&mut self) {
        if self.out.last().is_some_and(|l| l.width() > 0) {
            self.line(Line::default(), 0, false);
        }
    }

    /// What goes before every line here: a bar per quote, two spaces per list level.
    fn prefix(&mut self, first: bool) -> Vec<Span<'static>> {
        let mut p: Vec<Span<'static>> = self.quotes.iter().map(|c| Span::styled("▎ ", Style::new().fg(*c))).collect();
        let depth = self.lists.len();
        if depth > 0 {
            p.push(Span::raw("  ".repeat(depth - 1)));
            match (first, self.bullet.take()) {
                (true, Some(b)) => {
                    let w = b.width();
                    p.push(Span::styled(format!("{b}{}", " ".repeat(3usize.saturating_sub(w))), Style::new().fg(pal::DIR)));
                }
                _ => p.push(Span::raw("   ")),
            }
        }
        p
    }

    /// Wraps what's been gathered for this paragraph, heading or item into lines.
    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.inline);
        let ids = std::mem::take(&mut self.inline_links);
        let first_prefix = self.prefix(true);
        let rest_prefix = self.prefix(false);
        let avail = self.width.saturating_sub(first_prefix.iter().map(|s| s.width()).sum::<usize>()).max(10);
        let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
        let mut soft = vec![false];
        let mut used = 0;
        let mut pieces: Vec<(usize, usize, usize, usize)> = Vec::new(); // line, from, to, link
        for (si, span) in spans.into_iter().enumerate() {
            let id = ids.get(si).copied().flatten();
            for piece in split_keep_spaces(&span.content) {
                let w = piece.width();
                if piece == "\n" {
                    lines.push(Vec::new());
                    soft.push(false);
                    used = 0;
                    continue;
                }
                if used + w > avail && used > 0 {
                    if piece.trim().is_empty() {
                        continue;
                    }
                    lines.push(Vec::new());
                    soft.push(true);
                    used = 0;
                }
                if used == 0 && piece.trim().is_empty() {
                    continue;
                }
                lines.last_mut().unwrap().push(Span::styled(piece.to_string(), span.style));
                if let Some(id) = id {
                    let li = lines.len() - 1;
                    // runs on from the last piece of the same link on this line, spaces and all
                    match pieces.last_mut() {
                        Some(p) if p.0 == li && p.3 == id && p.2 == used => p.2 = used + w,
                        _ => pieces.push((li, used, used + w, id)),
                    }
                }
                used += w;
            }
        }
        let start = self.out.len();
        let pw = |i: usize| if i == 0 { &first_prefix } else { &rest_prefix }.iter().map(|s| s.width()).sum::<usize>();
        // a centred block: each line moved in by half of the room it leaves
        let pads: Vec<usize> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| if self.center > 0 { self.width.saturating_sub(pw(i) + l.iter().map(|s| s.width()).sum::<usize>()) / 2 } else { 0 })
            .collect();
        for (li, from, to, id) in pieces {
            let x = pw(li) + pads[li];
            self.links.push(Link { id, line: start + li, x0: (x + from) as u16, x1: (x + to) as u16, url: self.urls[id].clone() });
        }
        for (i, l) in lines.into_iter().enumerate() {
            let mut all = vec![Span::raw(" ".repeat(pads[i]))];
            all.extend(if i == 0 { first_prefix.clone() } else { rest_prefix.clone() });
            all.extend(l);
            self.line(Line::from(all), pw(i) + pads[i], soft[i]);
        }
    }

    fn text(&mut self, s: &str) {
        if self.in_meta {
            return;
        }
        if let Some((_, code)) = &mut self.code {
            code.push_str(s);
            return;
        }
        if self.in_image == 0 && !s.trim().is_empty() {
            self.para_text = true;
        }
        if self.heading.is_some() {
            self.heading_text.push_str(s);
        }
        let st = self.style();
        if let Some(t) = &mut self.table {
            if let Some(cell) = t.last_mut().and_then(|r| r.last_mut()) {
                cell.push(Span::styled(s.to_string(), st));
            }
            return;
        }
        self.push(Span::styled(s.to_string(), st));
    }

    fn event(&mut self, ev: Event) {
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => self.text(&t),
            Event::Code(t) => {
                self.para_text = true;
                let st = self.style().fg(pal::AMBER).bg(INLINE_BG);
                let span = Span::styled(format!(" {t} "), st);
                match &mut self.table {
                    Some(tb) => {
                        if let Some(cell) = tb.last_mut().and_then(|r| r.last_mut()) {
                            cell.push(span);
                        }
                    }
                    None => {
                        if self.heading.is_some() {
                            self.heading_text.push_str(&t);
                        }
                        self.push(span)
                    }
                }
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.push(Span::raw("\n")),
            Event::Rule => {
                self.flush();
                self.blank();
                self.line(Line::from(Span::styled("─".repeat(self.width), Style::new().fg(pal::FAINT))), 0, false);
                self.blank();
            }
            Event::TaskListMarker(done) => {
                self.bullet = Some(if done { "✔".into() } else { "☐".into() });
            }
            Event::FootnoteReference(n) => self.push(Span::styled(format!("[{n}]"), Style::new().fg(pal::LINK))),
            // a block of HTML is read once it's all in; a tag inside a paragraph straight away
            Event::Html(h) if self.html.is_some() => {
                if let Some(b) = &mut self.html {
                    b.push_str(&h);
                }
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                for t in tokens(&h) {
                    self.html_token(t, false);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.para_images.clear();
                self.para_text = false;
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.blank();
                self.heading = Some(level);
                self.heading_text.clear();
                let st = match level {
                    HeadingLevel::H1 => Style::new().fg(pal::TEXT).add_modifier(Modifier::BOLD),
                    HeadingLevel::H2 => Style::new().fg(pal::TEXT).add_modifier(Modifier::BOLD),
                    HeadingLevel::H3 => Style::new().fg(pal::DIR).add_modifier(Modifier::BOLD),
                    _ => Style::new().fg(pal::DIM).add_modifier(Modifier::BOLD),
                };
                self.styles.push(st);
            }
            Tag::BlockQuote(kind) => {
                self.flush();
                self.blank();
                let (color, title) = match kind {
                    Some(BlockQuoteKind::Note) => (pal::LINK, Some("\u{f05a}  Note")),
                    Some(BlockQuoteKind::Tip) => (pal::DIR, Some("\u{f0eb}  Tip")),
                    Some(BlockQuoteKind::Important) => (pal::LILAC, Some("\u{f06a}  Important")),
                    Some(BlockQuoteKind::Warning) => (pal::AMBER, Some("\u{f071}  Warning")),
                    Some(BlockQuoteKind::Caution) => (pal::RED, Some("\u{f05e}  Caution")),
                    None => (pal::FAINT, None),
                };
                self.quotes.push(color);
                if let Some(t) = title {
                    let mut p = self.prefix(false);
                    let start = p.iter().map(|s| s.width()).sum();
                    p.push(Span::styled(t, Style::new().fg(color).add_modifier(Modifier::BOLD)));
                    self.line(Line::from(p), start, false);
                } else {
                    self.styles.push(Style::new().fg(pal::DIM));
                }
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.blank();
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => l.split([',', ' ']).next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush();
                if self.lists.is_empty() {
                    self.blank();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let b = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{n}.");
                        *n += 1;
                        s
                    }
                    _ => ["•", "◦", "▪"][(self.lists.len().saturating_sub(1)) % 3].to_string(),
                };
                self.bullet = Some(b);
            }
            Tag::Emphasis => self.styles.push(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.styles.push(Style::new().add_modifier(Modifier::CROSSED_OUT).fg(pal::DIM)),
            Tag::Link { dest_url, .. } => {
                self.link = true;
                self.urls.push(dest_url.into_string());
                self.styles.push(Style::new().fg(pal::LINK).add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                let link = self.link.then(|| self.urls.len() - 1);
                self.para_images.push((dest_url.into_string(), link, None));
                self.in_image += 1;
                self.push(Span::styled("\u{f03e} ", Style::new().fg(pal::LILAC)));
                self.styles.push(Style::new().fg(pal::LILAC).add_modifier(Modifier::ITALIC));
            }
            Tag::Table(_) => {
                self.flush();
                self.blank();
                self.table = Some(Vec::new());
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(r) = self.table.as_mut().and_then(|t| t.last_mut()) {
                    r.push(Vec::new());
                }
            }
            Tag::MetadataBlock(_) => self.in_meta = true,
            Tag::HtmlBlock => {
                self.flush();
                self.html = Some(String::new());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if !self.picture_block() {
                    self.flush();
                }
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            TagEnd::Heading(level) => {
                // GitHub numbers repeats: #usage, #usage-1, #usage-2
                let base = slug(&self.heading_text);
                let n = self.anchors.iter().filter(|(a, _)| *a == base || a.strip_prefix(&format!("{base}-")).is_some_and(|r| r.parse::<u32>().is_ok())).count();
                let anchor = if n == 0 { base } else { format!("{base}-{n}") };
                self.anchors.push((anchor, self.out.len()));
                self.flush();
                self.styles.pop();
                self.heading = None;
                if matches!(level, HeadingLevel::H1 | HeadingLevel::H2) {
                    let ch = if level == HeadingLevel::H1 { "━" } else { "─" };
                    self.line(Line::from(Span::styled(ch.repeat(self.width), Style::new().fg(pal::FAINT))), 0, false);
                }
                self.blank();
            }
            TagEnd::BlockQuote(kind) => {
                self.flush();
                self.quotes.pop();
                if kind.is_none() {
                    self.styles.pop();
                }
                self.blank();
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(&lang, &code);
                }
                self.blank();
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::Image => {
                self.styles.pop();
                self.in_image = self.in_image.saturating_sub(1);
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                self.link = false;
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.table_lines(t);
                }
                self.blank();
            }
            TagEnd::MetadataBlock(_) => self.in_meta = false,
            TagEnd::HtmlBlock => {
                let h = self.html.take().unwrap_or_default();
                self.para_images.clear();
                self.para_text = false;
                for t in tokens(&h) {
                    self.html_token(t, true);
                }
                self.end_html_paragraph();
                self.blank();
            }
            _ => {}
        }
    }

    /// The pictures or words gathered so far in an HTML block, laid out.
    fn end_html_paragraph(&mut self) {
        if !self.picture_block() {
            self.flush();
        }
        self.para_images.clear();
        self.para_text = false;
    }

    /// One tag or run of words of HTML. `block` is true in a block of it, where <p>, <div> and
    /// headings start new paragraphs.
    fn html_token(&mut self, t: Tok, block: bool) {
        match t {
            Tok::Text(text) => {
                // HTML's whitespace, newlines and all, is a single space
                let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let space = |yes: bool| if yes && !words.is_empty() { " " } else { "" };
                let t = format!("{}{words}{}", space(text.starts_with(char::is_whitespace)), space(text.ends_with(char::is_whitespace)));
                let t = if words.is_empty() { " ".to_string() } else { t };
                if t != " " || !self.inline.is_empty() {
                    self.text(&t);
                }
            }
            Tok::Open(name, attrs) => {
                let attr = |k: &str| attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
                let centred = attr("align").is_some_and(|a| a.eq_ignore_ascii_case("center"));
                match name.as_str() {
                    "img" => self.html_image(attr("src"), attr("alt"), attr("width")),
                    "picture" => self.picture = Some(None),
                    "source" if self.picture.is_some() => {
                        // a dark terminal wants the picture made for dark mode
                        if attr("media").is_some_and(|m| m.contains("dark"))
                            && let Some(url) = attr("srcset").and_then(|s| s.split(',').next().and_then(|u| u.split_whitespace().next()).map(String::from))
                        {
                            self.picture = Some(Some(url));
                        }
                    }
                    "a" => {
                        if let Some(href) = attr("href") {
                            self.link = true;
                            self.urls.push(href);
                            self.styles.push(Style::new().fg(pal::LINK).add_modifier(Modifier::UNDERLINED));
                            self.html_tags.push(name);
                        }
                    }
                    "br" => self.push(Span::raw("\n")),
                    "hr" => self.event(Event::Rule),
                    "b" | "strong" | "i" | "em" | "code" | "kbd" | "samp" | "tt" | "s" | "del" | "strike" | "mark" => {
                        self.styles.push(match name.as_str() {
                            "b" | "strong" => Style::new().add_modifier(Modifier::BOLD),
                            "i" | "em" => Style::new().add_modifier(Modifier::ITALIC),
                            "s" | "del" | "strike" => Style::new().add_modifier(Modifier::CROSSED_OUT).fg(pal::DIM),
                            "mark" => Style::new().fg(pal::TEXT).bg(pal::SEL),
                            _ => Style::new().fg(pal::AMBER).bg(INLINE_BG),
                        });
                        self.html_tags.push(name);
                    }
                    "p" | "div" | "center" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "summary" | "details" | "table" | "tr" | "li" if block => {
                        self.end_html_paragraph();
                        self.blank();
                        let centred = centred || name == "center";
                        if centred {
                            self.center += 1;
                        }
                        if name.starts_with('h') && name.len() == 2 {
                            self.styles.push(Style::new().fg(pal::TEXT).add_modifier(Modifier::BOLD));
                        }
                        if name == "summary" {
                            self.push(Span::styled("▾ ", Style::new().fg(pal::DIR)));
                            self.styles.push(Style::new().add_modifier(Modifier::BOLD));
                        }
                        self.html_tags.push(if centred { format!("{name}!") } else { name });
                    }
                    _ => {}
                }
            }
            Tok::Close(name) => {
                if name == "picture" {
                    self.picture = None;
                    return;
                }
                // only a tag that's open closes, and everything opened inside it with it
                let Some(i) = self.html_tags.iter().rposition(|t| t.trim_end_matches('!') == name) else { return };
                let block_tag = matches!(name.as_str(), "p" | "div" | "center" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "summary" | "details" | "table" | "tr" | "li");
                if block_tag {
                    self.end_html_paragraph();
                    self.blank();
                }
                for t in self.html_tags.split_off(i).into_iter().rev() {
                    let bare = t.trim_end_matches('!');
                    if t.ends_with('!') {
                        self.center = self.center.saturating_sub(1);
                    }
                    match bare {
                        "a" => {
                            self.styles.pop();
                            self.link = false;
                        }
                        "b" | "strong" | "i" | "em" | "code" | "kbd" | "samp" | "tt" | "s" | "del" | "strike" | "mark" | "summary" => {
                            self.styles.pop();
                        }
                        h if h.starts_with('h') && h.len() == 2 => {
                            self.styles.pop();
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// An <img>: a picture in this paragraph like one in markdown, its alt text showing until
    /// (or unless) it has room. Inside a <picture>, the dark-mode source is used when there is one.
    fn html_image(&mut self, src: Option<String>, alt: Option<String>, width: Option<String>) {
        let src = self.picture.clone().flatten().or(src);
        let Some(src) = src.filter(|s| !s.is_empty()) else { return };
        let width = width.and_then(|w| w.trim().trim_end_matches("px").parse::<f64>().ok()).map(|w| w as u32);
        let link = self.link.then(|| self.urls.len() - 1);
        self.para_images.push((src, link, width));
        self.in_image += 1;
        self.push(Span::styled("\u{f03e} ", Style::new().fg(pal::LILAC)));
        let alt = alt.unwrap_or_default();
        if !alt.is_empty() {
            let st = self.style().patch(Style::new().fg(pal::LILAC).add_modifier(Modifier::ITALIC));
            self.push(Span::styled(alt, st));
        }
        self.in_image -= 1;
    }

    /// A paragraph of nothing but pictures: room for them instead of their alt text, side by side
    /// while they fit (a row of badges) and on the next row when they don't. A picture with no
    /// size (one on the web not fetched yet) is left out; with none at all, false leaves the
    /// paragraph to be written out. A picture in a link can be clicked.
    fn picture_block(&mut self) -> bool {
        if self.para_text || self.para_images.is_empty() || self.table.is_some() {
            return false;
        }
        let prefix = self.prefix(false);
        let indent: usize = prefix.iter().map(|s| s.width()).sum();
        let avail = self.width.saturating_sub(indent).max(10);
        let Some(size) = self.size.as_mut() else { return false };
        let imgs = std::mem::take(&mut self.para_images);
        let sized: Vec<_> = imgs.into_iter().filter_map(|(url, link, w)| size(&url, avail, w).map(|(c, r)| (url, link, c.min(avail as u16), r))).collect();
        if sized.is_empty() {
            return false;
        }
        self.inline.clear();
        self.inline_links.clear();
        self.bullet = None;
        // rows of pictures, a space between each
        // each picture: its link, the link it's in, and its columns and rows
        type Sized = (String, Option<usize>, u16, u16);
        let mut rows: Vec<Vec<Sized>> = vec![Vec::new()];
        let mut used = 0usize;
        for p in sized {
            let need = if used == 0 { p.2 as usize } else { used + 1 + p.2 as usize };
            if need > avail && used > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            used = if used == 0 { p.2 as usize } else { used + 1 + p.2 as usize };
            rows.last_mut().unwrap().push(p);
        }
        for row in rows {
            let wide: usize = row.iter().map(|p| p.2 as usize).sum::<usize>() + row.len().saturating_sub(1);
            let tall = row.iter().map(|p| p.3).max().unwrap_or(1);
            let pad = if self.center > 0 { avail.saturating_sub(wide) / 2 } else { 0 };
            let top = self.out.len();
            let mut x = indent + pad;
            for (url, link, cols, rows) in row {
                if let Some(id) = link {
                    for k in 0..rows as usize {
                        self.links.push(Link { id, line: top + k, x0: x as u16, x1: (x + cols as usize) as u16, url: self.urls[id].clone() });
                    }
                }
                self.placed.push(Placed { line: top, col: x as u16, url, cols, rows });
                x += cols as usize + 1;
            }
            for _ in 0..tall {
                // a space, so the trailing-blank trim at the end doesn't eat the picture's room
                let mut l = prefix.clone();
                l.push(Span::raw(" "));
                self.line(Line::from(l), indent, false);
            }
        }
        true
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        let prefix = self.prefix(false);
        let inner = self.width.saturating_sub(prefix.iter().map(|s| s.width()).sum::<usize>());
        if !lang.is_empty() {
            let mut p = prefix.clone();
            let used: usize = p.iter().map(|s| s.width()).sum::<usize>() + lang.width() + 1;
            p.push(Span::styled(format!(" {lang}{}", " ".repeat(self.width.saturating_sub(used))), Style::new().fg(pal::FAINT).bg(CODE_BG)));
            let start = prefix.iter().map(|s| s.width()).sum::<usize>() + 1;
            self.line(Line::from(p), start, false);
        }
        let lines = preview::highlight(code, lang).unwrap_or_else(|| code.lines().map(|l| Line::from(l.to_string())).collect());
        for l in lines {
            let mut p = prefix.clone();
            p.push(Span::raw(" "));
            p.extend(l.spans.into_iter().map(|s| {
                let st = if s.style.fg.is_none() { s.style.fg(pal::TEXT) } else { s.style };
                Span::styled(s.content.into_owned(), st.bg(CODE_BG))
            }));
            let w: usize = p.iter().map(|s| s.width()).sum();
            if w < inner + p.len() {
                p.push(Span::styled(" ".repeat(self.width.saturating_sub(w)), Style::new().bg(CODE_BG)));
            }
            let start = prefix.iter().map(|s| s.width()).sum::<usize>() + 1;
            self.line(Line::from(p), start, false);
        }
    }

    fn table_lines(&mut self, rows: Vec<Vec<Vec<Span<'static>>>>) {
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let cell_w = |c: &Vec<Span>| c.iter().map(|s| s.width()).sum::<usize>();
        let mut widths: Vec<usize> = (0..cols).map(|i| rows.iter().filter_map(|r| r.get(i)).map(cell_w).max().unwrap_or(0)).collect();
        // squeeze the widest columns until the table fits
        let room = self.width.saturating_sub(cols * 3);
        while widths.iter().sum::<usize>() > room && widths.iter().any(|&w| w > 4) {
            let i = (0..cols).max_by_key(|&i| widths[i]).unwrap();
            widths[i] -= 1;
        }
        let bar = || Span::styled(" │ ", Style::new().fg(pal::FAINT));
        for (ri, row) in rows.iter().enumerate() {
            let mut spans = vec![Span::raw(" ")];
            for (ci, w) in widths.iter().enumerate() {
                if ci > 0 {
                    spans.push(bar());
                }
                let text: String = row.get(ci).map(|c| c.iter().map(|s| s.content.as_ref()).collect()).unwrap_or_default();
                let style = row.get(ci).and_then(|c| c.first()).map_or(Style::new().fg(pal::TEXT), |s| s.style);
                let style = if ri == 0 { style.add_modifier(Modifier::BOLD) } else { style };
                spans.push(Span::styled(fit(&text, *w), style));
            }
            self.line(Line::from(spans), 1, false);
            if ri == 0 {
                let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                self.line(Line::from(Span::styled(format!("─{}─", rule.join("─┼─")), Style::new().fg(pal::FAINT))), 0, false);
            }
        }
    }
}

/// A piece of HTML: a tag opening (its name and attributes), a tag closing, or words.
#[derive(Debug, PartialEq)]
enum Tok {
    Open(String, Vec<(String, String)>),
    Close(String),
    Text(String),
}

/// HTML as tags and words, enough for what READMEs hold: names lowercased, attributes with or
/// without quotes, comments dropped, the common entities decoded.
fn tokens(html: &str) -> Vec<Tok> {
    let mut v = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |i| &after[i + 3..]);
            continue;
        }
        let tag_start = rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        if !tag_start {
            let end = rest[1..].find('<').map_or(rest.len(), |i| i + 1);
            v.push(Tok::Text(entities(&rest[..end])));
            rest = &rest[end..];
            continue;
        }
        // the tag runs to the first > outside quotes
        let (mut end, mut quote) = (None, None);
        for (i, c) in rest.char_indices().skip(1) {
            match (c, quote) {
                ('"' | '\'', None) => quote = Some(c),
                (c, Some(q)) if c == q => quote = None,
                ('>', None) => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let inner = rest[1..end].trim().trim_end_matches('/').trim();
        rest = &rest[end + 1..];
        if inner.starts_with('!') {
            continue; // <!DOCTYPE …>
        }
        if let Some(name) = inner.strip_prefix('/') {
            v.push(Tok::Close(name.trim().to_lowercase()));
            continue;
        }
        let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
        v.push(Tok::Open(inner[..name_end].to_lowercase(), attributes(&inner[name_end..])));
    }
    v
}

/// A tag's attributes: name="value", name='value', name=value or just name.
fn attributes(s: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let mut chars = s.trim().chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let name: String = std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace() && *c != '=')).collect();
        if name.is_empty() {
            break;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut value = String::new();
        if chars.next_if_eq(&'=').is_some() {
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            match chars.peek().copied() {
                Some(q @ ('"' | '\'')) => {
                    chars.next();
                    value = std::iter::from_fn(|| chars.next_if(|c| *c != q)).collect();
                    chars.next();
                }
                _ => value = std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace())).collect(),
            }
        }
        v.push((name.to_lowercase(), entities(&value)));
    }
    v
}

/// &amp; and friends, and numbered ones.
fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..semi];
        let c = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "copy" => Some('©'),
            n => n
                .strip_prefix("#x")
                .or_else(|| n.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn split_keep_spaces(s: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == ' ' || c == '\n' {
            if start < i {
                v.push(&s[start..i]);
            }
            v.push(&s[i..i + 1]);
            start = i + 1;
        }
    }
    if start < s.len() {
        v.push(&s[start..]);
    }
    v
}

fn fit(s: &str, w: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw > w {
            out.pop();
            out.push('…');
            used = w;
            break;
        }
        out.push(c);
        used += cw;
    }
    out + &" ".repeat(w.saturating_sub(used))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pictures_get_room() {
        let md = "Before.\n\n![a](a.png)\n\nText with ![b](b.png) in it.\n\n![web](https://x/y.png)\n";
        let size = &mut |url: &str, _: usize, _: Option<u32>| (!url.contains("://")).then_some((5, 3));
        let page = super::render_with_images(md, 40, size);
        let (lines, placed) = (page.lines, page.placed);
        // only the paragraph that is just a local picture gets room; the others keep their alt text
        assert_eq!(placed.len(), 1);
        let p = &placed[0];
        assert_eq!((p.url.as_str(), p.cols, p.rows), ("a.png", 5, 3));
        let text = |l: &ratatui::text::Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        assert!(text(&lines[p.line - 1]).trim().is_empty()); // the blank line after "Before."
        assert!((p.line..p.line + 3).all(|i| text(&lines[i]).trim().is_empty()));
        assert!(lines.iter().any(|l| text(l).contains("Text with") && text(l).contains('b')));
        assert!(lines.iter().any(|l| text(l).contains("web")));
        // the plain render has no room for pictures
        assert_eq!(super::render(md, 40).len(), lines.len() - 2);
    }

    #[test]
    fn links_are_where_they_are_drawn() {
        let md = "# Big Title!\n\nsee [the other page](other.md) and then [a long link that wraps](#big-title) ok\n\n## Usage\n\n## Usage\n";
        let page = super::render_with_images(md, 40, &mut |_, _, _| None);
        let text = |l: &ratatui::text::Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        for l in &page.links {
            let line = text(&page.lines[l.line]);
            let drawn: String = line.chars().skip(l.x0 as usize).take((l.x1 - l.x0) as usize).collect();
            assert!(!drawn.trim().is_empty() && !drawn.starts_with(' '), "{l:?} on {line:?}");
        }
        assert_eq!(page.links[0].url, "other.md");
        assert_eq!(text(&page.lines[page.links[0].line]).chars().skip(page.links[0].x0 as usize).take(14).collect::<String>(), "the other page");
        // the second link wraps onto two lines, both pieces the same link
        let wrapped: Vec<_> = page.links.iter().filter(|l| l.url == "#big-title").collect();
        assert_eq!(wrapped.len(), 2, "{:?} {:?}", page.links, page.lines.iter().map(text).collect::<Vec<_>>());
        assert!(wrapped[0].line + 1 == wrapped[1].line && wrapped[0].id == wrapped[1].id);
        let anchors: Vec<&str> = page.anchors.iter().map(|(a, _)| a.as_str()).collect();
        assert_eq!(anchors, ["big-title", "usage", "usage-1"]);
        assert!(text(&page.lines[page.anchors[1].1]).contains("Usage"));
        assert_eq!(super::slug("Install & run `ll`"), "install--run-ll");
    }

    #[test]
    fn badges_in_html_sit_side_by_side_and_click() {
        let md = "<p align=\"center\">\n  <a href=\"https://a.example\"><img src=\"https://img/a.svg\" alt=\"A\"></a>\n  <a href=\"https://b.example\"><img src=\"https://img/b.svg\" alt=\"B\"></a>\n</p>\n\nAfter.\n";
        let page = super::render_with_images(md, 40, &mut |_, _, _| Some((9, 1)));
        // one row of two, a space between, centred in 40: (40 - 19) / 2 = 10
        assert_eq!(page.placed.iter().map(|p| (p.line, p.col, p.url.as_str())).collect::<Vec<_>>(), [(0, 10, "https://img/a.svg"), (0, 20, "https://img/b.svg")]);
        let links: Vec<_> = page.links.iter().map(|l| (l.line, l.x0, l.x1, l.url.as_str())).collect();
        assert_eq!(links, [(0, 10, 19, "https://a.example"), (0, 20, 29, "https://b.example")]);
        let text = |l: &ratatui::text::Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        assert!(page.lines.iter().any(|l| text(l).contains("After.")));
        assert!(!page.lines.iter().any(|l| text(l).contains("<a") || text(l).contains("<img")));
        assert_eq!(page.info.len(), page.lines.len());
    }

    #[test]
    fn html_pictures_pick_the_dark_one_and_their_width() {
        let md = "<p align=\"center\">\n  <picture>\n    <source media=\"(prefers-color-scheme: dark)\" srcset=\"logo/dark.svg\">\n    <img alt=\"lealand\" src=\"logo/light.svg\" width=\"420\">\n  </picture>\n</p>\n";
        let mut asked = Vec::new();
        let page = super::render_with_images(md, 60, &mut |u, _, w| {
            asked.push((u.to_string(), w));
            Some((42, 6))
        });
        assert_eq!(asked, [("logo/dark.svg".to_string(), Some(420))]);
        assert_eq!(page.placed[0].col, 9); // (60 - 42) / 2
        // with no room for it, the alt text shows instead of the tags
        let lines = super::render(md, 60);
        let text: String = lines.iter().flat_map(|l| l.spans.iter().map(|s| s.content.to_string())).collect();
        assert!(text.contains("lealand") && !text.contains("<"));
    }

    #[test]
    fn html_text_and_entities() {
        let lines = super::render("<div align=\"center\"><b>bold</b> &amp; <kbd>ctrl</kbd><br>next</div>\n", 30);
        let text: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert_eq!(text.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>(), ["bold & ctrl", "next"]);
        assert!(text[0].starts_with("         ")); // centred
        assert_eq!(super::entities("&lt;a&gt; &#169; &#x41; &bogus; &"), "<a> © A &bogus; &");
    }

    /// cargo test --release -- --ignored --nocapture code_blocks_speed
    #[test]
    #[ignore]
    fn code_blocks_speed() {
        let md: String = (0..15).map(|i| format!("Step {i}:\n\n```sh\necho step {i}\nls -la | grep x{i}\n```\n\n")).collect();
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let n = super::render(&md, 80).len();
            println!("{n} lines in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    #[test]
    fn renders() {
        let md = "# Title\n\nSome **bold** and `code`.\n\n- [x] done\n- [ ] todo\n\n> [!NOTE]\n> careful\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        let lines = super::render(md, 40);
        let text: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert!(text[0].contains("Title"));
        assert!(text.iter().any(|t| t.contains("✔") && t.contains("done")));
        assert!(text.iter().any(|t| t.contains("Note")));
        assert!(text.iter().any(|t| t.contains("│")));
    }
}
