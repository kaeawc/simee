//! One take: a live subscription to the device's shared encoder, muxed into `video/` segments
//! by [`Segmenter`], with its manifest kept current and its events written beside them.
//!
//! The worker thread owns the subscription and the segmenter; everything else (the registry, a
//! `record_status` or `record_mark` from another thread) reaches the take through its [`Progress`]
//! and its events sink, both behind locks held for a moment.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sim_core::clock::{CLOCK_SKEW_GUEST, ClockMap, GuestClock, MonotonicPair, SNAPSHOT_EVERY_NS, Snapshot};
use sim_encode::hub::{RecvError, Subscription};
use sim_encode::stream::AccessUnit;
use sim_recording::recording::events::Event;
use sim_recording::recording::feed::gap_warning;
use sim_recording::recording::track::{DiskSink, TrackSink, append_row};
use sim_recording::recording::{Audio, EventsTrack, NetworkTrack, PerfTrack, RecordingStore, State, Transcode, Video, VideoState};

use super::audio::{AudioSource, AudioTap};
use super::logs::{self, LogSource, Tap};
use super::segments::Segmenter;
use crate::transcode::Preset;

/// How long the worker waits for a unit before looking at its stop flag and its clocks.
const POLL: Duration = Duration::from_millis(50);

/// What the take has done, for `record_status`; the worker writes it.
#[derive(Default)]
pub(super) struct Progress {
    pub width: u32,
    pub height: u32,
    /// Units taken, keyframes among them, and re-encodes of a still screen among them.
    pub units: u64,
    pub keyframes: u64,
    pub heartbeats: u64,
    pub segments: u32,
    /// Bytes of video written.
    pub bytes: u64,
    /// The newest sample's time and the end of the last sealed segment.
    pub t_ns: u64,
    pub end_ns: u64,
    /// Units the shared encoder dropped from this take's queue.
    pub dropped: u64,
    /// Flows meant for this take that never reached it.
    pub flows_dropped: u64,
    pub markers: u64,
    pub warnings: Vec<String>,
    /// Why the take ended early, when it did.
    pub error: Option<String>,
    pub ended: bool,
}

/// What a take is made from; the registry fills it in.
pub(super) struct Setup {
    pub id: String,
    pub device: String,
    pub name: String,
    pub dir: PathBuf,
    pub token: String,
    pub lease: Option<Duration>,
    pub lease_until: Option<Instant>,
    pub keep: bool,
    pub origin_mono_ns: u64,
    pub clock: ClockMap,
    pub mono: fn() -> u64,
    pub wall: fn() -> u64,
    pub store: RecordingStore,
    pub shared_encoder: bool,
    pub fps: u32,
    pub max_size_in_force: Option<u32>,
    pub max_size_requested: u32,
    pub events: DiskSink,
    pub live: Option<std::fs::File>,
    pub preset: Preset,
    /// Whether to start the transcode worker when the take ends (off in tests).
    pub transcode_worker: bool,
}

pub(super) struct Take {
    pub id: String,
    pub device: String,
    pub name: String,
    pub dir: PathBuf,
    pub lease: Option<Duration>,
    pub keep: bool,
    pub origin_mono_ns: u64,
    pub shared_encoder: bool,
    pub fps: u32,
    pub max_size: Option<u32>,
    max_size_requested: u32,
    preset: Preset,
    transcode_worker: bool,
    token: String,
    lease_until: Mutex<Option<Instant>>,
    mono: fn() -> u64,
    wall: fn() -> u64,
    store: RecordingStore,
    clock: Mutex<ClockMap>,
    stop: AtomicBool,
    /// Tests: the next tick fails as a full disk would.
    #[cfg(test)]
    pub fail_tick: AtomicBool,
    /// Tests: the final segment fails to seal.
    #[cfg(test)]
    pub fail_seal: AtomicBool,
    /// The lock that says a process is writing this recording: held while the take runs, and released
    /// by the kernel if the process dies, which is how another one tells a crash from a live owner.
    live: Mutex<Option<std::fs::File>>,
    progress: Mutex<Progress>,
    events: Mutex<DiskSink>,
    /// `network/flows.jsonl`, opened by the first flow fed.
    network: Mutex<Option<(DiskSink, bool)>>,
    /// `perf/samples.jsonl` (#1045), opened by the first sample fed, with the metrics seen.
    perf: Mutex<Option<(DiskSink, Vec<String>)>>,
    /// The log tap's sources (#1042), each with its `logs/<source>.jsonl`.
    logs: Mutex<Vec<(Tap, DiskSink)>>,
    /// The device's audio (#1057), read into `audio/`.
    audio: Mutex<Option<AudioTap>>,
    /// What maps an Android guest's monotonic stamps: the adb pair read at start (#1043).
    guest: Mutex<GuestClock>,
    /// Set under the track locks when [`Take::finish`] closes the files: a line fed after it is dropped.
    finished: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// The name of the lock file a take holds in its directory.
pub(super) const LIVE_LOCK: &str = "live.lock";

/// Takes the lock that marks `dir` as being written by this process.
pub(super) fn hold_live(dir: &Path) -> std::io::Result<std::fs::File> {
    let file = sim_core::perf::private_file().write(true).create(true).truncate(false).open(dir.join(LIVE_LOCK))?;
    file.lock()?;
    Ok(file)
}

/// Whether some process holds `dir`'s live lock (or the lock can't be read: then assume so).
pub(super) fn has_live_owner(dir: &Path) -> bool {
    let Ok(file) = sim_core::perf::private_file().write(true).create(true).truncate(false).open(dir.join(LIVE_LOCK)) else {
        return true;
    };
    if file.try_lock().is_ok() {
        // Not a plain drop: a forked copy of the descriptor would keep the lock held (#3260).
        let _ = file.unlock();
        return false;
    }
    true
}

/// `head` (an open object whose last key is its last field) followed by `body`'s fields.
pub(super) fn splice(head: &str, body: &serde_json::Value) -> Result<String, String> {
    let rest = serde_json::to_string(body).map_err(|e| e.to_string())?;
    // `t` must be the line's first key: the track's index reads it without parsing the rest.
    Ok(match rest.strip_prefix('{').filter(|r| r.len() > 1) {
        Some(fields) => format!("{head},{fields}"),
        None => format!("{head}}}"),
    })
}

impl Take {
    pub fn new(setup: Setup) -> Take {
        Take {
            id: setup.id,
            device: setup.device,
            name: setup.name,
            dir: setup.dir,
            lease: setup.lease,
            keep: setup.keep,
            origin_mono_ns: setup.origin_mono_ns,
            shared_encoder: setup.shared_encoder,
            fps: setup.fps,
            max_size: setup.max_size_in_force,
            max_size_requested: setup.max_size_requested,
            preset: setup.preset,
            transcode_worker: setup.transcode_worker,
            token: setup.token,
            lease_until: Mutex::new(setup.lease_until),
            mono: setup.mono,
            wall: setup.wall,
            store: setup.store,
            clock: Mutex::new(setup.clock),
            stop: AtomicBool::new(false),
            #[cfg(test)]
            fail_tick: AtomicBool::new(false),
            #[cfg(test)]
            fail_seal: AtomicBool::new(false),
            live: Mutex::new(setup.live),
            progress: Mutex::default(),
            events: Mutex::new(setup.events),
            network: Mutex::default(),
            perf: Mutex::default(),
            logs: Mutex::default(),
            audio: Mutex::default(),
            guest: Mutex::default(),
            finished: AtomicBool::new(false),
            worker: Mutex::default(),
        }
    }

    pub fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn events(&self) -> MutexGuard<'_, DiskSink> {
        self.events.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Writes the events buffered now, which the take's worker does once a recording second.
    #[cfg(all(test, unix))]
    pub fn flush_events(&self) {
        sim_recording::recording::track::TrackSink::flush(&mut *self.events());
    }

    /// The recording clock now: nanoseconds from the take's origin.
    pub fn now_ns(&self) -> u64 {
        (self.mono)().saturating_sub(self.origin_mono_ns)
    }

    pub fn adopt(&self, handle: JoinHandle<()>) {
        *self.worker.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
    }

    pub fn lease_until(&self) -> Option<Instant> {
        *self.lease_until.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_lease_until(&self, at: Option<Instant>) {
        *self.lease_until.lock().unwrap_or_else(|p| p.into_inner()) = at;
    }

    /// The token `record_start` answers with, once.
    pub fn lease_token(&self) -> &str {
        &self.token
    }

    /// Whether `token` is the one `record_start` answered with.
    pub fn token_matches(&self, token: &str) -> bool {
        sim_core::token::same_token(&self.token, token)
    }

    /// Counts `n` flows lost on the way here; the warning (`gap:network`) says how many so far.
    pub fn lose_flows(&self, n: u64) {
        let mut p = self.progress();
        p.flows_dropped += n;
        let warning = format!("{} ({} flows lost)", gap_warning("network"), p.flows_dropped);
        p.warnings.retain(|w| !w.starts_with(&gap_warning("network")));
        p.warnings.push(warning);
    }

    pub fn warn(&self, warning: String) {
        let mut p = self.progress();
        if !p.warnings.contains(&warning) {
            p.warnings.push(warning);
        }
    }

    /// Asks the worker to finish; [`Take::join`] waits for it.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn join(&self) {
        let handle = self.worker.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    /// Appends a marker to `events.jsonl` at the recording clock's now; its time.
    pub fn mark(&self, label: &str, src: &str) -> Result<u64, String> {
        let t = self.now_ns();
        let event = Event {
            t: i64::try_from(t).unwrap_or(i64::MAX),
            d_ns: None,
            track: "marker".into(),
            kind: "marker".into(),
            src: src.into(),
            args: serde_json::json!({"label": label}),
            ok: None,
        };
        let count = {
            let mut sink = self.events();
            append_row(&mut *sink, &event).map_err(|e| e.to_string())?;
            sink.mark(event.t);
            sink.flush();
            if let Some(e) = sink.error() {
                return Err(format!("events.jsonl: {e}"));
            }
            sink.lines()
        };
        self.progress().markers += 1;
        self.update(|m| {
            m.markers += 1;
            m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count });
        })?;
        Ok(t)
    }

    /// Appends a line a process fed (`record_feed`) to `track` at the recording's time for
    /// `mono_ns`: `{"t": …}` first, then `body`'s fields.
    pub fn feed(&self, track: &str, mono_ns: u64, body: &serde_json::Value) -> Result<(), String> {
        match track {
            "events" => {}
            "network" => return self.feed_flow(mono_ns, body),
            "perf" => return self.feed_perf(mono_ns, body),
            _ => return Err(format!("track `{track}` isn't fed to recordings: `events`, `network` and `perf` are")),
        }
        let t = i64::try_from(mono_ns.saturating_sub(self.origin_mono_ns)).unwrap_or(i64::MAX);
        let line = splice(&format!("{{\"t\":{t}"), body)?;
        let mut sink = self.events();
        if self.finished.load(Ordering::SeqCst) {
            return Ok(());
        }
        sink.append(t, line.as_bytes());
        match sink.error() {
            Some(e) => Err(format!("events.jsonl: {e}")),
            None => Ok(()),
        }
    }

    /// Appends one perf sample (`{"m", "v"}`) to `perf/samples.jsonl` at the recording's time for
    /// `mono_ns`; one from before the recording began isn't the recording's. The manifest names the
    /// track when it appears and each metric when it first does.
    fn feed_perf(&self, mono_ns: u64, body: &serde_json::Value) -> Result<(), String> {
        let Some(t) = mono_ns.checked_sub(self.origin_mono_ns) else { return Ok(()) };
        let t = i64::try_from(t).unwrap_or(i64::MAX);
        let metric = body.get("m").and_then(|m| m.as_str()).ok_or("a perf sample has an `m` (its metric)")?.to_owned();
        let line = splice(&format!("{{\"t\":{t}"), body)?;
        let mut guard = self.perf.lock().unwrap_or_else(|p| p.into_inner());
        if self.finished.load(Ordering::SeqCst) {
            return Ok(());
        }
        if guard.is_none() {
            let sink = DiskSink::open(&self.dir.join(super::perf_window::FILE)).map_err(|e| format!("perf/samples.jsonl: {e}"))?;
            *guard = Some((sink, Vec::new()));
        }
        let (sink, seen) = guard.as_mut().ok_or("no perf sink")?;
        sink.append(t, line.as_bytes());
        if let Some(e) = sink.error() {
            return Err(format!("perf/samples.jsonl: {e}"));
        }
        if !seen.contains(&metric) {
            seen.push(metric);
            let metrics = seen.clone();
            // The guard stays through the manifest write: `finish` can't close the track between them.
            self.update(|m| m.tracks.perf = Some(PerfTrack { file: super::perf_window::FILE.into(), metrics }))?;
        }
        Ok(())
    }

    /// Appends a completed flow to `network/flows.jsonl`: it started at `mono_ns` and ran for
    /// `body`'s `dur_ns`. A flow that began before the recording is clipped to `t` 0 and marked
    /// `clipped`; one that ended before it isn't the recording's. `inspected` in the body says
    /// whether the proxy decrypted it (it sets the track's `kind`); neither is written.
    fn feed_flow(&self, mono_ns: u64, body: &serde_json::Value) -> Result<(), String> {
        let mut fields = body.as_object().cloned().ok_or("a flow is a JSON object")?;
        let dur = fields.remove("dur_ns").and_then(|d| d.as_u64()).unwrap_or(0);
        let inspected = fields.remove("inspected").and_then(|d| d.as_bool()).unwrap_or(false);
        let signed = |ns: u64| i128::from(ns) - i128::from(self.origin_mono_ns);
        let (start, end) = (signed(mono_ns), signed(mono_ns.saturating_add(dur)));
        if end < 0 {
            return Ok(());
        }
        let clip = |n: i128| i64::try_from(n.max(0)).unwrap_or(i64::MAX);
        if start < 0 {
            fields.insert("clipped".into(), true.into());
        }
        let (t, end) = (clip(start), clip(end));
        let line = splice(&format!("{{\"t\":{t},\"end\":{end}"), &serde_json::Value::Object(fields))?;
        let mut guard = self.network.lock().unwrap_or_else(|p| p.into_inner());
        // The recording is complete: no file is reopened and no manifest rewritten.
        if self.finished.load(Ordering::SeqCst) {
            return Ok(());
        }
        let new = guard.is_none();
        if new {
            let sink = DiskSink::open(&self.dir.join("network/flows.jsonl")).map_err(|e| format!("network/flows.jsonl: {e}"))?;
            *guard = Some((sink, false));
        }
        let (sink, seen_inspected) = guard.as_mut().ok_or("no network sink")?;
        sink.append(t, line.as_bytes());
        if let Some(e) = sink.error() {
            return Err(format!("network/flows.jsonl: {e}"));
        }
        // The manifest is rewritten when the track appears and when it first holds a decrypted flow.
        let changed = new || (inspected && !*seen_inspected);
        *seen_inspected |= inspected;
        // The guard stays through the manifest write: `finish` can't close the track between them.
        if changed {
            let kind = if inspected { "inspect" } else { "proxy" };
            self.update(|m| {
                let track =
                    m.tracks.network.get_or_insert_with(|| NetworkTrack { file: "network/flows.jsonl".into(), ..NetworkTrack::default() });
                if inspected || track.kind.is_none() {
                    track.kind = Some(kind.into());
                }
            })?;
        }
        Ok(())
    }

    /// Fills the gaps of `perf/samples.jsonl` from the perf store over the recording's wall-clock
    /// span ending at `unix_ns`: the track's manifest entry, when there is one.
    fn close_perf(&self, map: &ClockMap, unix_ns: u64) -> Option<PerfTrack> {
        let from = map.snapshots.first()?.unix_ns / 1_000_000;
        let window = (i64::try_from(from).ok()?, i64::try_from(unix_ns / 1_000_000 + 1).ok()?);
        let store = sim_core::perf::store::Store::new(self.store.root().parent()?);
        match super::perf_window::close(&self.dir, &self.device, &store, map, self.origin_mono_ns, window) {
            Ok(track) => track,
            Err(e) => {
                self.warn(format!("error: {e}"));
                None
            }
        }
    }

    /// Starts reading the device's log sources into `logs/<source>.jsonl`; the manifest names each
    /// track now, and its count when the take ends. A source that can't be read is a warning.
    pub fn start_logs(&self, sources: Vec<LogSource>) {
        let mut taps = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        for source in sources {
            let name = source.name.clone();
            let opened = DiskSink::open(&self.dir.join(logs::file(&name))).map_err(|e| format!("{}: {e}", logs::file(&name)));
            match opened.and_then(|sink| Tap::start(source, self.mono).map(|tap| (tap, sink))) {
                Ok((tap, sink)) => {
                    let track = tap.track(0);
                    taps.push((tap, sink));
                    if let Err(e) = self.update(|m| {
                        m.tracks.logs.retain(|l| l.source != track.source);
                        m.tracks.logs.push(track);
                    }) {
                        self.warn(format!("error: {e}"));
                    }
                }
                Err(e) => self.warn(format!("error: logs: {e}")),
            }
        }
    }

    /// Takes the guest clock pair read at start (#1043): log lines stamped on the guest's
    /// monotonic clock map through it from the first drain, and the manifest's `clock.guest`
    /// carries it. `None` is a device with no guest clock; a pair that couldn't be read is a
    /// warning, and guest-stamped lines are then written on arrival (`clock_unmapped:*`).
    pub fn start_guest(&self, pair: Result<Option<MonotonicPair>, String>) {
        let pair = match pair {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(e) => return self.warn(format!("error: guest clock: {e}")),
        };
        let guest = {
            let mut g = self.guest.lock().unwrap_or_else(|p| p.into_inner());
            g.monotonic_pair = Some(pair);
            *g
        };
        if let Err(e) = self.update(|m| m.clock.guest = Some(guest)) {
            self.warn(format!("error: {e}"));
        }
    }

    /// Whether the take has a guest pair from its start (and so wants one at its stop).
    pub fn has_guest_pair(&self) -> bool {
        self.guest.lock().unwrap_or_else(|p| p.into_inner()).monotonic_pair.is_some()
    }

    /// Takes the pair read again at `record_stop`: the manifest keeps it as `clock.guest.stop_pair`,
    /// and when the two disagree by more than 1 ms per minute (over at least a minute, beyond
    /// their brackets; `GuestClock::drift`) the take warns `clock_skew:guest`. Lines already
    /// written keep the start pair's mapping. It runs after the take finished (the stop doesn't
    /// wait on adb), so what it says goes into the finished manifest as well as the take's status.
    pub fn stop_guest(&self, pair: Result<Option<MonotonicPair>, String>) {
        let note = |warning: String| {
            self.warn(warning.clone());
            if let Err(e) = self.update(|m| {
                if !m.warnings.contains(&warning) {
                    m.warnings.push(warning);
                }
            }) {
                self.warn(format!("error: {e}"));
            }
        };
        let stop = match pair {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(e) => return note(format!("error: guest clock at stop: {e}")),
        };
        let guest = {
            let mut g = self.guest.lock().unwrap_or_else(|p| p.into_inner());
            g.stop_pair = Some(stop);
            *g
        };
        if let Err(e) = self.update(|m| m.clock.guest = Some(guest)) {
            self.warn(format!("error: {e}"));
        }
        if guest.monotonic_pair.and_then(|start| GuestClock::drift(&start, &stop)).is_some_and(|d| d.skewed) {
            note(CLOCK_SKEW_GUEST.to_owned());
        }
    }

    /// Starts reading the device's audio into `audio/`. The manifest names the track (PCM at the
    /// tap's rate) when the first buffer has made the directory, and the take's end closes it.
    pub fn start_audio(&self, source: AudioSource) {
        let (store, device, id) = (self.store.clone(), self.device.clone(), self.id.clone());
        let first = move |rate: u32| {
            let _ = store.update(&device, &id, |m| m.audio = Some(pcm_track(rate)));
        };
        match AudioTap::start(source, self.dir.clone(), self.origin_mono_ns, first) {
            Ok(tap) => *self.audio.lock().unwrap_or_else(|p| p.into_inner()) = Some(tap),
            Err(e) => self.warn(format!("error: audio: {e}")),
        }
    }

    /// Writes the log lines staged since the last drain, and the warnings they raised.
    fn drain_logs(&self) {
        let map = self.clock.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let guest = *self.guest.lock().unwrap_or_else(|p| p.into_inner());
        let mut taps = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        for (tap, sink) in taps.iter_mut() {
            let drained = tap.drain(sink, self.origin_mono_ns, &map, &guest);
            for w in drained.warnings {
                self.warn(w);
            }
            if let Some(e) = sink.error() {
                self.warn(format!("error: {}: {e}", logs::file(&tap.name)));
            }
        }
    }

    fn update(&self, change: impl FnOnce(&mut sim_recording::recording::Manifest)) -> Result<(), String> {
        self.store.update(&self.device, &self.id, change).map_err(|e| format!("manifest: {e}"))
    }

    /// The worker: takes units until stopped, the encoder ends or a write fails, then finishes
    /// the files. `ready` hears of the first init segment, or why there will be none.
    pub fn run(self: Arc<Take>, sub: Subscription, ready: SyncSender<Result<(), String>>) {
        let mut ready = Some(ready);
        let outcome = self.pump(&sub, &mut ready);
        if let Err(e) = &outcome {
            self.warn(format!("error: {e}"));
            self.progress().error = Some(e.clone());
        }
        if let Some(ready) = ready.take() {
            let why = outcome.err().unwrap_or_else(|| "the take ended before the encoder's first frame".into());
            let _ = ready.send(Err(why));
        }
        drop(sub);
        // The lock goes before `ended` says so: whoever sees the take over finds no holder.
        *self.live.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.progress().ended = true;
        // After the live lock: the worker skips a recording someone is still writing.
        // A short-lived process (the foreground CLI) can't finish a job: it hands it to a detached worker.
        if self.transcode_worker && self.preset != Preset::Off && crate::holds_across_calls() {
            crate::transcode::kick(self.store.root().to_owned());
        }
    }

    fn pump(&self, sub: &Subscription, ready: &mut Option<SyncSender<Result<(), String>>>) -> Result<(), String> {
        let mut segmenter: Option<Segmenter> = None;
        let mut timeline: Option<(Duration, u64)> = None;
        let mut last_tick = Instant::now();
        let mut result = Ok(());
        loop {
            let stopping = self.stop.load(Ordering::SeqCst);
            match sub.recv_timeout(if stopping { Duration::ZERO } else { POLL }) {
                Ok(unit) => {
                    if let Err(e) = self.unit(unit, &mut segmenter, &mut timeline, ready) {
                        result = Err(e);
                        break;
                    }
                }
                Err(RecvError::Timeout) if stopping => break,
                Err(RecvError::Timeout) => {}
                Err(RecvError::Ended(why)) => {
                    self.warn(format!("encoder_ended: {why}"));
                    break;
                }
            }
            // A test that injects a tick failure doesn't wait out the second.
            #[cfg(test)]
            let injected = self.fail_tick.load(Ordering::SeqCst);
            #[cfg(not(test))]
            let injected = false;
            if injected || last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                self.progress().dropped = sub.dropped();
                if let Err(e) = self.tick() {
                    // The files can't be written (a full disk): finish what is on hand rather than leave a
                    // take that is `recording` for good.
                    result = Err(e);
                    break;
                }
            }
        }
        if let Err(e) = &result {
            self.warn(format!("error: {e}"));
            self.progress().error = Some(e.clone());
        }
        self.progress().dropped = sub.dropped();
        let finished = self.finish(segmenter);
        result.and(finished)
    }

    fn unit(
        &self,
        unit: Arc<AccessUnit>,
        segmenter: &mut Option<Segmenter>,
        timeline: &mut Option<(Duration, u64)>,
        ready: &mut Option<SyncSender<Result<(), String>>>,
    ) -> Result<(), String> {
        let t_ns = match timeline {
            Some((pts0, t0)) => *t0 + u64::try_from(unit.pts.saturating_sub(*pts0).as_nanos()).unwrap_or(u64::MAX),
            None => {
                if !unit.keyframe {
                    return Ok(());
                }
                // It was captured `encode_time` before it reached us.
                let t = self.now_ns().saturating_sub(u64::try_from(unit.encode_time.as_nanos()).unwrap_or(0));
                *timeline = Some((unit.pts, t));
                t
            }
        };
        if segmenter.is_none() {
            let (seg, (width, height)) = Segmenter::create(&self.dir, &unit)?;
            *segmenter = Some(seg);
            self.first_frame(width, height, t_ns)?;
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
        }
        {
            let mut p = self.progress();
            p.units += 1;
            p.keyframes += u64::from(unit.keyframe);
            p.heartbeats += u64::from(unit.heartbeat);
            p.t_ns = t_ns;
        }
        let sealed = segmenter.as_mut().map(|s| s.push(unit, t_ns)).transpose()?.unwrap_or_default();
        if let (false, Some(seg)) = (sealed.is_empty(), segmenter.as_ref()) {
            self.sealed(seg)?;
        }
        Ok(())
    }

    /// The init segment is down: the manifest's `video` becomes real.
    fn first_frame(&self, width: u32, height: u32, t_ns: u64) -> Result<(), String> {
        {
            let mut p = self.progress();
            p.width = width;
            p.height = height;
        }
        let (fps, requested) = (self.fps, self.max_size_requested);
        let shared = self.shared_encoder;
        let preset = self.preset;
        self.update(|m| {
            m.transcode_off = preset == Preset::Off;
            m.video = Some(Video {
                state: VideoState::Segments,
                codec: "h264".into(),
                file: None,
                width,
                height,
                max_size: width.max(height),
                max_size_requested: requested,
                offset_ns: t_ns,
                tfdt_base_ns: 0,
                fps_max: fps,
                keyframe_interval_ms: 1000,
                bitrate_min_bps: None,
                bytes: 0,
                shared_encoder: shared,
                transcode: Some(Transcode { preset: preset.as_str().into(), ..Transcode::default() }),
                extra: Default::default(),
            });
            m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count: 0 });
        })
    }

    fn sealed(&self, segmenter: &Segmenter) -> Result<(), String> {
        let (bytes, end) = (segmenter.bytes, segmenter.end_ns);
        {
            let mut p = self.progress();
            p.segments = segmenter.sealed;
            p.bytes = bytes;
            p.end_ns = end;
        }
        self.update(|m| {
            m.span.t1_ns = end;
            if let Some(v) = m.video.as_mut() {
                v.bytes = bytes;
            }
        })
    }

    /// Once a second: flushes a quiet events track and keeps the clock's snapshots.
    fn tick(&self) -> Result<(), String> {
        #[cfg(test)]
        if self.fail_tick.load(Ordering::SeqCst) {
            return Err("manifest: injected write failure".into());
        }
        let now = i64::try_from(self.now_ns()).unwrap_or(i64::MAX);
        self.events().tick(now);
        if let Some((sink, _)) = self.network.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            sink.tick(now);
        }
        self.drain_logs();
        for (_, sink) in self.logs.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            sink.tick(now);
        }
        let (mono, unix) = ((self.mono)(), (self.wall)());
        let changed = {
            let mut map = self.clock.lock().unwrap_or_else(|p| p.into_inner());
            if map.observe(unix, mono).is_some() {
                true
            } else if map.due(mono, SNAPSHOT_EVERY_NS) {
                map.add_snapshot(Snapshot { mono_ns: mono, unix_ns: unix });
                true
            } else {
                false
            }
        };
        if changed {
            let snapshots = self.clock.lock().unwrap_or_else(|p| p.into_inner()).snapshots.clone();
            self.update(|m| m.clock.snapshots = snapshots)?;
        }
        Ok(())
    }

    /// Seals the open segment, closes the events and completes the manifest.
    fn finish(&self, segmenter: Option<Segmenter>) -> Result<(), String> {
        let _ = self.update(|m| m.state = State::Finalizing);
        let mut result = Ok(());
        let mut tail = None;
        if let Some(mut seg) = segmenter {
            let end = seg.last_t_ns().map_or(seg.end_ns, |t| seg.final_end(t));
            #[cfg(test)]
            let sealed = if self.fail_seal.load(Ordering::SeqCst) { Err("injected seal failure".to_owned()) } else { seg.seal(end) };
            #[cfg(not(test))]
            let sealed = seg.seal(end);
            match sealed {
                Ok(lines) if !lines.is_empty() => {
                    result = self.sealed(&seg);
                    tail = Some(seg.end_ns);
                }
                Ok(_) => {}
                Err(e) => result = Err(e),
            }
        }
        // A final segment that didn't land (a full disk) ends the take `partial`, saying why.
        if let Err(e) = &result {
            self.warn(format!("error: {e}"));
            self.progress().error.get_or_insert_with(|| e.clone());
        }
        let count = {
            let mut sink = self.events();
            self.finished.store(true, Ordering::SeqCst);
            sink.flush();
            sink.lines()
        };
        let flows = {
            let mut guard = self.network.lock().unwrap_or_else(|p| p.into_inner());
            guard.as_mut().map(|(sink, _)| {
                sink.flush();
                (sink.lines(), sink.error().map(|e| e.to_string()))
            })
        };
        if let Some(why) = flows.as_ref().and_then(|f| f.1.clone()) {
            self.warn(format!("error: network/flows.jsonl: {why}"));
        }
        // The sources end first, so the lines they printed last are in the files.
        for (tap, _) in self.logs.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            tap.stop(logs::STOP_WAIT);
        }
        self.drain_logs();
        let log_tracks: Vec<_> = {
            let mut taps = self.logs.lock().unwrap_or_else(|p| p.into_inner());
            taps.iter_mut()
                .map(|(tap, sink)| {
                    sink.flush();
                    tap.track(sink.lines())
                })
                .collect()
        };
        let audio = self.audio.lock().unwrap_or_else(|p| p.into_inner()).take().map(|tap| tap.finish());
        if let Some(e) = audio.as_ref().and_then(|a| a.error.clone()) {
            self.warn(format!("error: audio: {e}"));
        }
        // The sink is closed before the window is read back and filled.
        let closing = self.perf.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some((mut sink, _)) = closing {
            sink.flush();
        }
        let (mono, unix) = ((self.mono)(), (self.wall)());
        let (snapshots, perf) = {
            let mut map = self.clock.lock().unwrap_or_else(|p| p.into_inner());
            map.add_snapshot(Snapshot { mono_ns: mono, unix_ns: unix });
            (map.snapshots.clone(), self.close_perf(&map, unix))
        };
        let (warnings, bytes, markers, flows_dropped) = {
            let p = self.progress();
            (p.warnings.clone(), p.bytes, p.markers, p.flows_dropped)
        };
        let failed = self.progress().error.is_some();
        let done = self.update(|m| {
            m.state = if failed { State::Partial } else { State::Complete };
            if let Some(end) = tail {
                m.span.t1_ns = m.span.t1_ns.max(end);
            }
            // Stopped before its first keyframe: no sealed segment moved the span, so it ends where the clock stopped.
            if m.span.t1_ns == 0 {
                m.span.t1_ns = mono.saturating_sub(m.clock.origin_mono_ns);
            }
            if let Some(v) = m.video.as_mut() {
                v.bytes = bytes;
            }
            m.markers = m.markers.max(markers);
            m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count });
            if let (Some((lines, _)), Some(track)) = (flows, m.tracks.network.as_mut()) {
                track.count = lines;
            }
            if flows_dropped > 0 {
                let track =
                    m.tracks.network.get_or_insert_with(|| NetworkTrack { file: "network/flows.jsonl".into(), ..NetworkTrack::default() });
                track.dropped = flows_dropped;
            }
            for track in log_tracks {
                m.tracks.logs.retain(|l| l.source != track.source);
                m.tracks.logs.push(track);
            }
            m.clock.snapshots = snapshots;
            if let Some((rate, _)) = audio.as_ref().and_then(|a| a.track) {
                m.audio = Some(pcm_track(rate));
            }
            if let Some(track) = perf {
                m.tracks.perf = Some(track);
            }
            for w in warnings {
                if !m.warnings.contains(&w) {
                    m.warnings.push(w);
                }
            }
        });
        result.and(done)
    }
}

/// A live audio track: PCM segments at `rate` in `audio/`.
fn pcm_track(rate: u32) -> Audio {
    Audio { state: VideoState::Segments, codec: "pcm".into(), sample_rate: Some(rate), ..Audio::default() }
}
