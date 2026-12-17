//! What this machine is, for `ll fetch` and the ? screen. On Linux it's read from /proc and
//! /sys, plus kscreen-doctor on KDE for refresh rates and scaling; on macOS from sysctl, vm_stat,
//! the mounted filesystems and (for `ll fetch` only, it's slow) system_profiler.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use crate::pal;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::CString,
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// A command's output, or nothing if it isn't there, fails, or takes longer than `limit`
/// (nvidia-smi and wpctl can hang when their daemon does).
pub fn out_timeout(cmd: &str, args: &[&str], limit: Duration) -> String {
    let Ok(mut child) = Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return String::new() };
    let mut pipe = child.stdout.take();
    // read on the side, so a chatty command can't fill the pipe and stall
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let until = Instant::now() + limit;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(3)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let buf = reader.join().unwrap_or_default();
    if ok { String::from_utf8_lossy(&buf).trim().to_string() } else { String::new() }
}

/// How long a probe may take before it's left out.
const PROBE: Duration = Duration::from_millis(800);

pub struct Item {
    pub group: &'static str,
    pub icon: char,
    pub label: &'static str,
    pub value: String,
    /// how full, 0 to 1, for memory and disks
    pub bar: Option<f64>,
}

fn item(group: &'static str, icon: char, label: &'static str, value: String) -> Item {
    Item { group, icon, label, value, bar: None }
}

/// Everything there is to say. `full` adds what's slow to find out (on macOS, the graphics and
/// monitors), which `ll fetch` wants and the ? screen can do without.
pub fn all(full: bool) -> Vec<Item> {
    #[cfg(target_os = "macos")]
    return mac::all(full);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = full;
        linux()
    }
}

fn linux() -> Vec<Item> {
    let before = cpu_times();
    let started = Instant::now();
    // the slow ones (a program to run, or a big file to read) all at once, each on its own thread
    let (pkgs, gpus, monitors, audio, wifi, look) = thread::scope(|s| {
        let pkgs = s.spawn(pacman);
        let gpus = s.spawn(gpus);
        let monitors = s.spawn(monitors);
        let audio = s.spawn(audio);
        let wifi = s.spawn(wifi);
        let look = s.spawn(look);
        (pkgs.join().unwrap_or_default(), gpus.join().unwrap_or_default(), monitors.join().unwrap_or_default(), audio.join().unwrap_or_default(), wifi.join().unwrap_or_default(), look.join().unwrap_or_default())
    });
    let mut v = vec![
        item("system", '\u{f303}', "os", os()),
        item("system", '\u{f2db}', "board", board()),
        item("system", '\u{f17c}', "kernel", read("/proc/sys/kernel/osrelease")),
        item("system", '\u{f017}', "uptime", uptime()),
        item("system", '\u{f187}', "packages", packages(pkgs.0)),
        item("system", '\u{f108}', "desktop", desktop(&pkgs.1)),
    ];
    v.extend(look);
    v.extend([
        item("system", '\u{f489}', "shell", env::var("SHELL").unwrap_or_default().rsplit('/').next().unwrap_or("").to_string()),
        item("system", '\u{f120}', "terminal", terminal()),
        item("system", '\u{f1ab}', "language", env::var("LANG").unwrap_or_default()),
        item("hardware", '\u{f2db}', "cpu", cpu()),
    ]);
    // busy, over the time the probes above took: no waiting just to measure it
    let wait = Duration::from_millis(40).saturating_sub(started.elapsed());
    thread::sleep(wait);
    v.push(load(before, cpu_times()));
    for g in gpus {
        v.push(item("hardware", '\u{f26c}', "gpu", g.0));
        if let Some(vram) = g.1 {
            v.push(vram);
        }
    }
    v.extend(memory());
    v.extend(batteries());
    v.extend(audio);
    v.extend(monitors.into_iter().map(|m| item("display", '\u{f108}', "monitor", m)));
    v.extend(disks());
    v.extend(addresses().into_iter().map(|a| item("network", '\u{f0ac}', "local ip", a)));
    v.extend(wifi);
    v.retain(|i| !i.value.is_empty());
    v
}

/// User and idle time of all CPUs so far, from /proc/stat.
fn cpu_times() -> (u64, u64) {
    let text = read("/proc/stat");
    let v: Vec<u64> = text.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
    (v.iter().sum(), idle)
}

/// How busy the CPU was between two readings, the load averages and how many processes run.
fn load(a: (u64, u64), b: (u64, u64)) -> Item {
    let (total, idle) = (b.0.saturating_sub(a.0), b.1.saturating_sub(a.1));
    let busy = if total > 0 { Some(1.0 - idle as f64 / total as f64) } else { None };
    let avg: Vec<String> = read("/proc/loadavg").split_whitespace().take(3).map(String::from).collect();
    let procs = fs::read_dir("/proc").map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|c| c.is_ascii_digit())).count()).unwrap_or(0);
    let mut value = String::new();
    if avg.len() == 3 {
        value = format!("{} · {} · {}", avg[0], avg[1], avg[2]);
    }
    if procs > 0 {
        value += &format!(", {} processes", crate::thousands(procs));
    }
    Item { group: "hardware", icon: '\u{f4bc}', label: "load", value, bar: busy }
}

fn read(p: &str) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_string()
}

fn os() -> String {
    let text = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("Linux").trim_matches('"').to_string();
    format!("{name} {}", env::consts::ARCH)
}

fn board() -> String {
    let vendor = read("/sys/devices/virtual/dmi/id/board_vendor").replace("Micro-Star International Co., Ltd.", "MSI");
    let vendor = vendor.split(" Co").next().unwrap_or(&vendor).to_string();
    let name = read("/sys/devices/virtual/dmi/id/board_name");
    let name = name.split(" (").next().unwrap_or(&name).to_string();
    let mut s = format!("{vendor} {name}").trim().to_string();
    let bios = read("/sys/devices/virtual/dmi/id/bios_version");
    if !bios.is_empty() && !s.is_empty() {
        // the date is mm/dd/yyyy; written the other way round, it sorts and reads anywhere
        let date = read("/sys/devices/virtual/dmi/id/bios_date");
        let date = match date.split('/').collect::<Vec<_>>()[..] {
            [m, d, y] => format!(" from {y}-{m}-{d}"),
            _ => String::new(),
        };
        s += &format!(", BIOS {bios}{date}");
    }
    s
}

fn uptime() -> String {
    duration(read("/proc/uptime").split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0))
}

fn duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h {m} min"),
    }
}

/// The pacman database's folders, one per package (name-version-release): how many, and the
/// Plasma version from plasma-workspace's, which saves starting plasmashell to ask it.
fn pacman() -> (usize, String) {
    let Ok(d) = fs::read_dir("/var/lib/pacman/local") else { return (0, String::new()) };
    let (mut n, mut plasma) = (0, String::new());
    for e in d.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        n += 1;
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix("plasma-workspace-") {
            // 6.8.4-1.1: the version, then the release after the last dash
            plasma = rest.rsplit_once('-').map_or(rest, |(v, _)| v).to_string();
        }
    }
    (n, plasma)
}

fn packages(pacman: usize) -> String {
    let count = |p: &str| fs::read_dir(p).map(|d| d.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).count()).unwrap_or(0);
    let flatpak = count("/var/lib/flatpak/app") + count(&format!("{}/.local/share/flatpak/app", env::var("HOME").unwrap_or_default()));
    let mut parts = Vec::new();
    if pacman > 0 {
        parts.push(format!("{pacman} pacman"));
    }
    if flatpak > 0 {
        parts.push(format!("{flatpak} flatpak"));
    }
    parts.join(", ")
}

fn desktop(plasma: &str) -> String {
    let de = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let plasma = if plasma.is_empty() && de == "KDE" { out_timeout("plasmashell", &["--version"], PROBE).replace("plasmashell ", "") } else { plasma.to_string() };
    let de = match de.as_str() {
        "KDE" if !plasma.is_empty() => format!("KDE Plasma {plasma}"),
        "KDE" => "KDE Plasma".into(),
        _ => de,
    };
    match (de.is_empty(), session.is_empty()) {
        (true, _) => session,
        (_, true) => de,
        _ => format!("{de} on {}", if session == "wayland" { "Wayland" } else { &session }),
    }
}

fn cpu() -> String {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let name = text.lines().find_map(|l| l.strip_prefix("model name")?.split_once(':').map(|x| x.1.trim().to_string())).unwrap_or_default();
    let name = cpu_name(&name);
    let threads = text.lines().filter(|l| l.starts_with("processor")).count();
    let ghz = read("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").parse::<f64>().map(|k| format!(" up to {:.1} GHz", k / 1e6)).unwrap_or_default();
    let temp = hwmon_temp(&["k10temp", "coretemp", "zenpower"]).map(|t| format!(", {t:.0} °C")).unwrap_or_default();
    format!("{name}, {threads} threads{ghz}{temp}")
}

/// "AMD Ryzen 7 9700X 8-Core Processor" is an AMD Ryzen 7 9700X: the cores are said after it.
fn cpu_name(raw: &str) -> String {
    let name = raw.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    let name = name.split(" with ").next().unwrap_or("").split(" @ ").next().unwrap_or("");
    name.split_whitespace()
        .filter(|w| !w.eq_ignore_ascii_case("processor") && !w.eq_ignore_ascii_case("cpu") && !w.to_ascii_lowercase().ends_with("-core"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the terminal is, with its version and, for Ghostty, the font it's set to.
fn terminal() -> String {
    let program = env::var("TERM_PROGRAM").ok();
    let name = program.clone().unwrap_or_else(|| env::var("TERM").unwrap_or_default());
    let mut s = name.clone();
    if let Some(v) = env::var("TERM_PROGRAM_VERSION").ok().filter(|_| program.is_some()) {
        s += &format!(" {}", v.split('-').next().unwrap_or(&v));
    }
    if name == "ghostty" {
        let dir = env::var_os("XDG_CONFIG_HOME").map_or_else(|| super::jump::home().join(".config"), std::path::PathBuf::from).join("ghostty");
        let font = ["config", "config.ghostty"].iter().find_map(|f| {
            fs::read_to_string(dir.join(f)).ok()?.lines().find_map(|l| Some(l.trim().strip_prefix("font-family")?.trim_start().strip_prefix('=')?.trim().trim_matches('"').to_string()))
        });
        if let Some(f) = font.filter(|f| !f.is_empty()) {
            s += &format!(", {f}");
        }
    }
    s
}

/// The desktop's theme, icons and font, from KDE's settings or else GTK's; whatever is set.
fn look() -> Vec<Item> {
    let home = super::jump::home();
    let kde = fs::read_to_string(home.join(".config/kdeglobals")).unwrap_or_default();
    let gtk = fs::read_to_string(home.join(".config/gtk-3.0/settings.ini")).unwrap_or_default();
    let ini = |text: &str, section: &str, key: &str| {
        let mut on = section.is_empty();
        for l in text.lines() {
            if l.starts_with('[') {
                on = section.is_empty() || l == format!("[{section}]");
            } else if on && let Some(v) = l.strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')) {
                return v.trim().to_string();
            }
        }
        String::new()
    };
    let pick = |a: String, b: String| if a.is_empty() { b } else { a };
    let theme = pick(ini(&kde, "General", "ColorScheme"), ini(&gtk, "Settings", "gtk-theme-name"));
    let icons = pick(ini(&kde, "Icons", "Theme"), ini(&gtk, "Settings", "gtk-icon-theme-name"));
    // KDE writes "Noto Sans,10,-1,5,…"; GTK "Noto Sans,  10"
    let font = pick(ini(&kde, "General", "font"), ini(&gtk, "Settings", "gtk-font-name"));
    let font = match font.split(',').map(str::trim).collect::<Vec<_>>()[..] {
        [name, size, ..] if !name.is_empty() => format!("{name} {size}"),
        _ => font.trim().to_string(),
    };
    let mut parts = Vec::new();
    if !theme.is_empty() {
        parts.push(theme);
    }
    if !icons.is_empty() {
        parts.push(format!("{icons} icons"));
    }
    let mut v = vec![item("system", '\u{f1fc}', "theme", parts.join(", "))];
    v.push(item("system", '\u{f031}', "font", font));
    v
}

/// The default sound output and its volume, from PipeWire.
fn audio() -> Vec<Item> {
    let (desc, vol) = thread::scope(|s| {
        let d = s.spawn(|| out_timeout("wpctl", &["inspect", "@DEFAULT_AUDIO_SINK@"], PROBE));
        let v = s.spawn(|| out_timeout("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"], PROBE));
        (d.join().unwrap_or_default(), v.join().unwrap_or_default())
    });
    let name = desc.lines().find_map(|l| l.trim().trim_start_matches("* ").strip_prefix("node.description = ").map(|v| v.trim_matches('"').to_string())).unwrap_or_default();
    if name.is_empty() {
        return Vec::new();
    }
    // "Volume: 0.55" or "Volume: 0.30 [MUTED]"
    let level = vol.strip_prefix("Volume:").and_then(|r| r.split_whitespace().next()?.parse::<f64>().ok());
    let muted = vol.contains("MUTED");
    let value = match level {
        _ if muted => format!("{name}, muted"),
        Some(l) => format!("{name}, {:.0}%", l * 100.0),
        None => name,
    };
    vec![item("hardware", '\u{f028}', "audio", value)]
}

/// Batteries: a laptop's, and those of wireless mice and the like, with how full each is.
fn batteries() -> Vec<Item> {
    let mut v = Vec::new();
    let mut found: Vec<_> = fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten().map(|e| e.path()).collect();
    found.sort();
    for p in found {
        let get = |f: &str| fs::read_to_string(p.join(f)).unwrap_or_default().trim().to_string();
        if get("type") != "Battery" {
            continue;
        }
        let device = get("scope") == "Device";
        let name = if device { get("model_name") } else { String::new() };
        let name = if name.is_empty() { if device { "a device".to_string() } else { "battery".to_string() } } else { name };
        let status = get("status").to_lowercase();
        let pct = get("capacity").parse::<f64>().ok();
        let level = get("capacity_level").to_lowercase();
        let mut value = name;
        if pct.is_none() && !level.is_empty() && level != "unknown" {
            value += &format!(", {level}");
        }
        if !status.is_empty() && status != "unknown" {
            value += &format!(", {status}");
        }
        v.push(Item { group: "hardware", icon: '\u{f240}', label: "battery", value, bar: pct.map(|p| p / 100.0) });
    }
    v
}

/// The Wi-Fi network, when a wireless card is connected: its name, band and signal.
fn wifi() -> Vec<Item> {
    let mut v = Vec::new();
    for e in fs::read_dir("/sys/class/net").into_iter().flatten().flatten() {
        let p = e.path();
        if !p.join("wireless").exists() || read(&p.join("operstate").to_string_lossy()) != "up" {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let link = out_timeout("iw", &["dev", &name, "link"], PROBE);
        let field = |k: &str| link.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string())).unwrap_or_default();
        let ssid = field("SSID:");
        if ssid.is_empty() {
            continue;
        }
        let band = field("freq:").split('.').next().and_then(|f| f.parse::<u32>().ok()).map_or(String::new(), |f| match f {
            5925.. => ", 6 GHz".into(),
            5000.. => ", 5 GHz".into(),
            _ => ", 2.4 GHz".into(),
        });
        let signal = field("signal:");
        let signal = if signal.is_empty() { String::new() } else { format!(", {signal}") };
        v.push(item("network", '\u{f1eb}', "wifi", format!("{ssid} ({name}{band}{signal})")));
    }
    v
}

fn hwmon_temp(names: &[&str]) -> Option<f64> {
    fs::read_dir("/sys/class/hwmon").ok()?.flatten().find_map(|e| {
        let p = e.path();
        let name = fs::read_to_string(p.join("name")).ok()?;
        names.contains(&name.trim()).then(|| fs::read_to_string(p.join("temp1_input")).ok()?.trim().parse::<f64>().ok().map(|m| m / 1000.0))?
    })
}

/// Display controllers on the PCI bus, named from the hwdata database (what lspci reads, without
/// the 180 ms it takes to start), with their driver, temperature, how busy they are, and a bar
/// for their memory.
fn gpus() -> Vec<(String, Option<Item>)> {
    // nvidia-smi starts in the background while pci.ids is read
    let nv = thread::spawn(|| {
        if !Path::new("/sys/module/nvidia").exists() {
            return Vec::new();
        }
        let text = out_timeout("nvidia-smi", &["--query-gpu=pci.bus_id,temperature.gpu,utilization.gpu,memory.used,memory.total", "--format=csv,noheader,nounits"], PROBE);
        text.lines().map(|l| l.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>()).filter(|f| f.len() == 5).collect()
    });
    let ids = fs::read_to_string("/usr/share/hwdata/pci.ids").unwrap_or_default();
    let get = |p: &Path, f: &str| fs::read_to_string(p.join(f)).unwrap_or_default().trim().trim_start_matches("0x").to_string();
    let mut found: Vec<_> = fs::read_dir("/sys/bus/pci/devices").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| get(p, "class").starts_with("03")).collect();
    found.sort();
    let nv_rows = nv.join().unwrap_or_default();
    let mut names: Vec<(String, Option<Item>)> = found
        .iter()
        .map(|p| {
            let (vendor, model) = pci_name(&ids, &get(p, "vendor"), &get(p, "device"));
            let vendor = ["NVIDIA", "AMD", "Intel"].into_iter().find(|v| vendor.contains(v) || (*v == "AMD" && vendor.contains("ATI"))).unwrap_or(vendor.as_str()).to_string();
            let short = model.rsplit_once('[').and_then(|(_, r)| r.split(']').next()).unwrap_or(&model);
            let short = short.split('/').next().unwrap_or(short).trim();
            let built_in = vendor == "AMD" && (short.ends_with('M') || model.contains("Granite") || model.contains("Raphael"));
            let driver = fs::read_link(p.join("driver")).ok().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
            let version = if driver == "nvidia" { read("/sys/module/nvidia/version") } else { String::new() };
            let mut s = format!("{vendor} {short}");
            if built_in {
                s += " (built in)";
            }
            if !driver.is_empty() {
                s += &format!(", {driver} {version}");
            }
            let mut s = s.trim().to_string();
            // NVIDIA says through nvidia-smi, matched by bus address; AMD through sysfs
            let bus = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let smi = nv_rows.iter().find(|f| f[0].to_lowercase().ends_with(&bus));
            let num = |x: &str| x.parse::<f64>().ok();
            let (temp, busy, used, total) = match smi {
                Some(f) => (num(&f[1]), num(&f[2]), num(&f[3]).map(|m| m * 1048576.0), num(&f[4]).map(|m| m * 1048576.0)),
                None => (
                    amd_temp(p),
                    num(&get(p, "gpu_busy_percent")),
                    num(&get(p, "mem_info_vram_used")),
                    num(&get(p, "mem_info_vram_total")),
                ),
            };
            if let Some(t) = temp {
                s += &format!(", {t:.0} °C");
            }
            if let Some(b) = busy {
                s += &format!(", {b:.0}% busy");
            }
            let vram = total.filter(|t| *t > 0.0).map(|t| {
                let used = used.unwrap_or(0.0);
                Item { group: "hardware", icon: ' ', label: "vram", value: format!("{} of {}", gib(used), gib(t)), bar: Some(used / t) }
            });
            (s, vram)
        })
        .collect();
    names.sort_by_key(|g| g.0.contains("built in"));
    names
}

/// An AMD card's temperature, from the hwmon folder under its PCI device.
fn amd_temp(dev: &Path) -> Option<f64> {
    let hw = fs::read_dir(dev.join("hwmon")).ok()?.flatten().next()?.path();
    fs::read_to_string(hw.join("temp1_input")).ok()?.trim().parse::<f64>().ok().map(|m| m / 1000.0)
}

/// Bytes as GiB, or MiB under one.
fn gib(b: f64) -> String {
    let g = b / 1073741824.0;
    if g >= 1.0 { format!("{g:.1} GiB").replace(".0 GiB", " GiB") } else { format!("{:.0} MiB", b / 1048576.0) }
}

fn pci_name(ids: &str, vendor: &str, device: &str) -> (String, String) {
    let mut lines = ids.lines().skip_while(|l| !l.starts_with(vendor));
    let vname = lines.next().map(|l| l[vendor.len()..].trim().to_string()).unwrap_or_default();
    let tab = format!("\t{device}");
    let dname = lines
        .take_while(|l| l.starts_with('\t') || l.starts_with('#') || l.is_empty())
        .find(|l| l.starts_with(&tab))
        .map(|l| l[tab.len()..].trim().to_string())
        .unwrap_or_else(|| format!("device {device}"));
    (vname, dname)
}

fn memory() -> Vec<Item> {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0);
    let (total, avail) = (kb("MemTotal:"), kb("MemAvailable:"));
    let mut v = vec![Item {
        group: "hardware",
        icon: '\u{f2db}',
        label: "memory",
        value: format!("{:.1} of {:.0} GiB", (total - avail) / 1048576.0, total / 1048576.0),
        bar: Some((total - avail) / total.max(1.0)),
    }];
    let (st, sf) = (kb("SwapTotal:"), kb("SwapFree:"));
    if st > 0.0 {
        let zram = fs::read_to_string("/proc/swaps").is_ok_and(|s| s.contains("zram"));
        v.push(Item {
            group: "hardware",
            icon: '\u{f0c5}',
            label: "swap",
            value: format!("{:.1} of {:.0} GiB{}", (st - sf) / 1048576.0, st / 1048576.0, if zram { " (zram)" } else { "" }),
            bar: Some((st - sf) / st),
        });
    }
    v
}

/// Connected displays: the name in their EDID, and from KDE the mode, scale, HDR and which is first.
fn monitors() -> Vec<String> {
    let kde = kscreen();
    let mut v: Vec<(u32, String)> = fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let port = e.file_name().to_string_lossy().split_once('-')?.1.to_string();
            if fs::read_to_string(p.join("status")).ok()?.trim() != "connected" {
                return None;
            }
            let name = fs::read(p.join("edid")).ok().and_then(|e| edid_name(&e)).unwrap_or_else(|| port.clone());
            let Some(k) = kde.get(&port) else {
                let mode = fs::read_to_string(p.join("modes")).ok()?.lines().next()?.replace('x', " × ");
                return Some((99, format!("{name}, {mode}")));
            };
            let mut s = format!("{name}, {}", k.mode);
            if k.scale != "1" {
                s += &format!(", scale {}", k.scale);
            }
            if k.hdr {
                s += ", HDR";
            }
            if k.vrr {
                s += ", VRR";
            }
            if k.priority == 1 {
                s += ", main";
            }
            Some((k.priority, s))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, m)| m).collect()
}

struct Screen {
    mode: String,
    scale: String,
    hdr: bool,
    vrr: bool,
    priority: u32,
}

fn kscreen() -> HashMap<String, Screen> {
    if env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| !d.contains("KDE")) {
        return HashMap::new();
    }
    let text = out_timeout("kscreen-doctor", &["-o"], PROBE);
    let mut map = HashMap::new();
    let mut cur: Option<(String, Screen)> = None;
    for raw in text.lines() {
        let line = strip_ansi(raw);
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Output:") {
            if let Some((k, v)) = cur.take() {
                map.insert(k, v);
            }
            let port = rest.split_whitespace().nth(1).unwrap_or("").to_string();
            cur = Some((port, Screen { mode: String::new(), scale: "1".into(), hdr: false, vrr: false, priority: 99 }));
        } else if let Some((_, s)) = &mut cur {
            if let Some(m) = l.strip_prefix("Modes:") {
                if let Some(now) = m.split_whitespace().find(|t| t.contains('*')) {
                    let mode = now.split(':').nth(1).unwrap_or("").trim_end_matches(['*', '!']);
                    if let Some((res, hz)) = mode.split_once('@') {
                        let hz = hz.trim_end_matches(['*', '!']).parse::<f64>().map(|h| format!("{h:.0} Hz")).unwrap_or_default();
                        s.mode = format!("{} @ {hz}", res.replace('x', " × "));
                    }
                }
            } else if let Some(x) = l.strip_prefix("Scale:") {
                s.scale = x.trim().to_string();
            } else if let Some(x) = l.strip_prefix("priority ") {
                s.priority = x.trim().parse().unwrap_or(99);
            } else if l.starts_with("HDR:") {
                s.hdr = l.contains("enabled");
            } else if l.starts_with("Vrr:") {
                s.vrr = l.contains("Always") || l.contains("Automatic");
            }
        }
    }
    if let Some((k, v)) = cur {
        map.insert(k, v);
    }
    map
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in s.chars() {
        match c {
            '\x1b' => esc = true,
            c if esc && c.is_ascii_alphabetic() => esc = false,
            _ if esc => {}
            c => out.push(c),
        }
    }
    out
}

fn edid_name(e: &[u8]) -> Option<String> {
    for off in [54, 72, 90, 108] {
        let d = e.get(off..off + 18)?;
        if d[0..3] == [0, 0, 0] && d[3] == 0xfc {
            let name: String = d[5..].iter().take_while(|&&b| b != 0x0a).map(|&b| b as char).collect();
            return Some(name.trim().to_string()).filter(|n| !n.is_empty());
        }
    }
    None
}

/// Each real disk once, by the shortest place it's mounted.
fn disks() -> Vec<Item> {
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut seen = HashSet::new();
    let mut list: Vec<(&str, &str, &str)> = mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?, f.next()?, f.next()?))
        })
        .filter(|(dev, at, _)| dev.starts_with("/dev/") && !at.starts_with("/boot") && !at.starts_with("/efi"))
        .collect();
    list.sort_by_key(|(_, at, _)| at.len());
    list.into_iter()
        .filter(|(dev, ..)| seen.insert(*dev))
        .filter_map(|(_, at, fs_type)| {
            let c = CString::new(at).ok()?;
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 || st.f_blocks == 0 {
                return None;
            }
            let total = st.f_blocks as f64 * st.f_frsize as f64;
            let used = total - st.f_bavail as f64 * st.f_frsize as f64;
            let name = if at.starts_with("/run/media/") || at.starts_with("/media/") { at.rsplit('/').next().unwrap_or(at) } else { at };
            let fs_type = if fs_type == "fuseblk" { "ntfs" } else { fs_type };
            Some(Item {
                group: "storage",
                icon: '\u{f0a0}',
                label: "disk",
                value: format!("{name}  {} of {}, {fs_type}", gb(used), gb(total)),
                bar: Some(used / total),
            })
        })
        .collect()
}

fn gb(b: f64) -> String {
    let g = b / 1073741824.0;
    if g >= 1000.0 { format!("{:.1} TiB", g / 1024.0) } else { format!("{g:.0} GiB") }
}

/// IPv4 addresses on the network cards that are up, apart from loopback and virtual ones.
fn addresses() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            // loopback and virtual ones, on Linux and macOS
            if ["lo", "tun", "wg", "docker", "br-", "veth", "virbr", "utun", "awdl", "llw", "bridge", "anpi", "gif", "stf", "ap1"].iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            // a wired link's speed, as the card negotiated it
            let speed = fs::read_to_string(format!("/sys/class/net/{name}/speed")).ok().and_then(|s| s.trim().parse::<i64>().ok()).filter(|s| *s > 0);
            let speed = match speed {
                Some(m) if m >= 1000 => format!(", {} Gb/s", format!("{:.1}", m as f64 / 1000.0).trim_end_matches(".0")),
                Some(m) => format!(", {m} Mb/s"),
                None => String::new(),
            };
            out.push(format!("{ip} ({name}{speed})"));
        }
        libc::freeifaddrs(ifap);
    }
    out
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::new();
    }
    let name = String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(0)]).into_owned();
    name.strip_suffix(".local").map(String::from).unwrap_or(name)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{Item, duration, gb, item};
    use std::{env, ffi::CString, fs, process::Command};

    fn sysctl_bytes(name: &str) -> Option<Vec<u8>> {
        let c = CString::new(name).ok()?;
        let mut len = 0usize;
        unsafe {
            if libc::sysctlbyname(c.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) != 0 || len == 0 {
                return None;
            }
            let mut buf = vec![0u8; len];
            if libc::sysctlbyname(c.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) != 0 {
                return None;
            }
            buf.truncate(len);
            Some(buf)
        }
    }

    fn sysctl(name: &str) -> String {
        sysctl_bytes(name).map(|b| String::from_utf8_lossy(&b).trim_end_matches('\0').trim().to_string()).unwrap_or_default()
    }

    fn sysctl_num(name: &str) -> Option<u64> {
        let b = sysctl_bytes(name)?;
        Some(match b.len() {
            4 => u32::from_ne_bytes(b[..4].try_into().ok()?) as u64,
            8 => u64::from_ne_bytes(b[..8].try_into().ok()?),
            _ => return None,
        })
    }

    fn out(cmd: &str, args: &[&str]) -> String {
        Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    }

    pub fn all(full: bool) -> Vec<Item> {
        let mut v = vec![
            item("system", '\u{f179}', "os", format!("{} {} {}", out("sw_vers", &["-productName"]), out("sw_vers", &["-productVersion"]), env::consts::ARCH)),
            item("system", '\u{f2db}', "model", sysctl("hw.model")),
            item("system", '\u{f17c}', "kernel", format!("Darwin {}", sysctl("kern.osrelease"))),
            item("system", '\u{f017}', "uptime", uptime()),
            item("system", '\u{f187}', "packages", packages()),
            item("system", '\u{f108}', "desktop", "Aqua".into()),
            item("system", '\u{f489}', "shell", env::var("SHELL").unwrap_or_default().rsplit('/').next().unwrap_or("").to_string()),
            item("system", '\u{f120}', "terminal", env::var("TERM_PROGRAM").unwrap_or_else(|_| env::var("TERM").unwrap_or_default())),
            item("system", '\u{f1ab}', "language", env::var("LANG").unwrap_or_default()),
            item("hardware", '\u{f2db}', "cpu", cpu()),
            load(),
        ];
        if full {
            let (gpus, screens) = displays();
            v.extend(gpus.into_iter().map(|g| item("hardware", '\u{f26c}', "gpu", g)));
            v.extend(memory());
            v.extend(screens.into_iter().map(|m| item("display", '\u{f108}', "monitor", m)));
        } else {
            v.extend(memory());
        }
        v.extend(battery());
        v.extend(disks());
        v.extend(super::addresses().into_iter().map(|a| item("network", '\u{f0ac}', "local ip", a)));
        v.retain(|i| !i.value.is_empty());
        v
    }

    /// The load averages; macOS doesn't say how busy the CPU is without sampling it.
    fn load() -> Item {
        let mut avg = [0f64; 3];
        let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
        let value = if n == 3 { format!("{:.2} · {:.2} · {:.2}", avg[0], avg[1], avg[2]) } else { String::new() };
        Item { group: "hardware", icon: '\u{f4bc}', label: "load", value, bar: None }
    }

    /// The laptop's battery, from pmset: "-InternalBattery-0 (id=…)", a tab, "87%; discharging; 4:12 remaining".
    fn battery() -> Vec<Item> {
        let text = super::out_timeout("pmset", &["-g", "batt"], super::PROBE);
        let Some(line) = text.lines().find(|l| l.contains("InternalBattery")) else { return Vec::new() };
        let Some(rest) = line.split('\t').nth(1) else { return Vec::new() };
        let parts: Vec<&str> = rest.split(';').map(str::trim).collect();
        let pct = parts.first().and_then(|p| p.trim_end_matches('%').parse::<f64>().ok());
        let value = parts.get(1).map_or(String::new(), |s| s.to_string());
        vec![Item { group: "hardware", icon: '\u{f240}', label: "battery", value: if value.is_empty() { "battery".into() } else { value }, bar: pct.map(|p| p / 100.0) }]
    }

    fn uptime() -> String {
        // kern.boottime is a struct timeval; its seconds come first
        let Some(b) = sysctl_bytes("kern.boottime").filter(|b| b.len() >= 8) else { return String::new() };
        let boot = i64::from_ne_bytes(b[..8].try_into().unwrap());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        duration((now - boot).max(0) as u64)
    }

    fn packages() -> String {
        let count = |p: &str| fs::read_dir(p).map(|d| d.flatten().filter(|e| e.path().is_dir()).count()).unwrap_or(0);
        let prefix = if fs::metadata("/opt/homebrew").is_ok() { "/opt/homebrew" } else { "/usr/local" };
        let (brew, casks) = (count(&format!("{prefix}/Cellar")), count(&format!("{prefix}/Caskroom")));
        let mut parts = Vec::new();
        if brew > 0 {
            parts.push(format!("{brew} brew"));
        }
        if casks > 0 {
            parts.push(format!("{casks} casks"));
        }
        parts.join(", ")
    }

    fn cpu() -> String {
        let name = sysctl("machdep.cpu.brand_string").replace("(R)", "").replace("(TM)", "");
        // Apple silicon has performance and efficiency cores; Intel Macs don't say
        match (sysctl_num("hw.perflevel0.physicalcpu"), sysctl_num("hw.perflevel1.physicalcpu")) {
            (Some(p), Some(e)) => format!("{name}, {p} performance + {e} efficiency cores"),
            _ => format!("{name}, {} threads", sysctl_num("hw.logicalcpu").unwrap_or(0)),
        }
    }

    fn memory() -> Vec<Item> {
        let total = sysctl_num("hw.memsize").unwrap_or(0) as f64;
        let vm = out("vm_stat", &[]);
        let page = vm.split("page size of ").nth(1).and_then(|r| r.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(16384.0);
        let pages = |key: &str| vm.lines().find_map(|l| l.strip_prefix(key)?.trim().trim_end_matches('.').parse::<f64>().ok()).unwrap_or(0.0);
        // what Activity Monitor calls used: app memory, wired and compressed
        let used = (pages("Pages active:") + pages("Pages wired down:") + pages("Pages occupied by compressor:")) * page;
        let gib = 1073741824.0;
        let mut v = Vec::new();
        if total > 0.0 {
            v.push(Item { group: "hardware", icon: '\u{f2db}', label: "memory", value: format!("{:.1} of {:.0} GiB", used / gib, total / gib), bar: Some(used / total) });
        }
        // vm.swapusage: total, available, used, as u64s
        if let Some(b) = sysctl_bytes("vm.swapusage").filter(|b| b.len() >= 24) {
            let n = |i: usize| u64::from_ne_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()) as f64;
            let (st, su) = (n(0), n(2));
            if st > 0.0 {
                v.push(Item { group: "hardware", icon: '\u{f0c5}', label: "swap", value: format!("{:.1} of {:.0} GiB", su / gib, st / gib), bar: Some(su / st) });
            }
        }
        v
    }

    /// The graphics and the monitors, from system_profiler's JSON (read by hand: a handful of
    /// keys isn't worth a JSON library).
    fn displays() -> (Vec<String>, Vec<String>) {
        let json = out("system_profiler", &["SPDisplaysDataType", "-json"]);
        let values = |key: &str| -> Vec<(usize, String)> {
            let pat = format!("\"{key}\" : \"");
            json.match_indices(&pat).filter_map(|(i, _)| {
                let rest = &json[i + pat.len()..];
                Some((i, rest[..rest.find('"')?].to_string()))
            }).collect()
        };
        let cores = values("sppci_cores");
        let gpus = values("sppci_model")
            .into_iter()
            .map(|(i, m)| match cores.iter().find(|(j, _)| *j > i) {
                Some((_, c)) => format!("{m}, {c} cores"),
                None => m,
            })
            .collect();
        // each monitor is an object with a _name, then its resolution further on
        let names = values("_name");
        let screens = values("_spdisplays_resolution")
            .into_iter()
            .map(|(i, res)| {
                let name = names.iter().rev().find(|(j, _)| *j < i).map_or("", |(_, n)| n.as_str());
                let res = res.replace(" x ", "×").replace(".00Hz", " Hz");
                if name.is_empty() { res } else { format!("{name}  {res}") }
            })
            .collect();
        (gpus, screens)
    }

    /// The startup disk and anything under /Volumes, by the space their filesystem has.
    fn disks() -> Vec<Item> {
        let mut list: *mut libc::statfs = std::ptr::null_mut();
        let n = unsafe { libc::getmntinfo(&mut list, libc::MNT_NOWAIT) };
        if n <= 0 || list.is_null() {
            return Vec::new();
        }
        let mounts = unsafe { std::slice::from_raw_parts(list, n as usize) };
        let text = |c: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(c.as_ptr()) }.to_string_lossy().into_owned();
        let mut seen = std::collections::HashSet::new();
        mounts
            .iter()
            .filter_map(|m| {
                let (at, from, fs_type) = (text(&m.f_mntonname), text(&m.f_mntfromname), text(&m.f_fstypename));
                if !from.starts_with("/dev/") || !(at == "/" || at.starts_with("/Volumes/")) || !seen.insert(from) || m.f_blocks == 0 {
                    return None;
                }
                let total = m.f_blocks as f64 * m.f_bsize as f64;
                let used = total - m.f_bavail as f64 * m.f_bsize as f64;
                let name = at.strip_prefix("/Volumes/").unwrap_or(&at).to_string();
                Some(Item { group: "storage", icon: '\u{f0a0}', label: "disk", value: format!("{name}  {} of {}, {fs_type}", gb(used), gb(total)), bar: Some(used / total) })
            })
            .collect()
    }
}

/// The items as styled lines, grouped under small headings, with bars for how full things are.
/// `head` puts user@host and a rule on top.
pub fn lines(items: &[Item], head: bool) -> Vec<Line<'static>> {
    let label_w = items.iter().map(|i| i.label.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    if head {
        let user = env::var("USER").unwrap_or_default();
        let host = hostname();
        out.push(Line::from(vec![
            Span::styled(user.clone(), Style::new().fg(pal::TEXT).add_modifier(Modifier::BOLD)),
            Span::styled("@", Style::new().fg(pal::FAINT)),
            Span::styled(host.clone(), Style::new().fg(pal::DIR).add_modifier(Modifier::BOLD)),
        ]));
        out.push(Line::from(Span::styled("─".repeat(user.len() + host.len() + 1), Style::new().fg(pal::FAINT))));
    }
    let mut group = "";
    let mut last_label = "";
    for i in items {
        if i.group != group {
            if !out.is_empty() {
                out.push(Line::default());
            }
            out.push(Line::from(Span::styled(i.group, Style::new().fg(group_color(i.group)).add_modifier(Modifier::ITALIC))));
            group = i.group;
            last_label = "";
        }
        let (icon, label) = if i.label == last_label { (' ', "") } else { (i.icon, i.label) };
        last_label = i.label;
        let mut spans = vec![
            Span::styled(format!(" {icon}  "), Style::new().fg(group_color(i.group))),
            Span::styled(format!("{label:<label_w$}  "), Style::new().fg(pal::DIM)),
        ];
        if let Some(b) = i.bar {
            spans.extend(bar(b));
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(i.value.clone(), Style::new().fg(pal::TEXT)));
        out.push(Line::from(spans));
    }
    out
}

fn group_color(g: &str) -> Color {
    match g {
        "system" => pal::DIR,
        "hardware" => pal::AMBER,
        "display" => pal::LINK,
        "storage" => pal::LILAC,
        _ => pal::ROSE,
    }
}

/// A 12-cell bar, green when there's room, amber past 70%, red past 90%.
fn bar(f: f64) -> Vec<Span<'static>> {
    let f = f.clamp(0.0, 1.0);
    let full = (f * 12.0).round() as usize;
    let color = if f > 0.9 { pal::RED } else if f > 0.7 { pal::AMBER } else { pal::DIR };
    vec![
        Span::styled("━".repeat(full), Style::new().fg(color)),
        Span::styled("━".repeat(12 - full), Style::new().fg(Color::Rgb(0x33, 0x3b, 0x34))),
        Span::styled(format!(" {:>3.0}%", f * 100.0), Style::new().fg(color)),
    ]
}

/// Styled lines as terminal colour codes, for printing.
pub fn ansi(lines: &[Line]) -> String {
    let code = |c: Color| match c {
        Color::Rgb(r, g, b) => format!("38;2;{r};{g};{b}"),
        _ => "39".into(),
    };
    let mut out = String::new();
    for l in lines {
        out += "  ";
        for s in &l.spans {
            let mut sgr = vec![s.style.fg.map_or("39".into(), code)];
            if s.style.add_modifier.contains(Modifier::BOLD) {
                sgr.push("1".into());
            }
            if s.style.add_modifier.contains(Modifier::ITALIC) {
                sgr.push("3".into());
            }
            out += &format!("\x1b[{}m{}\x1b[0m", sgr.join(";"), s.content);
        }
        out += "\n";
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn cpu_names_lose_the_noise() {
        assert_eq!(super::cpu_name("AMD Ryzen 7 9700X 8-Core Processor"), "AMD Ryzen 7 9700X");
        assert_eq!(super::cpu_name("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz"), "Intel Core i7-8700K");
        assert_eq!(super::cpu_name("AMD Ryzen 9 7940HS w/ Radeon 780M Graphics"), "AMD Ryzen 9 7940HS w/ Radeon 780M Graphics");
    }
}
