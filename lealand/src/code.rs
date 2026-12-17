//! The viewer's layout for code and any other text that isn't markdown, the way an editor shows
//! it: left-aligned, a gutter of line numbers, and lines wrapped by lealand itself so every row
//! knows which line it's part of. It shows plain straight away; bat's colours come after.

use crate::pal;
use ratatui::{
    style::{Style, Stylize},
    text::{Line, Span},
};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};
use unicode_width::UnicodeWidthChar;

/// What a row on screen is: the line of the file it shows (from 0), whether it carries on the
/// row before (a wrapped line), and the column its text starts at, after the gutter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowInfo {
    pub src: usize,
    pub soft: bool,
    pub start: u16,
}

/// A file read for the viewer: its lines, plain, and a word on what it is.
pub struct Source {
    pub lines: Vec<Line<'static>>,
    pub status: String,
}

/// Reads at most `max` bytes of a text file.
pub fn read(path: &Path, max: usize) -> Source {
    let bytes = fs::read(path).map(|mut b| {
        b.truncate(max);
        b
    });
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => return Source { lines: vec![Line::from(format!("can't read it: {}", e.kind()).fg(pal::RED))], status: String::new() },
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.lines().map(|l| Line::from(Span::styled(l.replace('\t', "    "), Style::new().fg(pal::TEXT)))).collect();
    Source { lines, status: status(path, &bytes) }
}

/// The file coloured by bat, line for line as `read` gives it; None when bat isn't there.
/// Slow on a big file, so it's run on a thread of its own.
pub fn colour(path: &Path) -> Option<Vec<Line<'static>>> {
    let out = Command::new("bat")
        .args(["--color=always", "--style=plain", "--paging=never", "--wrap=never", "--tabs=0"])
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(crate::preview::ansi(&String::from_utf8_lossy(&out.stdout)))
}

/// What changed in a file since the last commit, as git shows it in colour, with a word on how
/// much ("12 lines added, 3 taken away"). A file git doesn't know yet shows as all new. None
/// when nothing changed, or it isn't in a git repository.
pub fn diff(path: &Path) -> Option<(Vec<Line<'static>>, String)> {
    let dir = path.parent()?;
    let name = path.file_name()?;
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .arg("--")
            .arg(name)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    // staged and not, against the last commit; a repository with no commits yet, against nothing
    let mut text = git(&["diff", "--no-ext-diff", "--color=always", "HEAD"]).unwrap_or_default();
    if text.trim().is_empty() {
        text = git(&["diff", "--no-ext-diff", "--color=always"]).unwrap_or_default();
    }
    if text.trim().is_empty() && git(&["ls-files", "--others", "--exclude-standard"]).is_some_and(|o| !o.trim().is_empty()) {
        let o = Command::new("git").arg("-C").arg(dir).args(["diff", "--no-ext-diff", "--color=always", "--no-index", "--", "/dev/null"]).arg(name).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        text = String::from_utf8_lossy(&o.stdout).into_owned();
    }
    if text.trim().is_empty() {
        return None;
    }
    let lines = crate::preview::ansi(&text);
    let plain = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let added = lines.iter().map(plain).filter(|t| t.starts_with('+') && !t.starts_with("+++")).count();
    let gone = lines.iter().map(plain).filter(|t| t.starts_with('-') && !t.starts_with("---")).count();
    let say = |n: usize, what: &str| format!("{n} line{} {what}", if n == 1 { "" } else { "s" });
    Some((lines, format!("what changed: {}, {}", say(added, "added"), say(gone, "taken away"))))
}

/// The lines laid out `width` columns wide, gutter and all, with what each row is.
pub fn layout(src: &[Line<'static>], width: u16) -> (Vec<Line<'static>>, Vec<RowInfo>) {
    let digits = src.len().max(1).to_string().len().max(3);
    let gutter = digits + 3; // the number, a space, the bar, a space
    let room = (width as usize).saturating_sub(gutter).max(8);
    let (mut lines, mut info) = (Vec::with_capacity(src.len()), Vec::with_capacity(src.len()));
    for (i, l) in src.iter().enumerate() {
        for (k, row) in wrap(l, room).into_iter().enumerate() {
            let num = if k == 0 { format!("{:>digits$}", i + 1) } else { " ".repeat(digits) };
            let mut spans = vec![Span::styled(num, Style::new().fg(pal::FAINT)), Span::styled(" │ ", Style::new().fg(pal::GUTTER))];
            spans.extend(row);
            lines.push(Line::from(spans));
            info.push(RowInfo { src: i, soft: k > 0, start: gutter as u16 });
        }
    }
    (lines, info)
}

/// A line cut into rows of at most `room` columns, keeping each piece's colours.
fn wrap(line: &Line<'static>, room: usize) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    for span in &line.spans {
        let style = line.style.patch(span.style);
        let mut piece = String::new();
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > room && used > 0 {
                if !piece.is_empty() {
                    rows.last_mut().unwrap().push(Span::styled(std::mem::take(&mut piece), style));
                }
                rows.push(Vec::new());
                used = 0;
            }
            piece.push(c);
            used += w;
        }
        if !piece.is_empty() {
            rows.last_mut().unwrap().push(Span::styled(piece, style));
        }
    }
    rows
}

/// A laid-out line as the cells it covers: each character, and the column it starts at.
pub fn cells(line: &Line) -> Vec<(u16, char)> {
    let mut v = Vec::new();
    let mut x = 0u16;
    for s in &line.spans {
        for c in s.content.chars() {
            let w = c.width().unwrap_or(0) as u16;
            if w == 0 {
                continue;
            }
            v.push((x, c));
            x += w;
        }
    }
    v
}

/// The columns (from, to, `to` not included) of the word at column `col`: letters, digits and
/// underscores, or else a run of whatever is there (spaces, or punctuation).
pub fn word_at(line: &Line, col: u16) -> (u16, u16) {
    let cells = cells(line);
    let Some(i) = cells.iter().rposition(|(x, _)| *x <= col) else { return (col, col + 1) };
    let class = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };
    let k = class(cells[i].1);
    let mut a = i;
    while a > 0 && class(cells[a - 1].1) == k {
        a -= 1;
    }
    let mut b = i;
    while b + 1 < cells.len() && class(cells[b + 1].1) == k {
        b += 1;
    }
    let end = cells[b].0 + cells[b].1.width().unwrap_or(1) as u16;
    (cells[a].0, end)
}

/// The text from `from` to `to` (row and column, `to` not included) of laid-out lines, without
/// what comes before each row's `start` (a gutter, a quote's bar, a bullet). A row that wraps the
/// one before is joined to it with `soft_join`, and other rows with a newline.
pub fn selected_text(lines: &[Line], info: &[RowInfo], from: (usize, u16), to: (usize, u16), soft_join: &str) -> String {
    let mut out = String::new();
    let last = to.0.min(lines.len().saturating_sub(1));
    for (row, line) in lines.iter().enumerate().take(last + 1).skip(from.0) {
        let start = info.get(row).map_or(0, |r| r.start);
        let (a, b) = (if row == from.0 { from.1.max(start) } else { start }, if row == to.0 { to.1 } else { u16::MAX });
        let piece: String = cells(line).into_iter().filter(|(x, _)| *x >= a && *x < b).map(|(_, c)| c).collect();
        if row > from.0 {
            out.push_str(if info.get(row).is_some_and(|r| r.soft) { soft_join } else { "\n" });
        }
        out.push_str(piece.trim_end());
    }
    out
}

/// "Rust · LF · UTF-8 · 4 spaces": the language, line endings, encoding and indentation, from
/// the first 64 KB.
fn status(path: &Path, bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(64 * 1024)];
    let mut parts = vec![language(path, head).to_string()];
    let crlf = head.windows(2).filter(|w| w == b"\r\n").count();
    let lf = head.iter().filter(|&&b| b == b'\n').count();
    if lf > 0 {
        parts.push(match crlf {
            0 => "LF",
            n if n == lf => "CRLF",
            _ => "LF and CRLF",
        }
        .into());
    }
    parts.push(if std::str::from_utf8(head).is_ok() || head.len() == 64 * 1024 { "UTF-8" } else { "not UTF-8" }.into());
    if let Some(i) = indent(&String::from_utf8_lossy(head)) {
        parts.push(i);
    }
    parts.join(" · ")
}

/// How the text is indented: tabs, or spaces and how many per level.
fn indent(text: &str) -> Option<String> {
    let (mut tabs, mut steps) = (0, [0usize; 9]);
    let mut last = 0;
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        if l.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let n = l.len() - l.trim_start_matches(' ').len();
        if n > last && n - last <= 8 {
            steps[n - last] += 1;
        }
        last = n;
    }
    let spaces: usize = steps.iter().sum();
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some("tabs".into());
    }
    let best = (2..=8).max_by_key(|&k| (steps[k], k == 4))?;
    Some(format!("{best} spaces"))
}

/// The language a file is written in, by its name, or the program its #! line runs.
pub fn language(path: &Path, head: &[u8]) -> &'static str {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let by_name = match name.as_str() {
        "makefile" | "gnumakefile" => Some("Makefile"),
        "dockerfile" | "containerfile" => Some("Dockerfile"),
        "cmakelists.txt" => Some("CMake"),
        "cargo.lock" => Some("TOML"),
        "pkgbuild" => Some("Shell"),
        ".zshrc" | ".zprofile" | ".zshenv" | "zshrc" | "zprofile" => Some("Zsh"),
        ".bashrc" | ".bash_profile" | ".profile" => Some("Shell"),
        ".gitignore" | ".gitattributes" | ".gitmodules" => Some("Git config"),
        _ => None,
    };
    if let Some(l) = by_name {
        return l;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let by_ext = match ext.as_str() {
        "rs" => "Rust",
        "py" | "pyw" | "pyi" => "Python",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" | "mts" | "cts" => "TypeScript",
        "tsx" => "TypeScript JSX",
        "jsx" => "JavaScript JSX",
        "go" => "Go",
        "c" => "C",
        "h" => "C header",
        "cpp" | "cc" | "cxx" | "c++" => "C++",
        "hpp" | "hh" | "hxx" => "C++ header",
        "cs" => "C#",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "swift" => "Swift",
        "m" => "Objective-C",
        "rb" => "Ruby",
        "php" => "PHP",
        "sh" | "bash" => "Shell",
        "zsh" => "Zsh",
        "fish" => "Fish",
        "ps1" => "PowerShell",
        "lua" => "Lua",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "json" | "jsonc" | "json5" => "JSON",
        "xml" | "plist" | "svg" => "XML",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "scss" | "sass" => "Sass",
        "sql" => "SQL",
        "nix" => "Nix",
        "zig" => "Zig",
        "hs" => "Haskell",
        "ml" | "mli" => "OCaml",
        "ex" | "exs" => "Elixir",
        "erl" => "Erlang",
        "dart" => "Dart",
        "r" => "R",
        "jl" => "Julia",
        "nim" => "Nim",
        "odin" => "Odin",
        "v" => "V",
        "gleam" => "Gleam",
        "vim" => "Vim script",
        "el" => "Emacs Lisp",
        "clj" | "cljs" => "Clojure",
        "scala" => "Scala",
        "gd" => "GDScript",
        "glsl" | "vert" | "frag" => "GLSL",
        "wgsl" => "WGSL",
        "hlsl" => "HLSL",
        "proto" => "Protocol Buffers",
        "graphql" | "gql" => "GraphQL",
        "tex" => "LaTeX",
        "ini" | "cfg" | "conf" => "config",
        "desktop" => "desktop entry",
        "service" | "timer" | "socket" | "mount" | "target" => "systemd unit",
        "csv" => "CSV",
        "tsv" => "TSV",
        "log" => "log",
        "diff" | "patch" => "diff",
        "txt" | "text" => "text",
        _ => "",
    };
    if !by_ext.is_empty() {
        return by_ext;
    }
    // a script with no extension: the #! line says
    let first = head.split(|&b| b == b'\n').next().unwrap_or_default();
    let first = String::from_utf8_lossy(first);
    if let Some(cmd) = first.strip_prefix("#!") {
        let prog = cmd.split_whitespace().map(|w| w.rsplit('/').next().unwrap_or(w)).find(|w| *w != "env" && !w.starts_with('-')).unwrap_or("");
        return match prog {
            p if p.starts_with("python") => "Python",
            "bash" | "sh" | "dash" | "ksh" => "Shell",
            "zsh" => "Zsh",
            "fish" => "Fish",
            "node" | "deno" | "bun" => "JavaScript",
            "ruby" => "Ruby",
            "perl" => "Perl",
            "lua" => "Lua",
            _ => "script",
        };
    }
    "text"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn rows_know_their_lines() {
        let src: Vec<Line<'static>> = vec![Line::from("short"), Line::from("x".repeat(25)), Line::from(""), Line::from(vec!["ab".red(), "cd".blue()])];
        let (lines, info) = layout(&src, 16); // 6 for the gutter, 10 for the text
        let got: Vec<String> = lines.iter().map(text).collect();
        assert_eq!(got, ["  1 │ short", "  2 │ xxxxxxxxxx", "    │ xxxxxxxxxx", "    │ xxxxx", "  3 │ ", "  4 │ abcd"]);
        assert_eq!(info.iter().map(|r| (r.src, r.soft)).collect::<Vec<_>>(), [(0, false), (1, false), (1, true), (1, true), (2, false), (3, false)]);
        assert!(info.iter().all(|r| r.start == 6));
        // the colours stay with their letters
        assert_eq!(lines[5].spans.len(), 4);
    }

    #[test]
    fn selections_copy_the_text_not_the_gutter() {
        let src: Vec<Line<'static>> = vec![Line::from("fn main() {"), Line::from("    let long_name = 1;"), Line::from("}")];
        let (lines, info) = layout(&src, 20); // 6 of gutter, 14 of text: the second line wraps
        // from "main" to the end of the wrapped line, joined back without a break
        let got = selected_text(&lines, &info, (0, 9), (2, 6 + 14), "");
        assert_eq!(got, "main() {\n    let long_name = 1;");
        // the gutter can't be copied, even when the selection starts in it
        assert_eq!(selected_text(&lines, &info, (3, 0), (3, 7), ""), "}");
        assert_eq!(word_at(&lines[1], 15), (14, 20)); // "long_n", up to where the line wraps
        assert_eq!(word_at(&lines[0], 7), (6, 8)); // "fn"
        assert_eq!(word_at(&lines[0], 13), (13, 15)); // "()"
        assert_eq!(word_at(&lines[0], 8), (8, 9)); // the space between
    }

    #[test]
    fn what_a_file_is() {
        assert_eq!(language(Path::new("main.rs"), b""), "Rust");
        assert_eq!(language(Path::new("Makefile"), b""), "Makefile");
        assert_eq!(language(Path::new("thing"), b"#!/usr/bin/env python3\nprint()"), "Python");
        assert_eq!(language(Path::new("notes"), b"hello"), "text");
        assert_eq!(status(Path::new("a.rs"), b"fn x() {\n    y();\n        z();\n}\n"), "Rust · LF · UTF-8 · 4 spaces");
        assert_eq!(status(Path::new("a.c"), b"int x;\r\n\tf();\r\n"), "C · CRLF · UTF-8 · tabs");
        assert_eq!(indent("a:\n  b:\n    c\n  d\n"), Some("2 spaces".into()));
    }
}
