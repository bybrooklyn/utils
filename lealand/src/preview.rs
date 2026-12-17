//! The fullscreen preview: code coloured by bat, and pictures drawn with the kitty graphics
//! protocol, which Ghostty speaks.

use crate::{config::Hidden, pal};
use ratatui::{
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
};

/// A picture as PNG, with its width and height in pixels.
pub type Png = (Vec<u8>, u32, u32);

/// A preview made on the previewer's thread: the lines for the pane, and the picture when it is one.
pub struct Made {
    pub path: PathBuf,
    pub width: u16,
    pub lines: Vec<Line<'static>>,
    pub image: Option<Png>,
}

/// Makes the fullscreen preview pane's contents on a thread of its own: a folder's listing, a
/// file coloured by bat, markdown, or a picture converted by ImageMagick, none of which should
/// hold up moving the cursor. Only the newest request is worked on.
pub struct Previewer {
    tx: mpsc::Sender<(PathBuf, usize, u16, Hidden)>,
    pub rx: mpsc::Receiver<Made>,
}

impl Previewer {
    pub fn new() -> Self {
        let (tx, jobs) = mpsc::channel::<(PathBuf, usize, u16, Hidden)>();
        let (done, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                while let Ok(newer) = jobs.try_recv() {
                    job = newer;
                }
                let (path, n, width, hidden) = job;
                let (lines, image) = make(&path, n, width, hidden);
                if done.send(Made { path, width, lines, image }).is_err() {
                    return;
                }
            }
        });
        Previewer { tx, rx }
    }

    /// Asks for `path`'s preview, `n` rows of `width` columns.
    pub fn ask(&self, path: &Path, n: usize, width: u16, hidden: Hidden) {
        let _ = self.tx.send((path.to_path_buf(), n, width, hidden));
    }
}

fn make(path: &Path, n: usize, width: u16, hidden: Hidden) -> (Vec<Line<'static>>, Option<Png>) {
    if path.is_dir() {
        let lines = match crate::scan::read(path, hidden) {
            Ok(v) if v.is_empty() => vec![Line::from(" empty".fg(pal::DIM))],
            Ok(v) => v
                .iter()
                .take(n)
                .map(|c| {
                    let s = if c.hidden { Style::new().fg(pal::FAINT) } else if c.dir { Style::new().fg(pal::DIR) } else { Style::new().fg(pal::TEXT) };
                    let slash = if c.dir { "/" } else { "" };
                    let icon = crate::icons::icon(&c.name, c.dir, c.link.is_some(), c.exec, false);
                    Line::from(Span::styled(format!(" {icon} {}{slash}", c.name), s))
                })
                .collect(),
            Err(e) => vec![Line::from(format!(" {}", e.kind()).fg(pal::RED))],
        };
        return (lines, None);
    }
    if crate::is_markdown(path) {
        let text = fs::read(path).map(|b| String::from_utf8_lossy(&b[..b.len().min(512 * 1024)]).into_owned()).unwrap_or_default();
        let lines = crate::markdown::render(&text, width.saturating_sub(1) as usize)
            .into_iter()
            .take(n)
            .map(|l| {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(l.spans);
                Line::from(spans).style(l.style)
            })
            .collect();
        return (lines, None);
    }
    if is_image(path) {
        return match png(path) {
            Some((png, w, h)) => {
                let say = if can_draw_images() { String::new() } else { format!(" a picture, {w} × {h}") };
                (vec![Line::from(say.fg(pal::DIM))], Some((png, w, h)))
            }
            None => (vec![Line::from(" a picture ImageMagick couldn't read".fg(pal::DIM))], None),
        };
    }
    let mut buf = vec![0; 64 * 1024];
    let got = fs::File::open(path).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
    buf.truncate(got);
    if buf.contains(&0) {
        let size = fs::metadata(path).map_or(0, |m| m.len());
        return (vec![Line::from(format!(" binary, {}", crate::human(size)).fg(pal::DIM))], None);
    }
    if let Some(lines) = text(path, n, width) {
        return (lines, None);
    }
    let lines = String::from_utf8_lossy(&buf)
        .lines()
        .take(n)
        .enumerate()
        .map(|(i, l)| Line::from(vec![format!(" {:>3} ", i + 1).fg(pal::FAINT), l.replace('\t', "    ").fg(pal::TEXT)]))
        .collect();
    (lines, None)
}

/// A file's first `n` lines, coloured by bat when it's there.
pub fn text(path: &Path, n: usize, width: u16) -> Option<Vec<Line<'static>>> {
    let out = Command::new("bat")
        .args(["--color=always", "--style=numbers", "--paging=never", "--wrap=never"])
        .arg(format!("--line-range=:{n}"))
        .arg(format!("--terminal-width={width}"))
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(ansi(&String::from_utf8_lossy(&out.stdout)))
}

/// A whole file coloured by bat for the viewer, wrapped to `width`.
pub fn text_all(path: &Path, width: u16) -> Option<Vec<Line<'static>>> {
    let out = Command::new("bat")
        .args(["--color=always", "--style=numbers", "--paging=never", "--wrap=character"])
        .arg(format!("--terminal-width={width}"))
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(ansi(&String::from_utf8_lossy(&out.stdout)))
}

/// A code block coloured by bat for its language; None when bat doesn't know it.
pub fn highlight(code: &str, lang: &str) -> Option<Vec<Line<'static>>> {
    if lang.is_empty() {
        return None;
    }
    let mut child = Command::new("bat")
        .args(["--color=always", "--style=plain", "--paging=never"])
        .arg(format!("--language={lang}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let code = code.to_string();
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(code.as_bytes());
    });
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    out.status.success().then(|| ansi(&String::from_utf8_lossy(&out.stdout)))
}

/// Terminal colour codes to styled lines. Only colours and bold/italic/underline matter here.
pub fn ansi(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|l| {
            let (mut spans, mut style, mut rest) = (Vec::new(), Style::new(), l);
            while let Some(i) = rest.find('\x1b') {
                if i > 0 {
                    spans.push(Span::styled(rest[..i].replace('\t', "    "), style));
                }
                let after = &rest[i + 1..];
                match after.strip_prefix('[') {
                    Some(body) => {
                        let end = body.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(body.len());
                        if body[end..].starts_with('m') {
                            style = sgr(style, &body[..end]);
                        }
                        rest = body.get(end + 1..).unwrap_or("");
                    }
                    None => rest = after,
                }
            }
            if !rest.is_empty() {
                spans.push(Span::styled(rest.replace('\t', "    "), style));
            }
            Line::from(spans)
        })
        .collect()
}

fn sgr(mut st: Style, params: &str) -> Style {
    let v: Vec<u16> = params.split(';').map(|x| x.parse().unwrap_or(0)).collect();
    let at = |i: usize| v.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while i < v.len() {
        match v[i] {
            0 => st = Style::new(),
            1 => st = st.add_modifier(Modifier::BOLD),
            3 => st = st.add_modifier(Modifier::ITALIC),
            4 => st = st.add_modifier(Modifier::UNDERLINED),
            22 => st = st.remove_modifier(Modifier::BOLD),
            23 => st = st.remove_modifier(Modifier::ITALIC),
            24 => st = st.remove_modifier(Modifier::UNDERLINED),
            c @ 30..=37 => st = st.fg(Color::Indexed((c - 30) as u8)),
            c @ 90..=97 => st = st.fg(Color::Indexed((c - 90 + 8) as u8)),
            39 => st = st.fg(Color::Reset),
            38 | 48 if at(i + 1) == 5 => {
                if v[i] == 38 {
                    st = st.fg(Color::Indexed(at(i + 2) as u8));
                }
                i += 2;
            }
            38 | 48 if at(i + 1) == 2 => {
                if v[i] == 38 {
                    st = st.fg(Color::Rgb(at(i + 2) as u8, at(i + 3) as u8, at(i + 4) as u8));
                }
                i += 4;
            }
            _ => {}
        }
        i += 1;
    }
    st
}

pub fn is_image(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" | "heic" | "tiff" | "ico" | "svg")
}

/// Whether this terminal draws pictures (Ghostty, kitty, WezTerm).
pub fn can_draw_images() -> bool {
    env::var("TERM_PROGRAM").is_ok_and(|t| t == "ghostty" || t == "WezTerm")
        || env::var_os("KITTY_WINDOW_ID").is_some()
        || env::var("TERM").is_ok_and(|t| t.contains("kitty") || t.contains("ghostty"))
}

/// The picture as PNG with its size: read as is, or converted by ImageMagick.
pub fn png(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    if fs::metadata(path).ok()?.len() > 64 << 20 {
        return None;
    }
    let is_png = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let bytes = if is_png {
        fs::read(path).ok()?
    } else {
        let src = format!("{}[0]", path.display());
        let out = Command::new("magick")
            .args([src.as_str(), "-auto-orient", "-resize", "1600x1600>", "png:-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success());
        match out {
            Some(o) => o.stdout,
            None if cfg!(target_os = "macos") => sips(path)?,
            None => return None,
        }
    };
    if bytes.len() < 24 || &bytes[1..4] != b"PNG" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((bytes, w, h))
}

/// macOS's own converter, for when ImageMagick isn't installed: to a PNG no bigger than
/// 1600 pixels, through a file in the temp folder since sips can't write to a pipe.
fn sips(path: &Path) -> Option<Vec<u8>> {
    let out = env::temp_dir().join(format!("lealand-{}.png", std::process::id()));
    let ok = Command::new("sips")
        .args(["-s", "format", "png", "-Z", "1600"])
        .arg(path)
        .arg("--out")
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let bytes = ok.then(|| fs::read(&out).ok()).flatten();
    let _ = fs::remove_file(&out);
    bytes
}

/// Escape codes that draw `png` at the cursor, `cols` by `rows` cells.
pub fn kitty(png: &[u8], cols: u16, rows: u16) -> String {
    let data = base64(png);
    let chunks: Vec<&str> = data.as_bytes().chunks(4096).map(|c| std::str::from_utf8(c).unwrap()).collect();
    let mut out = String::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            out += &format!("\x1b_Gf=100,a=T,q=2,C=1,c={cols},r={rows},m={more};{chunk}\x1b\\");
        } else {
            out += &format!("\x1b_Gm={more};{chunk}\x1b\\");
        }
    }
    out
}

/// Sends `png` to the terminal as picture `id`, without showing it yet.
pub fn kitty_send(id: u32, png: &[u8]) -> String {
    let data = base64(png);
    let chunks: Vec<&str> = data.as_bytes().chunks(4096).map(|c| std::str::from_utf8(c).unwrap()).collect();
    let mut out = String::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            out += &format!("\x1b_Gf=100,a=t,q=2,i={id},m={more};{chunk}\x1b\\");
        } else {
            out += &format!("\x1b_Gm={more};{chunk}\x1b\\");
        }
    }
    out
}

/// Shows picture `id` (already sent) at the cursor, `cols` by `rows` cells, cropped to the
/// pixel rectangle `crop` (x, y, width, height) when there is one.
pub fn kitty_place(id: u32, cols: u16, rows: u16, crop: Option<(u32, u32, u32, u32)>) -> String {
    let crop = crop.map_or(String::new(), |(x, y, w, h)| format!(",x={x},y={y},w={w},h={h}"));
    format!("\x1b_Ga=p,q=2,C=1,i={id},c={cols},r={rows}{crop}\x1b\\")
}

/// Forgets picture `id`, so the terminal frees it.
pub fn kitty_free(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,q=2,i={id}\x1b\\")
}

/// Takes every picture off the screen, but the terminal keeps them for placing again.
pub const UNPLACE: &str = "\x1b_Ga=d,d=a,q=2\x1b\\";

/// Removes every picture this program drew.
pub const CLEAR: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64() {
        assert_eq!(super::base64(b"lealand"), "bGVhbGFuZA==");
    }

    #[test]
    fn ansi() {
        let l = &super::ansi("\x1b[38;2;1;2;3mfn\x1b[0m main")[0];
        assert_eq!(l.spans.len(), 2);
        assert_eq!(l.spans[0].style.fg, Some(ratatui::style::Color::Rgb(1, 2, 3)));
    }
}
