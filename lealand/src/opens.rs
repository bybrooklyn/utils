//! What you open things with, so `op` and Enter learn it. Every launch adds a line to
//! ~/.local/share/lealand/opens: when, the file's type and ending, and the app. An app's score
//! for a file is its uses, newer ones counting for more (like `/` ranks folders), and uses for
//! the same type or ending counting for more than uses for a related one (a .toml file is plain
//! text, like a .rs file). Delete in the picker adds a line that forgets an app for a type.

use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn file() -> PathBuf {
    env::var_os("XDG_DATA_HOME").map_or_else(|| crate::jump::home().join(".local/share"), PathBuf::from).join("lealand/opens")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A file's ending, lowercase, or "-" when it has none.
pub fn ending(p: &Path) -> String {
    p.extension().map_or("-".into(), |e| e.to_string_lossy().to_lowercase())
}

/// Notes that `app` opened a file of type `mime` with ending `ext`.
pub fn record(mime: &str, ext: &str, app: &Path) {
    append(&format!("{} use {mime} {ext} {}", now(), app.display()));
}

/// Forgets `app` for type `mime`: uses before now don't count for it.
pub fn forget(mime: &str, app: &Path) {
    append(&format!("{} forget {mime} - {}", now(), app.display()));
}

fn append(line: &str) {
    let f = file();
    let _ = fs::create_dir_all(f.parent().unwrap_or(Path::new("/")));
    if let Ok(mut out) = fs::OpenOptions::new().create(true).append(true).open(&f) {
        let _ = writeln!(out, "{line}");
    }
    // the newest 2,000 are plenty
    if fs::metadata(&f).is_ok_and(|m| m.len() > 256 * 1024) {
        let text = fs::read_to_string(&f).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let _ = fs::write(&f, lines[lines.len().saturating_sub(2000)..].join("\n") + "\n");
    }
}

/// How one app stands for a file: its score (which orders the picker), how many of its opens
/// count, how much those opens say (a same-type open is 1, an open of a related type less), and
/// the endings it was used for, most used first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    pub score: f64,
    pub uses: usize,
    pub evidence: f64,
    pub endings: Vec<String>,
}

/// Each app's standing for a file of type `mime` (whose kinds, nearest first, are `kinds`) and
/// ending `ext`. `explicit` is lealand.toml's [openers]: an app picked with Enter for a related
/// type moves up the picker, but only opens count as evidence for opening without asking.
pub fn standings(mime: &str, kinds: &[String], ext: &str, explicit: &HashMap<String, PathBuf>) -> HashMap<PathBuf, Standing> {
    standings_from(&fs::read_to_string(file()).unwrap_or_default(), now(), mime, kinds, ext, explicit)
}

pub fn standings_from(log: &str, now: u64, mime: &str, kinds: &[String], ext: &str, explicit: &HashMap<String, PathBuf>) -> HashMap<PathBuf, Standing> {
    // how much a use for type `m` with ending `e` says about this file
    let related = |m: &str, e: &str| -> f64 {
        if m == mime || (e == ext && ext != "-") {
            return 3.0;
        }
        let theirs = crate::apps::ancestors(m);
        // the kinds both are (the file's own type among them), below plain text; plain text
        // itself says less
        let mine = std::iter::once(mime).chain(kinds.iter().map(String::as_str));
        let shared = mine.filter(|k| theirs.iter().any(|t| t == k) || m == *k).map(|k| if k == "text/plain" { 0.5 } else { 1.0 }).sum::<f64>();
        let family = |t: &str| t.split('/').next().unwrap_or("").to_string();
        let media = matches!(family(mime).as_str(), "image" | "audio" | "video") && family(m) == family(mime);
        shared.max(if media { 0.5 } else { 0.0 })
    };
    let mut forgot: HashMap<PathBuf, u64> = HashMap::new();
    for line in log.lines() {
        let f: Vec<&str> = line.splitn(5, ' ').collect();
        if let [ts, "forget", m, _, app] = f[..]
            && m == mime
        {
            forgot.insert(PathBuf::from(app), ts.parse().unwrap_or(0));
        }
    }
    let mut out: HashMap<PathBuf, Standing> = HashMap::new();
    let mut ends: HashMap<PathBuf, HashMap<String, usize>> = HashMap::new();
    for line in log.lines() {
        let f: Vec<&str> = line.splitn(5, ' ').collect();
        let [ts, "use", m, e, app] = f[..] else { continue };
        let ts: u64 = ts.parse().unwrap_or(0);
        let app = PathBuf::from(app);
        if forgot.get(&app).is_some_and(|t| ts <= *t) {
            continue;
        }
        let age = now.saturating_sub(ts);
        let w = match age {
            0..3600 => 4.0,
            3600..86400 => 2.0,
            86400..604800 => 1.0,
            604800..7776000 => 0.25,
            _ => continue,
        };
        let r = related(m, e);
        if r <= 0.0 {
            continue;
        }
        let s = out.entry(app.clone()).or_default();
        s.score += w * r;
        s.uses += 1;
        // two opens of the same type, about four of a closely related one, six of plain text
        s.evidence += match r {
            r if r >= 3.0 => 1.0,
            r if r >= 1.0 => 0.5,
            _ => 1.0 / 3.0,
        };
        *ends.entry(app).or_default().entry(e.to_string()).or_default() += 1;
    }
    for (m, app) in explicit {
        let r = related(m, "");
        if r > 0.0 && !forgot.contains_key(app) {
            out.entry(app.clone()).or_default().score += 4.0 * r;
        }
    }
    for (app, e) in ends {
        let mut v: Vec<(String, usize)> = e.into_iter().filter(|(x, _)| x != "-").collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        if let Some(s) = out.get_mut(&app) {
            s.endings = v.into_iter().map(|x| x.0).collect();
        }
    }
    out
}

/// The app to open a file with without asking: the one with the best score, when its opens say
/// enough (two of this type, or more of related ones) and nothing else comes close.
pub fn best(standings: &HashMap<PathBuf, Standing>) -> Option<(PathBuf, Standing)> {
    let mut v: Vec<(&PathBuf, &Standing)> = standings.iter().collect();
    v.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    let (app, top) = v.first()?;
    let clear = v.get(1).is_none_or(|(_, second)| top.score >= second.score * 1.5);
    (top.evidence >= 1.99 && clear).then(|| ((*app).clone(), (*top).clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000;

    fn kinds(m: &str) -> Vec<String> {
        crate::apps::ancestors(m)
    }

    #[test]
    fn uses_rank_apps() {
        let log = format!(
            "{t} use text/rust rs /apps/kate.desktop\n{t} use text/rust rs /apps/kate.desktop\n{t} use text/rust rs /apps/code.desktop\n{old} use text/rust rs /apps/vim.desktop\n",
            t = NOW - 60,
            old = NOW - 400 * 86400,
        );
        let s = standings_from(&log, NOW, "text/rust", &kinds("text/rust"), "rs", &HashMap::new());
        assert_eq!(s[Path::new("/apps/kate.desktop")].uses, 2);
        assert!(s[Path::new("/apps/kate.desktop")].score > s[Path::new("/apps/code.desktop")].score);
        assert!(!s.contains_key(Path::new("/apps/vim.desktop"))); // over 90 days ago
        assert_eq!(best(&s).map(|b| b.0), Some(PathBuf::from("/apps/kate.desktop")));
    }

    #[test]
    fn one_use_doesnt_decide() {
        let log = format!("{} use application/pdf pdf /apps/okular.desktop\n", NOW - 60);
        let s = standings_from(&log, NOW, "application/pdf", &[], "pdf", &HashMap::new());
        assert_eq!(best(&s), None);
    }

    #[test]
    fn related_types_count_for_less() {
        if !Path::new("/usr/share/mime/subclasses").exists() {
            return;
        }
        // kate for rust, twice: that's not enough for a .toml file (plain text too) on its own
        let twice = format!("{t} use text/rust rs /apps/kate.desktop\n{t} use text/rust rs /apps/kate.desktop\n", t = NOW - 60);
        let toml = standings_from(&twice, NOW, "application/toml", &kinds("application/toml"), "toml", &HashMap::new());
        assert_eq!(toml[Path::new("/apps/kate.desktop")].uses, 2);
        assert!(toml[Path::new("/apps/kate.desktop")].score < 12.0 * 2.0); // less than for rust itself
        assert!(best(&toml).is_none());
        // six times is
        let log = twice.repeat(3);
        let toml = standings_from(&log, NOW, "application/toml", &kinds("application/toml"), "toml", &HashMap::new());
        assert!(best(&toml).is_some());
        assert_eq!(toml[Path::new("/apps/kate.desktop")].endings, ["rs"]);
        let png = standings_from(&log, NOW, "image/png", &kinds("image/png"), "png", &HashMap::new());
        assert!(png.is_empty());
    }

    #[test]
    fn a_pick_for_one_type_doesnt_decide_another() {
        if !Path::new("/usr/share/mime/subclasses").exists() {
            return;
        }
        // picked with Enter, never opened: it ranks first in the picker, and still asks
        let explicit = HashMap::from([
            ("text/rust".to_string(), PathBuf::from("/apps/kate.desktop")),
            ("audio/x-opus+ogg".to_string(), PathBuf::from("/apps/vlc.desktop")),
            ("audio/x-vorbis+ogg".to_string(), PathBuf::from("/apps/vlc.desktop")),
        ]);
        let json = standings_from("", NOW, "application/json", &kinds("application/json"), "json", &explicit);
        assert!(best(&json).is_none());
        let flac = standings_from("", NOW, "audio/flac", &kinds("audio/flac"), "flac", &explicit);
        assert!(flac.get(Path::new("/apps/vlc.desktop")).is_some_and(|s| s.score > 0.0));
        assert!(best(&flac).is_none());
    }

    #[test]
    fn forgetting_wipes_the_slate() {
        let log = format!(
            "{t} use application/x-executable - /apps/playtest.desktop\n{t} use application/x-executable - /apps/playtest.desktop\n{f} forget application/x-executable - /apps/playtest.desktop\n",
            t = NOW - 120,
            f = NOW - 60,
        );
        let s = standings_from(&log, NOW, "application/x-executable", &[], "-", &HashMap::new());
        assert!(s.is_empty());
        // and an app picked with Enter counts, until it's forgotten
        let explicit = HashMap::from([("application/x-executable".to_string(), PathBuf::from("/apps/playtest.desktop"))]);
        assert!(standings_from("", NOW, "application/x-executable", &[], "-", &explicit).contains_key(Path::new("/apps/playtest.desktop")));
        assert!(standings_from(&log, NOW, "application/x-executable", &[], "-", &explicit).is_empty());
    }
}
