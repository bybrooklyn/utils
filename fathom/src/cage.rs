//! Keeping a scan's memory small. The kernel remembers every file it's asked about, over 1 GB for a
//! million files, and a scan asks about each only once. So a big scan moves itself into a systemd
//! scope with a memory limit, where its own leftovers are dropped as it goes, and other programs'
//! caches are left alone.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

/// Scans of fewer files than this aren't worth it.
pub const MANY: u64 = 150_000;
/// What the kernel may remember for us, on top of what fathom itself uses.
const ROOM: u64 = 384 << 20;

static CAGE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// This process's own scope, made the first time it's asked for. None where that can't be done, or
/// where someone has put a limit on us already.
fn cage() -> Option<&'static Path> {
    CAGE.get_or_init(|| {
        let here = cgroup()?;
        let limited = |d: &Path| ["memory.high", "memory.max"].iter().any(|f| fs::read_to_string(d.join(f)).is_ok_and(|s| s.trim() != "max"));
        if here.ancestors().take_while(|d| *d != Path::new("/sys/fs/cgroup")).any(limited) {
            return None;
        }
        let pid = std::process::id().to_string();
        let name = format!("fathom-{pid}.scope");
        let mut c = Command::new("busctl");
        if unsafe { libc::getuid() } != 0 {
            c.arg("--user");
        }
        c.args(["--timeout=2", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager"]);
        c.args(["StartTransientUnit", "ssa(sv)a(sa(sv))", &name, "fail", "3", "PIDs", "au", "1", &pid]);
        c.args(["MemoryHigh", "t", &(used() + ROOM).to_string(), "MemorySwapMax", "t", "0", "0"]);
        let ok = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        // systemd answers before it has moved us
        (0..if ok { 40 } else { 0 }).find_map(|_| {
            thread::sleep(Duration::from_millis(5));
            cgroup().filter(|d| d.file_name().is_some_and(|n| n == name.as_str()))
        })
    })
    .as_deref()
}

fn cgroup() -> Option<PathBuf> {
    let s = fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = s.lines().find_map(|l| l.strip_prefix("0::/"))?;
    Some(Path::new("/sys/fs/cgroup").join(path))
}

/// The memory fathom itself is using.
fn used() -> u64 {
    let s = fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages = s.split(' ').nth(1).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64
}

/// Watches a scan until `done`, limiting it once `files` says it's a big one. The limit moves along
/// with fathom's own use, which would otherwise be slowed down by it.
pub fn watch(files: impl Fn() -> u64, done: &AtomicBool) {
    let mut limit = 0;
    while !done.load(Relaxed) {
        if files() > MANY {
            let Some(dir) = cage() else { return };
            let want = used() + ROOM;
            if want.abs_diff(limit) > 32 << 20 && fs::write(dir.join("memory.high"), want.to_string()).is_ok() {
                limit = want;
            }
        }
        thread::park_timeout(Duration::from_millis(50));
    }
    if limit > 0 && let Some(dir) = cage() {
        // give back what the kernel remembers for us, a little at a time so that quitting doesn't wait
        let kept = |k: &str| {
            let s = fs::read_to_string(dir.join("memory.stat")).unwrap_or_default();
            s.lines().find_map(|l| l.strip_prefix(k)?.trim().parse::<u64>().ok()).unwrap_or(0)
        };
        let _ = fs::write(dir.join("memory.high"), "max");
        for _ in 0..kept("slab_reclaimable ") >> 24 {
            if fs::write(dir.join("memory.reclaim"), "16M swappiness=0").is_err() {
                break;
            }
        }
    }
}
