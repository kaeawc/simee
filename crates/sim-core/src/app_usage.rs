//! Per-app CPU and memory (#666): what an app uses on a device, as the samplers read it.
//!
//! - iOS: an app is a direct child of the device's `launchd_sim`, started under the launchd label
//!   `UIKitApplication:<bundle id>[<n>]…`, which it carries as `XPC_SERVICE_NAME` in its
//!   environment ([`app_of_procargs`]). The host's one libproc pass attributes its CPU, footprint
//!   and energy (`sim_host::usage`); nothing here reads a process.
//! - Android: one adb call prints the guest's `ps` (to tell app processes, the children of
//!   zygote, from native ones) and each process's `/proc/<pid>/stat` and `statm` ([`COMMAND`]).
//!   [`parse_snapshot`] reads it and [`Tracker`] turns two snapshots into an app's CPU over the
//!   time between them and its resident memory. The shell user can read both files.
//!   [`stream_command`] is the resident form (#678): one guest shell that runs the same pass every
//!   few seconds on one adb session, each pass ended by [`PASS_END`], which [`Passes`] splits.
//!
//! The store (#664) has no app dimension: an app's series is the metric
//! `app.<bundle or package>.<metric>` ([`metric`]), which `perf_series {app}` reads.

use std::collections::HashMap;

use crate::perf::codec::MAX_METRIC;

/// The metrics an app has, under [`metric`]'s names.
pub const CPU: &str = "cpu.pct";
pub const MEM: &str = "mem.footprint";
pub const ENERGY: &str = "energy.w";

/// The launchd label prefix of an iOS app's job.
const APP_LABEL: &str = "UIKitApplication:";

/// The bundle id in a launchd label (`UIKitApplication:dev.simee.leaky[21cb][rb-legacy]`).
pub fn bundle_of_label(label: &str) -> Option<&str> {
    let rest = label.strip_prefix(APP_LABEL)?;
    let id = rest.split('[').next().filter(|id| !id.is_empty())?;
    Some(id)
}

/// The value of environment variable `key` in a `KERN_PROCARGS2` record: `argc` (native `i32`),
/// the executable path, NUL padding, `argc` arguments, then the `KEY=value` strings.
pub fn env_from_procargs(b: &[u8], key: &str) -> Option<String> {
    let argc = i32::from_ne_bytes(b.get(..4)?.try_into().ok()?).max(0) as usize;
    let rest = &b[4..];
    let mut i = rest.iter().position(|&c| c == 0)?;
    while rest.get(i) == Some(&0) {
        i += 1;
    }
    let mut strings = rest[i..].split(|&c| c == 0);
    for _ in 0..argc {
        strings.next()?;
    }
    let prefix = format!("{key}=");
    strings.take_while(|s| !s.is_empty()).find_map(|s| String::from_utf8_lossy(s).strip_prefix(&prefix).map(str::to_owned))
}

/// The bundle id of the app a process is, from its `KERN_PROCARGS2` record's `XPC_SERVICE_NAME`.
pub fn app_of_procargs(b: &[u8]) -> Option<String> {
    bundle_of_label(&env_from_procargs(b, "XPC_SERVICE_NAME")?).map(str::to_owned)
}

/// The store metric of `metric` (one of [`CPU`], [`MEM`], [`ENERGY`]) for `app`: `app.<id>.<metric>`
/// with the id lowercased and every character a metric name can't hold made `_`. A name past the
/// store's limit keeps the id's start and ends it with a hash of the whole id, so two long ids
/// don't meet.
pub fn metric(app: &str, metric: &str) -> String {
    let slug: String =
        app.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') { c.to_ascii_lowercase() } else { '_' }).collect();
    let name = format!("app.{slug}.{metric}");
    if name.len() <= MAX_METRIC {
        return name;
    }
    let hash = app.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    let keep = MAX_METRIC - "app.".len() - ".".len() - 8 - 1 - metric.len();
    format!("app.{}_{hash:08x}.{metric}", &slug[..keep])
}

/// An app's usage over one interval.
#[derive(Clone, Debug, PartialEq)]
pub struct AppSample {
    /// The bundle id or package.
    pub app: String,
    /// Processes counted.
    pub pids: usize,
    /// Percent of one core; `None` until a second snapshot.
    pub cpu_pct: Option<f64>,
    /// iOS: physical footprint. Android: resident memory (statm), which counts shared pages in
    /// every process that maps them.
    pub mem_bytes: u64,
}

impl AppSample {
    /// The store's samples for this app.
    pub fn samples(&self) -> Vec<(String, f64)> {
        let mut out = vec![(metric(&self.app, MEM), self.mem_bytes as f64)];
        out.extend(self.cpu_pct.map(|c| (metric(&self.app, CPU), c)));
        out
    }
}

/// The guest command whose output [`parse_snapshot`] reads: `ps` for the process table, a mark,
/// `/proc/uptime`, then one `stat|statm` line per process (`read` is a shell builtin: no process
/// per file).
pub const COMMAND: &str = "ps -A -o PID,PPID,NAME; echo @stat; read -r u _ < /proc/uptime; echo $u; for d in /proc/[0-9]*; do read -r s < $d/stat && read -r m < $d/statm && echo \"$s|$m\"; done 2>/dev/null";

/// The line that ends each pass of [`stream_command`].
pub const PASS_END: &str = "@end";

/// The resident form of [`COMMAND`] (#678): one guest shell that runs the pass, prints
/// [`PASS_END`], and waits `every_s` seconds with the shell's own `read -t` on its input (no
/// `sleep` process per pass), so a stream of samples costs one adb session instead of one per
/// sample. The host holds that input open and never writes to it: when the host closes it or the
/// session ends, `read` sees the end of input and the loop exits, so no pass outlives its reader.
pub fn stream_command(every_s: u32) -> String {
    format!("while :; do {COMMAND}; echo {PASS_END}; read -r -t {} _; [ $? -gt 128 ] || exit 0; done", every_s.max(1))
}

/// Splits [`stream_command`]'s output into snapshots, a line at a time. A pass that grows past
/// [`Passes::MAX`] (a stream that lost its marks) is dropped, not kept in memory.
#[derive(Debug, Default)]
pub struct Passes {
    buf: String,
    overflow: bool,
}

impl Passes {
    /// The most one pass may hold: about 100 bytes a process, so 20,000 processes.
    pub const MAX: usize = 2 << 20;

    /// Adds one line of output; the snapshot of the pass it ends, if it ends one that parses.
    pub fn line(&mut self, line: &str) -> Option<Snapshot> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line == PASS_END {
            let whole = !std::mem::take(&mut self.overflow);
            let pass = std::mem::take(&mut self.buf);
            return whole.then(|| parse_snapshot(&pass)).flatten();
        }
        if self.overflow || self.buf.len() + line.len() + 1 > Self::MAX {
            self.overflow = true;
            self.buf.clear();
            return None;
        }
        self.buf.push_str(line);
        self.buf.push('\n');
        None
    }
}

/// One guest process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestProc {
    pub pid: i32,
    /// Start time in clock ticks since boot (identifies a process with its pid).
    pub start_ticks: u64,
    /// User plus system CPU time, in clock ticks.
    pub cpu_ticks: u64,
    pub rss_bytes: u64,
    /// The app's package for an app process (a child of zygote), else `None`.
    pub package: Option<String>,
}

/// The guest's processes at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub uptime_s: f64,
    pub procs: Vec<GuestProc>,
}

/// Linux's `USER_HZ` as Android's kernels have it.
const TICKS_PER_S: f64 = 100.0;
const PAGE: u64 = 4096;

/// `(pid, cpu ticks, start ticks)` from a `/proc/<pid>/stat` line (the command name between
/// parentheses can hold spaces and parentheses, so fields count from the last one).
pub fn parse_stat(line: &str) -> Option<(i32, u64, u64)> {
    let (head, tail) = line.rsplit_once(')')?;
    let pid = head.split_once(" (")?.0.trim().parse().ok()?;
    let f: Vec<&str> = tail.split_whitespace().collect();
    let num = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some((pid, num(11)? + num(12)?, num(19)?))
}

/// The resident pages of a `/proc/<pid>/statm` line, in bytes.
pub fn parse_statm(line: &str) -> Option<u64> {
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * PAGE)
}

/// Reads [`COMMAND`]'s output; `None` when it has no `@stat` section.
pub fn parse_snapshot(out: &str) -> Option<Snapshot> {
    let (ps, proc) = out.split_once("@stat")?;
    let mut rows: HashMap<i32, (i32, &str)> = HashMap::new();
    for l in ps.lines() {
        let mut w = l.split_whitespace();
        if let (Some(Ok(pid)), Some(Ok(ppid)), Some(name)) = (w.next().map(str::parse), w.next().map(str::parse), w.next()) {
            rows.insert(pid, (ppid, name));
        }
    }
    let zygotes: Vec<i32> = rows.iter().filter(|(_, (_, n))| matches!(*n, "zygote" | "zygote64")).map(|(p, _)| *p).collect();
    let mut lines = proc.lines().map(str::trim).filter(|l| !l.is_empty());
    let uptime_s = lines.next()?.parse().ok()?;
    let mut procs = Vec::new();
    for l in lines {
        let Some((stat, statm)) = l.rsplit_once('|') else { continue };
        let (Some((pid, cpu_ticks, start_ticks)), Some(rss_bytes)) = (parse_stat(stat), parse_statm(statm)) else { continue };
        let package = rows
            .get(&pid)
            .filter(|(ppid, name)| zygotes.contains(ppid) && *name != "system_server")
            .map(|(_, name)| name.split(':').next().unwrap_or(name).to_owned());
        procs.push(GuestProc { pid, start_ticks, cpu_ticks, rss_bytes, package });
    }
    Some(Snapshot { uptime_s, procs })
}

/// Turns the guest's snapshots into per-app samples: CPU is the ticks an app's processes used
/// since the last snapshot over the uptime between them. A process first seen that began before
/// the last snapshot is a baseline (its earlier CPU isn't this interval's); one that began since
/// counts whole; one that exited takes its last interval with it.
/// Each process's CPU ticks, by pid and start time.
type Ticks = HashMap<(i32, u64), u64>;

#[derive(Debug, Default)]
pub struct Tracker {
    prev: Option<(f64, Ticks)>,
}

impl Tracker {
    /// Adds a snapshot; the apps' samples, by package.
    pub fn update(&mut self, s: &Snapshot) -> Vec<AppSample> {
        let prev = self.prev.take();
        let dt = prev.as_ref().map(|(t, _)| s.uptime_s - t).filter(|d| *d > 0.0);
        let mut apps: HashMap<&str, AppSample> = HashMap::new();
        for p in &s.procs {
            let Some(pkg) = p.package.as_deref() else { continue };
            let a = apps.entry(pkg).or_insert_with(|| AppSample { app: pkg.to_owned(), pids: 0, cpu_pct: dt.map(|_| 0.0), mem_bytes: 0 });
            a.pids += 1;
            a.mem_bytes += p.rss_bytes;
            if let (Some(dt), Some((t, before))) = (dt, prev.as_ref()) {
                let used = match before.get(&(p.pid, p.start_ticks)) {
                    Some(b) => p.cpu_ticks.saturating_sub(*b),
                    None if p.start_ticks as f64 / TICKS_PER_S >= *t => p.cpu_ticks,
                    None => 0,
                };
                if let Some(c) = a.cpu_pct.as_mut() {
                    *c += used as f64 / TICKS_PER_S / dt * 100.0;
                }
            }
        }
        self.prev = Some((s.uptime_s, s.procs.iter().map(|p| ((p.pid, p.start_ticks), p.cpu_ticks)).collect()));
        let mut out: Vec<AppSample> = apps.into_values().collect();
        out.sort_by(|a, b| a.app.cmp(&b.app));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANDROID: &str = include_str!("../testdata/app-usage-android-api36.txt");
    const SPRINGBOARD: &[u8] = include_bytes!("../../sim-debug/fixtures/ios27.2-springboard-injected.procargs");

    fn procargs(argv: &[&str], env: &[&str]) -> Vec<u8> {
        let mut b = (argv.len() as i32).to_ne_bytes().to_vec();
        b.extend(b"/x/Leaky.app/Leaky\0\0\0");
        for s in argv.iter().chain(env) {
            b.extend(s.as_bytes());
            b.push(0);
        }
        b
    }

    #[test]
    fn a_label_names_its_bundle_id() {
        assert_eq!(bundle_of_label("UIKitApplication:dev.simee.leaky[21cb][rb-legacy]"), Some("dev.simee.leaky"));
        assert_eq!(bundle_of_label("UIKitApplication:dev.simee.leaky"), Some("dev.simee.leaky"));
        assert_eq!(bundle_of_label("com.apple.SpringBoard"), None);
        assert_eq!(bundle_of_label("UIKitApplication:[1]"), None);
    }

    #[test]
    fn the_app_is_read_from_the_environment_after_argv() {
        let app = procargs(&["Leaky"], &["HOME=/h", "XPC_SERVICE_NAME=UIKitApplication:dev.simee.leaky[21cb]", ""]);
        assert_eq!(app_of_procargs(&app).as_deref(), Some("dev.simee.leaky"));
        // A service's label and an environment with no label are no app.
        let svc = procargs(&["x"], &["XPC_SERVICE_NAME=com.apple.backboardd"]);
        assert_eq!(app_of_procargs(&svc), None);
        assert_eq!(app_of_procargs(&procargs(&["x"], &["HOME=/h"])), None);
        // An argument that looks like the variable is not the environment.
        assert_eq!(app_of_procargs(&procargs(&["XPC_SERVICE_NAME=UIKitApplication:a.b[1]"], &["HOME=/h"])), None);
        assert_eq!(app_of_procargs(&[1, 2]), None);
    }

    #[test]
    fn a_real_procargs_record_gives_its_environment() {
        assert_eq!(env_from_procargs(SPRINGBOARD, "SIMULATOR_UDID").as_deref(), Some("A571E3CD-6603-4F49-AB0E-E28B08738B4A"));
        assert_eq!(app_of_procargs(SPRINGBOARD), None);
    }

    #[test]
    fn metric_names_are_store_names_and_stay_apart() {
        assert_eq!(metric("dev.simee.Leaky-App", CPU), "app.dev.simee.leaky_app.cpu.pct");
        let long = "com.example.a.very.long.bundle.identifier.that.goes.on.and.on.forever";
        let (a, b) = (metric(long, MEM), metric(&format!("{long}2"), MEM));
        assert!(a.len() <= MAX_METRIC && b.len() <= MAX_METRIC && a != b, "{a} {b}");
        assert!(crate::perf::valid_metric(&a) && a.ends_with(".mem.footprint"), "{a}");
        assert!(crate::perf::valid_metric(&metric("Ünï-Çode", ENERGY)));
    }

    #[test]
    fn stat_fields_count_from_the_last_parenthesis() {
        let line = "77 (a (b) c) S 1 1 1 0 -1 0 0 0 0 0 11 22 0 0 20 0 1 0 333 9 9";
        assert_eq!(parse_stat(line), Some((77, 33, 333)));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_statm("900000 30000 1 1 0 100 0"), Some(30000 * 4096));
        assert_eq!(parse_statm("1"), None);
    }

    #[test]
    fn a_snapshot_names_the_apps_by_package_and_leaves_native_processes_out() {
        let s = parse_snapshot(ANDROID).expect("snapshot");
        assert_eq!(s.uptime_s, 12345.67);
        assert_eq!(s.procs.len(), 7);
        let pkgs: Vec<(i32, Option<&str>)> = s.procs.iter().map(|p| (p.pid, p.package.as_deref())).collect();
        assert_eq!(
            pkgs,
            [
                (1, None),
                (310, None),
                (612, None),
                (4321, Some("com.example.leakapp")),
                (4377, Some("com.example.leakapp")),
                (4500, Some("com.google.android.gms.persistent")),
                (520, None)
            ]
        );
        assert_eq!(s.procs[3].cpu_ticks, 1200);
        assert_eq!(parse_snapshot("no marker"), None);
    }

    #[test]
    fn cpu_is_the_ticks_used_over_the_uptime_between_snapshots() {
        let mut t = Tracker::default();
        let first = parse_snapshot(ANDROID).expect("snapshot");
        let a = t.update(&first);
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].app.as_str(), a[0].pids, a[0].cpu_pct, a[0].mem_bytes), ("com.example.leakapp", 2, None, (30000 + 9000) * 4096));
        assert_eq!(a[0].samples().len(), 1, "no CPU before the second snapshot");
        // Five seconds later the app used 50 ticks in its main process and a new process began.
        let mut next = first.clone();
        next.uptime_s += 5.0;
        next.procs[3].cpu_ticks += 50;
        next.procs[3].rss_bytes += 1 << 20;
        next.procs.push(GuestProc {
            pid: 9000,
            start_ticks: 1_234_600,
            cpu_ticks: 25,
            rss_bytes: 4096,
            package: Some("com.example.leakapp".into()),
        });
        let b = t.update(&next);
        let leak = &b[0];
        // 75 ticks = 0.75 s over 5 s.
        assert!((leak.cpu_pct.expect("cpu") - 15.0).abs() < 1e-9, "{leak:?}");
        assert_eq!((leak.pids, leak.mem_bytes), (3, (30000 + 9000) * 4096 + (1 << 20) + 4096));
        let names: Vec<String> = leak.samples().into_iter().map(|(m, _)| m).collect();
        assert_eq!(names, ["app.com.example.leakapp.mem.footprint", "app.com.example.leakapp.cpu.pct"]);
        // gms's process is untouched: no CPU, and a process older than the last snapshot that is new
        // to the tracker would have been a baseline, not a burst.
        assert_eq!(b[1].cpu_pct, Some(0.0));
    }

    #[test]
    fn a_stream_is_split_into_one_snapshot_per_pass() {
        let mut passes = Passes::default();
        let mut got = Vec::new();
        let two = format!("{ANDROID}{PASS_END}\r\n{}{PASS_END}\n", ANDROID.replace("12345.67", "12350.67"));
        for l in two.lines() {
            got.extend(passes.line(l));
        }
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].uptime_s, got[1].uptime_s), (12345.67, 12350.67));
        assert_eq!(got[1].procs, parse_snapshot(ANDROID).expect("snapshot").procs);
        // A pass with no `@stat` (the guest's shell failed) gives nothing and the next one parses.
        assert_eq!(passes.line("sh: ps: not found"), None);
        assert_eq!(passes.line(PASS_END), None);
        let last: Vec<Snapshot> = ANDROID.lines().chain([PASS_END]).filter_map(|l| passes.line(l)).collect();
        assert_eq!(last.len(), 1);
    }

    #[test]
    fn a_pass_past_the_cap_is_dropped_and_the_next_one_parses() {
        let mut passes = Passes::default();
        let line = "x".repeat(4096);
        for _ in 0..=Passes::MAX / 4096 {
            assert_eq!(passes.line(&line), None);
        }
        assert!(passes.buf.is_empty(), "nothing past the cap is kept");
        assert_eq!(ANDROID.lines().filter_map(|l| passes.line(l)).count(), 0, "still the overflowing pass");
        assert_eq!(passes.line(PASS_END), None, "the overflowing pass is dropped whole");
        assert_eq!(ANDROID.lines().chain([PASS_END]).filter_map(|l| passes.line(l)).count(), 1);
    }

    #[test]
    fn the_stream_command_runs_the_one_shot_pass_and_waits_on_its_input() {
        let c = stream_command(5);
        assert!(c.contains(COMMAND) && c.contains("echo @end") && c.contains("read -r -t 5 _"), "{c}");
        assert!(stream_command(0).contains("-t 1 "), "never a busy loop");
    }

    #[test]
    fn a_pid_reused_by_a_new_process_does_not_subtract_the_old_ones_ticks() {
        let mut t = Tracker::default();
        let mut s = parse_snapshot(ANDROID).expect("snapshot");
        t.update(&s);
        s.uptime_s += 1.0;
        let p = s.procs.iter_mut().find(|p| p.pid == 4500).expect("gms");
        p.start_ticks = 1_234_700;
        p.cpu_ticks = 10;
        let out = t.update(&s);
        let gms = out.iter().find(|a| a.app.contains("gms")).expect("gms");
        assert!((gms.cpu_pct.expect("cpu") - 10.0).abs() < 1e-9, "{gms:?}");
    }
}
