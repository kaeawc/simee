//! Per-device and per-app CPU, memory and energy for the perf store (#666), written beside the
//! frame samples by the sampler `simee serve` runs under `SIMEE_PERF_SAMPLE` (off by default,
//! #1248; nothing here makes recording default-on).
//!
//! - **Devices** (`cpu.pct`, `mem.footprint`, `energy.w`): the host sampler's row for each running
//!   simulator and `emu` (`sim_host::usage`, the pass `devices_usage` reads), so the pass costs
//!   nothing more. A row that isn't a store device id (`<avd> #2`, `launchd_sim pid 7`) is skipped.
//! - **iOS apps**: the rows under each simulator's `apps`, from the same pass, under
//!   `app.<bundle id>.<metric>` ([`sim_core::app_usage::metric`]; `perf_series {app}` reads them).
//! - **Android apps**: a resident sampler per device (#678): one `adb shell` that stays open and
//!   runs the `/proc` pass every [`ANDROID_EVERY`] in the guest
//!   ([`sim_core::app_usage::stream_command`]), so a sample costs no adb session, no host process
//!   and no guest shell of its own. Each pass gives `cpu.pct` from the guest's CPU ticks over the
//!   time it spans and `mem.footprint` as the guest's resident memory (shared pages counted in
//!   each process that maps them: it is not PSS). Where it can't start (a host with only simee's
//!   own adb client) or until it restarts after ending ([`RESTART_AFTER`]), one adb call per pass
//!   (`sim_android::Adb::app_snapshot`) at most every [`ANDROID_EVERY`] stands in; a call that
//!   fails (the device is shutting down, adb is missing) skips the device until the next pass.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sim_core::app_usage::{self, AppSample, Passes, Snapshot, Tracker};
use sim_core::device::DeviceState;
use sim_core::perf::valid_device;
use sim_host::usage::{Kind, Report, Usage};
use sim_trace::frames::SeriesSink;

use crate::methods::Session;

/// How often a device's guest is asked for its apps: 0.2 Hz. The `/proc` pass is about 24 ms of
/// guest time over 365 processes on the resident session (33 ms as its own adb call), about 0.5%
/// of one guest core (smoke numbers, docs/research/android-app-usage.md).
pub(crate) const ANDROID_EVERY: Duration = Duration::from_secs(5);

/// How long after a device's resident sampler ends (or fails to start) before another starts.
pub(crate) const RESTART_AFTER: Duration = Duration::from_secs(30);

/// A device's resident sampler: `adb shell` running [`app_usage::stream_command`], and a thread
/// that keeps the last pass it printed. Dropping it stops the adb client, which ends the session
/// and so the guest's loop.
struct Stream {
    child: Child,
    /// Held open and never written: the guest's loop waits on it between passes and exits at its end.
    _input: Option<ChildStdin>,
    latest: Arc<Mutex<Option<Snapshot>>>,
    ended: Arc<AtomicBool>,
}

impl Stream {
    /// Starts `cmd` (its output is the stream) and the thread that reads it.
    fn start(mut cmd: Command) -> Result<Stream, String> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't start adb: {e}"))?;
        let out = child.stdout.take().ok_or("adb has no output to read")?;
        let (latest, ended) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let (keep, end) = (latest.clone(), ended.clone());
        let read = move || {
            let (mut passes, mut out, mut line) = (Passes::default(), BufReader::new(out), Vec::new());
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                if let Some(snapshot) = passes.line(&String::from_utf8_lossy(&line)) {
                    *keep.lock().unwrap_or_else(PoisonError::into_inner) = Some(snapshot);
                }
                line.clear();
            }
            end.store(true, Ordering::Release);
        };
        if let Err(e) = std::thread::Builder::new().name("simee-app-usage".into()).spawn(read) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("couldn't start the app usage reader: {e}"));
        }
        Ok(Stream { _input: child.stdin.take(), child, latest, ended })
    }

    /// The last pass not taken yet.
    fn take(&self) -> Option<Snapshot> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One Android device's sampler state.
struct Guest {
    tracker: Tracker,
    /// When the last one-shot call ran.
    polled: Option<Instant>,
    stream: Option<Stream>,
    /// When a stream that ended or failed to start may be started again.
    restart_at: Instant,
}

/// The samplers' state: each Android device's tracker and its resident sampler.
#[derive(Default)]
pub(crate) struct Sampler {
    android: HashMap<String, Guest>,
}

impl Sampler {
    /// One pass at `unix_ms` into `sink`; the number of series rows written.
    pub(crate) fn record(&mut self, s: &mut Session, unix_ms: u64, sink: &dyn SeriesSink) -> usize {
        write_host(&sim_host::global().usage(), unix_ms, sink) + self.record_android(s, unix_ms, Instant::now(), sink)
    }

    fn record_android(&mut self, s: &mut Session, unix_ms: u64, now: Instant, sink: &dyn SeriesSink) -> usize {
        let backend = s.android.backend().clone();
        let booted: Vec<String> =
            backend.devices().into_iter().filter(|d| d.state == DeviceState::Booted).map(|d| d.udid).filter(|u| valid_device(u)).collect();
        self.android.retain(|udid, _| booted.contains(udid));
        let mut written = 0;
        for udid in booted {
            let g = self.android.entry(udid.clone()).or_insert_with(|| Guest {
                tracker: Tracker::default(),
                polled: None,
                stream: None,
                restart_at: now,
            });
            if g.stream.as_ref().is_some_and(Stream::ended) {
                g.stream = None;
            }
            if g.stream.is_none() && now >= g.restart_at {
                g.restart_at = now + RESTART_AFTER;
                let adb = backend.device(&udid).and_then(|d| d.adb(&backend));
                g.stream = adb.ok().and_then(|adb| Stream::start(stream_command(&adb).ok()?).ok());
            }
            let snapshot = match &g.stream {
                Some(stream) => stream.take(),
                None if g.polled.is_some_and(|at| now.duration_since(at) < ANDROID_EVERY) => None,
                None => {
                    g.polled = Some(now);
                    backend.device(&udid).and_then(|d| d.adb(&backend)).and_then(|adb| adb.app_snapshot()).ok()
                }
            };
            if let Some(snapshot) = snapshot {
                written += write_apps(&udid, unix_ms, &g.tracker.update(&snapshot), sink);
            }
        }
        written
    }
}

/// The resident sampler's command for `adb`'s device: the adb binary's `shell`, which keeps the
/// session open for as long as it runs. A host with only simee's own adb client has none.
fn stream_command(adb: &sim_android::apps::Adb) -> Result<Command, String> {
    let mut cmd = Command::new(adb.binary()?);
    cmd.args(["-s", &adb.serial, "shell", &app_usage::stream_command(ANDROID_EVERY.as_secs() as u32)]);
    Ok(cmd)
}

fn write_apps(device: &str, unix_ms: u64, apps: &[AppSample], sink: &dyn SeriesSink) -> usize {
    let samples: Vec<(String, f64)> = apps.iter().flat_map(AppSample::samples).collect();
    if !samples.is_empty() {
        sink.append_named(device, unix_ms, &samples);
    }
    apps.len()
}

/// The device-level metrics of one host row: its CPU over the last interval, footprint and energy.
fn device_samples(u: &Usage) -> Vec<(&'static str, f64)> {
    let mut out = Vec::new();
    out.extend(u.cpu_pct.s1.map(|v| (app_usage::CPU, v)));
    out.push((app_usage::MEM, u.footprint_bytes as f64));
    out.extend(u.energy_w.and_then(|e| e.s1).map(|v| (app_usage::ENERGY, v)));
    out
}

/// An app row's samples under its store names.
fn app_row_samples(u: &Usage) -> Vec<(String, f64)> {
    device_samples(u).into_iter().map(|(m, v)| (app_usage::metric(&u.id, m), v)).collect()
}

/// A host report's rows: each running simulator and `emu`, and a simulator's apps. Returns the
/// devices written.
fn write_host(report: &Report, unix_ms: u64, sink: &dyn SeriesSink) -> usize {
    let mut written = 0;
    for d in report.devices.iter().filter(|d| matches!(d.kind, Some(Kind::Simulator | Kind::Emu)) && valid_device(&d.id)) {
        // The first pass has no interval to rate yet: its footprint is still a sample.
        sink.append(&d.id, unix_ms, &device_samples(d));
        let apps: Vec<(String, f64)> = d.apps.iter().flat_map(app_row_samples).collect();
        if !apps.is_empty() {
            sink.append_named(&d.id, unix_ms, &apps);
        }
        written += 1;
    }
    written
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use sim_host::usage::{AppGroup, Attribution, Counters, Group, Observation, Tracker as HostTracker};

    use super::*;

    type Rows = Mutex<Vec<(String, u64, Vec<(String, f64)>)>>;

    #[derive(Default)]
    struct Fake {
        fixed: Rows,
        named: Rows,
    }

    impl SeriesSink for Fake {
        fn append(&self, device: &str, ms: u64, samples: &[(&'static str, f64)]) {
            let v = samples.iter().map(|(m, v)| (m.to_string(), *v)).collect();
            self.fixed.lock().expect("lock").push((device.into(), ms, v));
        }

        fn append_named(&self, device: &str, ms: u64, samples: &[(String, f64)]) {
            self.named.lock().expect("lock").push((device.into(), ms, samples.to_vec()));
        }
    }

    const S1: u64 = 1_000_000_000;
    const UDID: &str = "8B529975-BB5F-4ED5-8309-0FF04764BAE6";

    fn counters(start: u64, cpu: u64, footprint: u64) -> Counters {
        Counters { start_ns: start, cpu_ns: cpu, footprint_bytes: footprint, energy_nj: Some(cpu / 2), ..Counters::default() }
    }

    fn report() -> Report {
        let group = |kind, id: &str, root, pids: Vec<i32>, apps| Group { kind, id: id.into(), root, pids, apps };
        let apps = vec![AppGroup { bundle_id: "Dev.Simee.Leaky".into(), root: 3, pids: vec![3] }];
        let devices = vec![
            group(Kind::Simulator, UDID, 1, vec![1, 2, 3], apps),
            group(Kind::Emu, "Pixel_9", 10, vec![10], vec![]),
            group(Kind::Emulator, "stock", 20, vec![20], vec![]),
            group(Kind::Simulator, "launchd_sim pid 30", 30, vec![30], vec![]),
        ];
        let at = |t: u64, cpu: u64, foot: u64| Observation {
            at_ns: t * S1,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: [
                (1, counters(1, cpu, 1 << 20)),
                (2, counters(2, 0, 1 << 20)),
                (3, counters(3, cpu / 2, foot)),
                (10, counters(10, cpu, 5 << 20)),
                (20, counters(20, cpu, 5 << 20)),
                (30, counters(30, 0, 1 << 20)),
            ]
            .into_iter()
            .collect(),
            host_ticks: None,
        };
        let mut t = HostTracker::new(8);
        t.update(at(10, 0, 13 << 20));
        t.update(at(11, S1, 18 << 20));
        t.report()
    }

    #[test]
    fn a_host_pass_writes_each_simulator_and_emu_and_the_apps_under_a_simulator() {
        let sink = Fake::default();
        assert_eq!(write_host(&report(), 5_000, &sink), 2, "the stock emulator and an unnamed launchd_sim are not store devices");
        let fixed = sink.fixed.lock().expect("lock");
        let sim = fixed.iter().find(|r| r.0 == UDID).expect("simulator");
        let get = |rows: &[(String, f64)], m: &str| rows.iter().find(|r| r.0 == m).map(|r| r.1);
        assert_eq!(get(&sim.2, "cpu.pct"), Some(150.0), "pid 1 a core, the app half of one");
        assert_eq!(get(&sim.2, "mem.footprint"), Some(f64::from(1 << 20) * 2.0 + f64::from(18 << 20)));
        assert_eq!(get(&sim.2, "energy.w"), Some(0.75));
        assert!(fixed.iter().any(|r| r.0 == "Pixel_9") && fixed.len() == 2, "{fixed:?}");
        let named = sink.named.lock().expect("lock");
        assert_eq!(named.len(), 1, "only the simulator has apps");
        assert_eq!(named[0].0, UDID);
        let rows = &named[0].2;
        assert_eq!(get(rows, "app.dev.simee.leaky.cpu.pct"), Some(50.0));
        assert_eq!(get(rows, "app.dev.simee.leaky.mem.footprint"), Some(f64::from(18 << 20)));
        assert_eq!(get(rows, "app.dev.simee.leaky.energy.w"), Some(0.25));
    }

    const PASS: &str = include_str!("../../sim-core/testdata/app-usage-android-api36.txt");

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    fn test_adb() -> sim_android::apps::Adb {
        sim_android::apps::Adb {
            adb: PathBuf::new(),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::from_secs(1),
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        }
    }

    fn until_ended(s: &Stream) {
        let start = Instant::now();
        while !s.ended() {
            assert!(start.elapsed() < Duration::from_secs(10), "the stream never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_keeps_the_last_pass_and_says_when_it_ended() {
        let dir = std::env::temp_dir().join(format!("simee-app-series-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tmp");
        let (one, two) = (dir.join("one"), dir.join("two"));
        std::fs::write(&one, format!("{PASS}@end\n")).expect("one");
        std::fs::write(&two, format!("{}@end\nhalf a pass\n", PASS.replace("12345.67", "12350.67"))).expect("two");
        let s = Stream::start(sh(&format!("cat '{}' '{}'", one.display(), two.display()))).expect("start");
        until_ended(&s);
        let last = s.take().expect("a pass");
        assert_eq!(last.uptime_s, 12350.67, "the newest whole pass, not the unfinished one");
        assert!(s.take().is_none(), "a pass is taken once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_holds_its_input_open_until_it_is_dropped() {
        let s = Stream::start(sh("read -r line; echo \"input ended: $line\"")).expect("start");
        std::thread::sleep(Duration::from_millis(200));
        assert!(!s.ended(), "the child still waits on its input");
        let pid = s.child.id();
        drop(s);
        let alive = Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().expect("kill -0");
        assert!(!alive.success(), "dropping the stream stops and reaps its process");
    }

    #[test]
    fn a_stream_that_cannot_start_says_so() {
        let err = Stream::start(Command::new("/nonexistent/adb")).err().expect("no adb");
        assert!(err.contains("couldn't start adb"), "{err}");
    }

    #[test]
    fn the_stream_command_is_the_adb_binarys_shell_and_needs_one() {
        let adb = sim_android::apps::Adb { adb: "/sdk/platform-tools/adb".into(), ..test_adb() };
        let cmd = stream_command(&adb).expect("command");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(cmd.get_program(), "/sdk/platform-tools/adb");
        assert_eq!(args[..3], ["-s", "emulator-5554", "shell"]);
        assert!(args[3].contains("read -r -t 5 _"), "{}", args[3]);
        let native_only = sim_android::apps::Adb { adb: PathBuf::new(), ..test_adb() };
        assert!(stream_command(&native_only).is_err(), "simee's own client alone has no resident shell");
    }

    /// A booted AVD whose adb is the shared fake: the sampler reads its apps from one resident
    /// `adb shell`, run once however many passes it takes, and no one-shot call.
    #[cfg(unix)]
    #[test]
    fn a_booted_avd_is_sampled_through_one_resident_adb_shell() {
        use std::io::Write;
        let root = sim_core::scratch::Scratch::short("sa-app-series");
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let adb = sim_android::testing::fake_adb(&android);
        let _emulator = sim_android::testing::fake_emulator(&android, "phone");
        let mut s = Session::with_android(android);
        let (mut sampler, sink) = (Sampler::default(), Fake::default());
        let start = Instant::now();
        let mut written = 0;
        for _ in 0..3 {
            loop {
                let n = sampler.record_android(&mut s, 1, Instant::now(), &sink);
                if n > 0 {
                    written += n;
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10), "no pass arrived: {:?}", adb.calls());
                std::thread::sleep(Duration::from_millis(10));
            }
            // The guest's loop waits on its input: the next pass comes when the fake reads a line.
            let g = sampler.android.values().next().expect("the phone's sampler");
            writeln!(g.stream.as_ref().expect("the resident sampler")._input.as_ref().expect("its input"), "next").expect("next pass");
        }
        assert_eq!(written, 3, "one row a pass");
        let named = sink.named.lock().expect("lock");
        let mem = named.iter().flat_map(|r| &r.2).find(|(m, _)| m == "app.com.example.app.mem.footprint");
        assert_eq!(mem.map(|m| m.1), Some(30000.0 * 4096.0), "{named:?}");
        let calls = adb.calls();
        assert_eq!(calls.iter().filter(|c| c.contains("while :; do ps -A")).count(), 1, "one resident shell: {calls:?}");
        assert!(!calls.iter().any(|c| c.contains("shell ps -A -o PID,PPID,NAME; echo @stat")), "no one-shot call: {calls:?}");
    }

    #[test]
    fn android_apps_write_nothing_for_an_empty_guest() {
        let sink = Fake::default();
        assert_eq!(write_apps("pixel", 1, &[], &sink), 0);
        assert!(sink.named.lock().expect("lock").is_empty());
        let one = AppSample { app: "com.example.app".into(), pids: 1, cpu_pct: None, mem_bytes: 4096 };
        assert_eq!(write_apps("pixel", 1, &[one], &sink), 1);
        assert_eq!(sink.named.lock().expect("lock")[0].2, [("app.com.example.app.mem.footprint".to_owned(), 4096.0)]);
    }
}
