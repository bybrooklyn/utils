//! Sizes, dates and paths as people write them, both ways.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_width::UnicodeWidthChar;

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// 1536 -> "1.5k", in steps of 1024.
pub fn human(n: u64) -> String {
    const UNITS: [&str; 6] = ["", "k", "M", "G", "T", "P"];
    let (mut f, mut i) = (n as f64, 0);
    while f >= 1000.0 && i < 5 {
        f /= 1024.0;
        i += 1;
    }
    match i {
        0 => n.to_string(),
        _ if f < 9.95 => format!("{f:.1}{}", UNITS[i]),
        _ => format!("{f:.0}{}", UNITS[i]),
    }
}

/// 1234567 -> "1,234,567".
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let digits = s.chars().enumerate();
    digits.map(|(i, c)| if i > 0 && (s.len() - i).is_multiple_of(3) { format!(",{c}") } else { c.into() }).collect()
}

/// "1 file", "2 files".
pub fn count(n: u64, what: &str) -> String {
    format!("{} {what}{}", thousands(n), if n == 1 { "" } else { "s" })
}

pub fn pct(frac: f64) -> String {
    if frac > 0.0 && frac < 0.01 { "<1%".into() } else { format!("{:.0}%", frac * 100.0) }
}

/// "10M", "1.5g", "300 KiB" or plain bytes.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let s = s.strip_suffix("ib").or(s.strip_suffix('b')).unwrap_or(&s);
    let (num, power) = match s.chars().last()? {
        c @ ('k' | 'm' | 'g' | 't' | 'p') => (&s[..s.len() - 1], "kmgtp".find(c)? as i32 + 1),
        _ => (s, 0),
    };
    let n: f64 = num.trim().parse().ok()?;
    (n >= 0.0 && n.is_finite()).then(|| (n * 1024f64.powi(power)) as u64)
}

/// "90s", "10m", "2h", "30d", "6w" or "1y", in seconds.
pub fn parse_age(s: &str) -> Option<i64> {
    let unit = match s.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        'w' => 7 * 86400,
        'y' => 365 * 86400,
        _ => return None,
    };
    s[..s.len() - 1].parse::<u32>().ok().map(|n| i64::from(n) * unit)
}

pub fn ago(t: i64) -> String {
    match now() - t {
        i64::MIN..60 => "just now".into(),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86400 => format!("{}h ago", s / 3600),
        86400..172800 => "yesterday".into(),
        s @ 172800..2592000 => format!("{}d ago", s / 86400),
        s @ 2592000..31536000 => format!("{}mo ago", s / 2592000),
        s => format!("{}y ago", s / 31536000),
    }
}

/// Unix seconds as 2026-12-28T10:30:00Z.
pub fn iso(t: i64) -> String {
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    // days to a date, with years starting in March so a leap day comes last
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// A name that's safe to print: a file can be called anything, terminal commands included.
pub fn clean(s: &OsStr) -> String {
    s.to_string_lossy().chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", clean(rest.as_os_str())),
        Err(_) => clean(p.as_os_str()),
    }
}

pub fn width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Cut to `w` columns with an ellipsis, or filled up to it with spaces.
pub fn fit(s: &str, w: usize) -> String {
    let total = width(s);
    if total <= w {
        return format!("{s}{}", " ".repeat(w - total));
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    if w > used {
        out.push('…');
        used += 1;
    }
    out + &" ".repeat(w - used)
}

/// Cut to `w` columns from the start, keeping the end, which says the most in a path.
pub fn fit_end(s: &str, w: usize) -> String {
    let mut over = width(s).saturating_sub(w);
    if over == 0 {
        return s.into();
    }
    over += 1; // for the ellipsis
    let mut rest = s.chars();
    while over > 0 {
        let Some(c) = rest.next() else { break };
        over = over.saturating_sub(c.width().unwrap_or(0));
    }
    if w == 0 { String::new() } else { format!("…{}", rest.as_str()) }
}

/// A bar `w` cells wide, to an eighth of a cell: the filled part and how many cells are left.
pub fn bar(frac: f64, w: usize) -> (String, usize) {
    const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let units = (frac.clamp(0.0, 1.0) * (w * 8) as f64).round() as usize;
    let part = EIGHTHS[units % 8];
    ("█".repeat(units / 8) + part, w - units / 8 - usize::from(!part.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_ages() {
        assert_eq!(parse_size("1.5G"), Some(3 << 29));
        assert_eq!(parse_size("300 KiB"), Some(300 << 10));
        assert_eq!(parse_size("12"), Some(12));
        assert_eq!(parse_size("10MB"), Some(10 << 20));
        for bad in ["", "x", "-1", "G", "1Q", "é"] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
        assert_eq!((parse_age("2h"), parse_age("5"), parse_age("é"), parse_age("-1d")), (Some(7200), None, None, None));
        assert_eq!((human(999), human(1536), human(1 << 40)), ("999".into(), "1.5k".into(), "1.0T".into()));
        assert_eq!((thousands(1234567), count(1, "file")), ("1,234,567".into(), "1 file".into()));
    }

    #[test]
    fn dates() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1709210096), "2024-02-29T12:34:56Z");
        assert_eq!(iso(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn fitting() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(width(&fit("日本語テキスト", 6)), 6);
        assert_eq!(fit_end("/a/b/cdef", 5), "…cdef");
        assert_eq!(bar(0.5, 4), ("██".into(), 2));
        assert_eq!(bar(1.0, 4), ("████".into(), 0));
        assert_eq!(clean(OsStr::new("a\x1b[2Jb")), "a\u{fffd}[2Jb");
    }
}
