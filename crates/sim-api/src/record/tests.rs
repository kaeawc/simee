//! The record methods on fake media (everywhere) and, in a Linux build with `openh264`, on
//! the real encoder and the synthetic device display of `simee-whep-tests`.

#![allow(clippy::unwrap_used)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sim_core::device::DeviceState;
use sim_encode::stream::{AccessUnit, Controls, Encoder, Flow, Source};
use sim_encode::{EncoderConfig, pacing::Pacing};
use sim_recording::recording::{Manifest, State, VideoState};

use super::*;
use crate::stream::Target;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub(super) struct FakeClock(Mutex<Instant>);

impl FakeClock {
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

/// A fresh directory that goes away with the test.
struct Temp(sim_core::scratch::Scratch);

impl Temp {
    fn new() -> Temp {
        Temp(sim_core::scratch::Scratch::new("simee-record"))
    }
}

/// A baseline SPS for a 96x160 picture, then a PPS.
const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
}

fn idr(tag: u8) -> Vec<u8> {
    annexb(&[&SPS, &PPS, &[0x65, 0x88, tag, 0, 7]])
}

fn delta(tag: u8) -> Vec<u8> {
    annexb(&[&[0x41, 0x9a, tag, 0x80]])
}

/// A frame every 8 ms in real time.
struct TickSource {
    next: Instant,
    newest: Option<u64>,
}

impl Source for TickSource {
    type Picture = u64;

    fn wait(&mut self, deadline: Instant) -> sim_encode::Result<Option<Instant>> {
        let at = self.next.min(deadline);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        if self.next > deadline {
            return Ok(None);
        }
        self.newest = Some(self.newest.map_or(0, |n| n + 1));
        self.next += ms(8);
        Ok(Some(at))
    }

    fn picture(&mut self) -> sim_encode::Result<Option<&u64>> {
        Ok(self.newest.as_ref())
    }
}

/// A frame every 8 ms on a clock of its own: `wait` moves that clock to the frame instead of
/// sleeping to it, so the stamps the loop gives the frames don't depend on how loaded the host is.
/// After `left` frames it reports none and idles (the clock unmoved) until stopped.
struct VirtualSource {
    now: Rc<Cell<Instant>>,
    next: Instant,
    left: u64,
    newest: Option<u64>,
    exhausted: Arc<AtomicBool>,
    /// Units the loop has handed the take, and units the take has read: the producer waits while
    /// more than [`LEAD`] are between the two, so a slow take never overflows its queue and
    /// loses (the hub drops, then skips to the next IDR) part of the scripted frames.
    pushed: Arc<AtomicU64>,
    consumed: Arc<AtomicU64>,
}

/// How many units the scripted producer may run ahead of the take, well under its queue.
const LEAD: u64 = 16;

impl Source for VirtualSource {
    type Picture = u64;

    fn wait(&mut self, deadline: Instant) -> sim_encode::Result<Option<Instant>> {
        // Real time only paces the producer so the take's queue isn't flooded.
        std::thread::sleep(ms(1));
        while self.left > 0 && self.pushed.load(Ordering::SeqCst).saturating_sub(self.consumed.load(Ordering::SeqCst)) >= LEAD {
            std::thread::sleep(ms(1));
        }
        if self.left == 0 {
            self.exhausted.store(true, Ordering::SeqCst);
            return Ok(None);
        }
        if self.next > deadline {
            self.now.set(deadline.max(self.now.get()));
            return Ok(None);
        }
        let at = self.next;
        self.now.set(self.now.get().max(at));
        self.newest = Some(self.newest.map_or(0, |n| n + 1));
        self.next += ms(8);
        self.left -= 1;
        Ok(Some(at))
    }

    fn picture(&mut self) -> sim_encode::Result<Option<&u64>> {
        Ok(self.newest.as_ref())
    }
}

struct VirtualClock(Rc<Cell<Instant>>);

impl sim_encode::stream::Clock for VirtualClock {
    fn now(&self) -> Instant {
        self.0.get()
    }
}

/// Like a real encoder: an IDR when asked and every `interval` of its own accord.
struct CountingEncoder {
    encodes: Arc<AtomicUsize>,
    interval: Duration,
    last_key: Option<Duration>,
}

impl Encoder<u64> for CountingEncoder {
    fn encode(&mut self, picture: &u64, pts: Duration, keyframe: bool) -> sim_encode::Result<Vec<AccessUnit>> {
        self.encodes.fetch_add(1, Ordering::SeqCst);
        let keyframe = keyframe || self.last_key.is_none_or(|last| pts.saturating_sub(last) >= self.interval);
        if keyframe {
            self.last_key = Some(pts);
        }
        let data = if keyframe { idr(*picture as u8) } else { delta(*picture as u8) };
        Ok(vec![AccessUnit { data, pts, keyframe, heartbeat: false, encode_time: Duration::ZERO }])
    }

    fn set_bitrate(&mut self, _: u64) -> sim_encode::Result<()> {
        Ok(())
    }
}

/// `simee-encode`'s own loop on a fake source and encoder, counting loops and encodes.
#[derive(Default)]
pub(super) struct CountingMedia {
    runs: AtomicUsize,
    encodes: Arc<AtomicUsize>,
    configs: Mutex<Vec<EncoderConfig>>,
    /// `Some(n)`: runs on a virtual clock, `n` frames of 8 ms, then idles; see [`VirtualSource`].
    script: Option<u64>,
    exhausted: Arc<AtomicBool>,
    /// See [`VirtualSource`]: the test's poll of the take sets `consumed`.
    pushed: Arc<AtomicU64>,
    consumed: Arc<AtomicU64>,
}

impl CountingMedia {
    /// Media with `length` of frames, stamped by a virtual clock.
    fn scripted(length: Duration) -> CountingMedia {
        CountingMedia { script: Some(length.as_millis() as u64 / 8), ..CountingMedia::default() }
    }
}

impl Media for CountingMedia {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &Target,
        config: &EncoderConfig,
        pacing: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.configs.lock().unwrap().push(config.clone());
        let mut encoder = CountingEncoder { encodes: self.encodes.clone(), interval: config.keyframe_interval, last_key: None };
        if let Some(frames) = self.script {
            let now = Rc::new(Cell::new(Instant::now()));
            let mut source = VirtualSource {
                now: now.clone(),
                next: now.get(),
                left: frames,
                newest: None,
                exhausted: self.exhausted.clone(),
                pushed: self.pushed.clone(),
                consumed: self.consumed.clone(),
            };
            let pushed = self.pushed.clone();
            let mut counted = |unit: AccessUnit| {
                pushed.fetch_add(1, Ordering::SeqCst);
                sink(unit)
            };
            return sim_encode::stream::run_with_clock(&mut source, &mut encoder, pacing, controls, &VirtualClock(now), &mut counted)
                .map(drop)
                .map_err(|e| e.to_string());
        }
        let mut source = TickSource { next: Instant::now(), newest: None };
        sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(|e| e.to_string())
    }
}

struct Rig {
    rec: Arc<Recorders>,
    clock: Arc<FakeClock>,
    media: Arc<CountingMedia>,
    hubs: Arc<Hubs>,
    root: Temp,
}

impl Rig {
    fn new() -> Rig {
        Rig::with_media(CountingMedia::default())
    }

    fn with_media(media: CountingMedia) -> Rig {
        let root = Temp::new();
        let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
        let media = Arc::new(media);
        let hubs = Arc::new(Hubs::new());
        let rec = Recorders::new(root.0.join("recordings"), clock.clone(), media.clone(), hubs.clone(), Arc::new(devices));
        Rig { rec, clock, media, hubs, root }
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut devices)
    }

    fn start(&self, p: Value) -> Value {
        self.call("record_start", p).expect("record_start")
    }

    fn manifest(&self, id: &str) -> Manifest {
        serde_json::from_value(self.call("recording", json!({"id": id})).expect("recording")).expect("a manifest")
    }

    #[cfg(unix)]
    fn store_update(&self, id: &str, change: impl FnOnce(&mut Manifest)) {
        self.rec.store.update("pixel", id, change).expect("update");
    }

    fn dir(&self, device: &str, id: &str) -> PathBuf {
        self.root.0.join("recordings").join(device).join(id)
    }

    #[cfg(unix)]
    /// Another process, as far as the files go: a registry of its own on this rig's recordings,
    /// with its own encoders (and media, to count them).
    fn other(&self) -> Arc<Recorders> {
        self.other_with(Arc::new(CountingMedia::default()), self.clock.clone())
    }

    #[cfg(unix)]
    fn other_with(&self, media: Arc<CountingMedia>, clock: Arc<FakeClock>) -> Arc<Recorders> {
        Recorders::new(self.root.0.join("recordings"), clock, media, Arc::new(Hubs::new()), Arc::new(devices))
    }
}

fn target(udid: &str, platform: Platform, state: DeviceState) -> Target {
    Target { platform, udid: udid.into(), name: udid.into(), state, avd_dir: None, screen: Some((96, 160)), set: None }
}

/// `pixel` (the default) is a booted Android device, `iphone` a booted iOS one, `off` isn't booted.
fn devices(p: &Value, _screen: bool) -> Result<Target, String> {
    match p["device"].as_str().unwrap_or("pixel") {
        "pixel" | "booted" => Ok(target("pixel", Platform::Android, DeviceState::Booted)),
        "iphone" => Ok(target("iphone", Platform::Ios, DeviceState::Booted)),
        "off" => Ok(target("off", Platform::Android, DeviceState::Shutdown)),
        other => Err(format!("no device matches `{other}`")),
    }
}

fn id_of(started: &Value) -> String {
    started["id"].as_str().expect("an id").to_owned()
}

// ---------------------------------------------------------------------------------------------
// A mini fMP4 reader: just what the tests check of a segment.

fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8], usize)> {
    let (mut at, mut out) = (0, Vec::new());
    while at + 8 <= data.len() {
        let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        assert!(len >= 8 && at + len <= data.len(), "box at {at} runs past the data");
        out.push((data[at + 4..at + 8].try_into().unwrap(), &data[at + 8..at + len], at));
        at += len;
    }
    assert_eq!(at, data.len(), "boxes cover the data");
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
    boxes(data).into_iter().find(|b| &b.0 == kind).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(kind))).1
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap())
}

struct Seg {
    /// First sample's `tfdt`, in nanoseconds.
    tfdt_ns: u64,
    /// `(duration ticks, size, flags)` per sample.
    runs: Vec<(u32, u32, u32)>,
    mdat: Vec<u8>,
}

impl Seg {
    fn parse(media: &[u8]) -> Seg {
        let top = boxes(media);
        assert_eq!(top.iter().map(|b| b.0).collect::<Vec<_>>(), [*b"styp", *b"moof", *b"mdat"]);
        let traf = child(top[1].1, b"traf");
        let tfdt = child(traf, b"tfdt");
        let ticks = u64::from_be_bytes(tfdt[4..12].try_into().unwrap());
        let trun = child(traf, b"trun");
        let n = u32_at(trun, 4) as usize;
        let runs = (0..n).map(|i| (u32_at(trun, 12 + 12 * i), u32_at(trun, 16 + 12 * i), u32_at(trun, 20 + 12 * i))).collect();
        Seg { tfdt_ns: (u128::from(ticks) * 1_000_000_000 / 90_000) as u64, runs, mdat: top[2].1.to_vec() }
    }

    /// The first sample's NAL type (its length-prefixed first unit).
    fn first_nal(&self) -> u8 {
        self.mdat[4] & 0x1f
    }

    fn duration_ns(&self) -> u64 {
        self.runs.iter().map(|r| u64::from(r.0)).sum::<u64>() * 1_000_000_000 / 90_000
    }
}

fn index(dir: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join("video").join("index.jsonl")).expect("index.jsonl");
    text.lines().map(|l| serde_json::from_str(l).expect("an index line")).collect()
}

/// What a finished take's `video/` and manifest must say, whatever fed it. Returns the parsed
/// segments.
fn check_files(dir: &Path, m: &Manifest) -> Vec<Seg> {
    check_files_as(dir, m, State::Complete)
}

fn check_files_as(dir: &Path, m: &Manifest, state: State) -> Vec<Seg> {
    assert_eq!(m.state, state);
    let video = m.video.as_ref().expect("video");
    assert_eq!((video.state, video.codec.as_str()), (VideoState::Segments, "h264"));
    let init = std::fs::read(dir.join("video/init.mp4")).expect("init.mp4");
    assert_eq!(boxes(&init).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov"]);
    let lines = index(dir);
    assert!(!lines.is_empty(), "at least one sealed segment");
    let mut bytes = init.len() as u64;
    let mut segs = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"], n, "numbered in order");
        let media = std::fs::read(dir.join(format!("video/seg-{n:06}.m4s"))).expect("a segment per index line");
        assert_eq!(line["bytes"], media.len(), "segment {n}'s size is the index's");
        bytes += media.len() as u64;
        let seg = Seg::parse(&media);
        assert_eq!(seg.first_nal(), 5, "segment {n} starts at an IDR");
        assert_eq!(line["samples"], seg.runs.len(), "segment {n}'s sample count");
        assert_eq!(seg.runs[0].2, 0x0200_0000, "the first sample is flagged a sync sample");
        // The tfdt is in 90 kHz ticks: the index's nanoseconds round to one of them.
        assert!(
            line["t_ns"].as_u64().unwrap().abs_diff(seg.tfdt_ns) <= 11_112,
            "the index's start is the segment's tfdt: {line} against {}",
            seg.tfdt_ns
        );
        let keys = line["idr_t_ns"].as_array().unwrap();
        assert_eq!(keys[0], line["t_ns"]);
        assert_eq!(keys.len(), seg.runs.iter().filter(|r| r.2 == 0x0200_0000).count());
        segs.push(seg);
    }
    assert_eq!(std::fs::read_dir(dir.join("video")).unwrap().count(), lines.len() + 2, "init, index and one file per line");
    for pair in lines.windows(2) {
        assert_eq!(pair[0]["end_ns"], pair[1]["t_ns"], "segments are contiguous");
    }
    assert_eq!(video.bytes, bytes, "the manifest counts the video's bytes");
    assert_eq!(video.offset_ns, lines[0]["t_ns"], "offset_ns is the first sample's time");
    assert_eq!(m.span.t1_ns, lines.last().unwrap()["end_ns"], "the span ends where the last segment does");
    assert_eq!(video.tfdt_base_ns, 0);
    segs
}

#[cfg(all(target_os = "linux", feature = "openh264"))]
/// What a loaded host may add to a timing the take can't help: a worker thread that wakes late.
const SCHEDULING: Duration = Duration::from_millis(50);

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(ms(10));
    }
}

// ---------------------------------------------------------------------------------------------

#[test]
fn a_take_of_five_seconds_leaves_segments_that_parse_back_and_start_at_idrs() {
    // Frames are stamped by a virtual clock, so the host's load can't move a segment boundary.
    let rig = Rig::with_media(CountingMedia::scripted(ms(5000)));
    let started = rig.start(json!({"device": "pixel"}));
    let id = id_of(&started);
    assert_eq!(started["state"], "recording");
    assert_eq!(started["shared_encoder"], false, "it opened the encoder");
    assert_eq!(started["dir"].as_str().map(Path::new), Some(rig.dir("pixel", started["id"].as_str().unwrap()).as_path()));
    assert!(started["lease_token"].as_str().is_some_and(|t| t.len() == 32), "{started}");
    // record_start returned after the init segment: it's on disk, and the manifest knows the video.
    let dir = rig.dir("pixel", &id);
    assert!(dir.join("video/init.mp4").is_file());
    let early = rig.manifest(&id);
    assert_eq!(early.state, State::Recording);
    let video = early.video.expect("video is real once the init is written");
    assert_eq!((video.width, video.height, video.state), (96, 160, VideoState::Segments));
    assert_eq!((video.fps_max, video.keyframe_interval_ms, video.max_size, video.max_size_requested), (30, 1000, 160, 1280));

    wait_until("the scripted five seconds of frames", || {
        let units = rig.call("record_status", json!({"id": id})).expect("record_status")["video"]["units"].as_u64().unwrap_or(0);
        rig.media.consumed.store(units, Ordering::SeqCst);
        rig.media.exhausted.load(Ordering::SeqCst)
    });
    // The take reads what the loop handed it before it stops, so no unit is left in the queue.
    wait_until("the take to read every unit", || {
        let status = rig.call("record_status", json!({"id": id})).expect("record_status");
        status["video"]["units"].as_u64() == Some(rig.media.pushed.load(Ordering::SeqCst))
    });
    let status = rig.call("record_status", json!({"id": id})).expect("record_status");
    assert_eq!(status["video"]["dropped"], 0, "the take lost no unit: {status}");
    let stopped = rig.call("record_stop", json!({"id": id})).expect("record_stop");
    let m: Manifest = serde_json::from_value(stopped).expect("record_stop answers the manifest");
    let segs = check_files(&dir, &m);
    assert_eq!(segs.len(), 3, "two sealed at an IDR after two seconds each, and the tail: {:?}", index(&dir));
    let lines = index(&dir);
    for line in &lines[..2] {
        let span = line["end_ns"].as_u64().unwrap() - line["t_ns"].as_u64().unwrap();
        assert!((1_900_000_000..=2_100_000_000).contains(&span), "a segment is two GOPs of a second: {line}");
    }
    // The whole take is within a frame or two of the five seconds of frames it was given.
    let shown = Duration::from_nanos(m.span.t1_ns);
    let started_at = Duration::from_nanos(m.video.as_ref().unwrap().offset_ns);
    let frame = ms(1000 / 30);
    assert!((shown - started_at).abs_diff(ms(5000)) <= frame * 2, "the take spans {shown:?} from {started_at:?} of five seconds of frames");
    // Samples' own durations add up to the same span.
    let samples: u64 = segs.iter().map(Seg::duration_ns).sum();
    assert!(Duration::from_nanos(samples).abs_diff(shown - started_at) <= frame * 3, "{samples} ns of samples against {shown:?}");
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn stopping_a_stopped_recording_changes_nothing_and_an_unknown_one_is_an_error() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let first = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(first["state"], "complete");
    assert_eq!(rig.call("record_stop", json!({"id": id})).unwrap(), first);
    let err = rig.call("record_stop", json!({"id": "rec-20260101T000000-0000"})).unwrap_err();
    assert!(err.contains("no recording"), "{err}");
    assert!(rig.call("record_stop", json!({"id": "../x"})).unwrap_err().contains("isn't a recording id"));
}

#[cfg(unix)]
#[test]
fn a_recording_another_process_is_writing_is_read_and_controlled_through_its_owner() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    // As seen from a process that doesn't hold the take: a registry of its own on the same files.
    let other = rig.other();
    let call = |method: &str, p: Value| other.call(method, &p, &mut devices);
    let status = call("record_status", json!({"id": id})).unwrap();
    assert_eq!((status["state"].as_str(), status.get("elsewhere")), (Some("recording"), None), "the owner answers: {status}");
    assert!(call("record_mark", json!({"id": id, "label": "x"})).is_ok(), "a marker goes to the owner's take");
    assert!(call("recording_delete", json!({"id": id})).unwrap_err().contains("record_stop"), "a live manifest is never deleted");
    assert_eq!(call("recordings", json!({})).unwrap()["recordings"][0]["state"], "recording");
    assert!(other.takes().is_empty(), "the take is the owner's alone");
    assert_eq!(call("record_stop", json!({"id": id})).unwrap()["state"], "complete", "record_stop from the client");
    assert!(rig.rec.take(&id).is_none(), "and it ended in the owner");
}

#[test]
fn a_take_that_cannot_write_its_manifest_finishes_as_partial_and_can_be_deleted() {
    let rig = Rig::with_media(CountingMedia::scripted(ms(5000)));
    let id = id_of(&rig.start(json!({})));
    let take = rig.rec.take(&id).expect("running");
    wait_until("the take to hold a unit", || {
        let units = take.progress().units;
        rig.media.consumed.store(units, Ordering::SeqCst);
        units > 0
    });
    // The next tick's write fails, as on a full disk.
    take.fail_tick.store(true, Ordering::SeqCst);
    wait_until("the take to give up", || take.progress().ended);
    let status = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(status["state"], "finalizing", "the worker is over but nobody has stopped it: {status}");
    assert!(status["error"].as_str().is_some_and(|e| e.contains("injected write failure")), "{status}");
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!(m.state, State::Partial);
    assert!(m.warnings.iter().any(|w| w.starts_with("error:") && w.contains("injected")), "{:?}", m.warnings);
    // What was written is sealed and readable, and the subscription is gone: a new take opens its own encode.
    let segs = check_files_as(&rig.dir("pixel", &id), &m, State::Partial);
    assert!(!segs.is_empty());
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
    let again = rig.start(json!({}));
    assert_eq!(again["shared_encoder"], false, "nothing held the encoder");
    rig.rec.stop_all();
}

/// The child half of the crash test: records on fake media under the root it is given, says which
/// recording, and waits to be killed. A test of its own only when the parent starts it.
#[test]
fn a_child_recorder_for_the_crash_test() {
    let Some(root) = std::env::var_os("SIMEE_RECORD_CHILD_ROOT").map(PathBuf::from) else { return };
    let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
    let media = Arc::new(CountingMedia::scripted(ms(5000)));
    let rec = Recorders::new(root.join("recordings"), clock, media.clone(), Arc::new(Hubs::new()), Arc::new(devices));
    let started = rec.call("record_start", &json!({"lease_s": 0}), &mut devices).expect("start");
    let id = id_of(&started);
    std::fs::write(root.join("id.txt.tmp"), &id).unwrap();
    std::fs::rename(root.join("id.txt.tmp"), root.join("id.txt")).unwrap();
    // The scripted producer waits on what the take has read; the parent kills this process.
    for _ in 0..12_000 {
        let units =
            rec.call("record_status", &json!({"id": id}), &mut devices).ok().and_then(|s| s["video"]["units"].as_u64()).unwrap_or(0);
        media.consumed.store(units, Ordering::SeqCst);
        std::thread::sleep(ms(10));
    }
}

#[cfg(unix)]
/// A child process that is killed and reaped when this drops, so a failed assert leaves none behind.
struct Child(std::process::Child);

#[cfg(unix)]
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn a_recording_whose_process_was_killed_is_partial_and_can_be_stopped_and_deleted() {
    let rig = Rig::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "record::tests::a_child_recorder_for_the_crash_test", "--nocapture", "--test-threads=1"])
        .env("SIMEE_RECORD_CHILD_ROOT", rig.root.0.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(Child)
        .expect("child");
    let id_file = rig.root.0.join("id.txt");
    wait_until("the child to record", || id_file.exists());
    let id = std::fs::read_to_string(&id_file).unwrap();
    // Alive: its owner answers for it, and refuses to delete it.
    let live = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((live["state"].as_str(), live.get("elsewhere")), (Some("recording"), None), "{live}");
    assert!(rig.call("recording_delete", json!({"id": id})).is_err());
    let info = owner::find(&rig.rec.store, "pixel").expect("the child owns the device");
    assert_ne!(info.pid, std::process::id());
    // Killed once a segment is sealed: the files have something to read back.
    let index_file = rig.dir("pixel", &id).join("video").join("index.jsonl");
    wait_until("the child to seal a segment", || std::fs::read_to_string(&index_file).is_ok_and(|t| !t.trim().is_empty()));
    child.0.kill().expect("SIGKILL");
    child.0.wait().expect("reaped");
    assert!(owner::find(&rig.rec.store, "pixel").is_none(), "the OS released the dead owner's lock: its owner.json is ignored");
    // Dead: the next read marks it partial, and it can be stopped (a no-op) and deleted.
    let dead = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((dead["state"].as_str(), dead.get("elsewhere")), (Some("partial"), None), "{dead}");
    let m = rig.manifest(&id);
    assert_eq!(m.state, State::Partial);
    assert!(m.warnings.iter().any(|w| w.starts_with("crashed")), "{:?}", m.warnings);
    assert!(!index(&rig.dir("pixel", &id)).is_empty(), "the sealed segments are still there");
    assert_eq!(rig.call("record_stop", json!({"id": id})).unwrap()["state"], "partial");
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
}

#[cfg(unix)]
#[test]
fn a_probe_that_finds_the_live_lock_free_leaves_no_holder_behind() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = std::env::temp_dir().join(format!("simee-live-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Another thread forking children: each holds a copy of every open descriptor until its exec (#3260).
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let forker = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = std::process::Command::new("/usr/bin/true").status();
            }
        })
    };
    for _ in 0..200 {
        assert!(!take::has_live_owner(&dir));
        let next = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join(take::LIVE_LOCK)).unwrap();
        assert!(next.try_lock().is_ok(), "a probe left the lock held by a forked copy");
        next.unlock().unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    forker.join().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn starting_a_recording_recovers_the_ones_a_dead_process_left() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    // A recording no process holds: the lock file is free and the manifest still says recording.
    rig.rec.take(&id).expect("running").request_stop();
    let dir = rig.dir("pixel", &id);
    wait_until("the take to let go of its live lock", || !take::has_live_owner(&dir));
    let other = rig.other();
    rig.store_update(&id, |m| m.state = State::Recording);
    drop(rig.rec.takes().remove(&id));
    let started = other.call("record_start", &json!({}), &mut devices).unwrap();
    let recovered = serde_json::from_value::<Manifest>(other.call("recording", &json!({"id": id}), &mut devices).unwrap()).unwrap();
    assert_eq!(recovered.state, State::Partial, "{recovered:?} {dir:?}");
    other.call("record_stop", &json!({"id": id_of(&started)}), &mut devices).unwrap();
}

#[cfg(unix)]
#[test]
fn recordings_marks_a_crashed_take_partial_and_leaves_a_held_one_alone() {
    let rig = Rig::new();
    let held = id_of(&rig.start(json!({})));
    let dead = id_of(&rig.start(json!({"video": {"fps": 30}})));
    // `dead`: its manifest says recording and nothing holds its live lock.
    let take = rig.rec.take(&dead).expect("running");
    take.request_stop();
    take.join();
    drop(rig.rec.takes().remove(&dead));
    wait_until("the take to let go of its live lock", || !take::has_live_owner(&rig.dir("pixel", &dead)));
    rig.store_update(&dead, |m| m.state = State::Recording);
    let listed = rig.other().call("recordings", &json!({}), &mut devices).unwrap();
    let state_of = |id: &str| listed["recordings"].as_array().unwrap().iter().find(|m| m["id"] == id).map(|m| m["state"].clone());
    assert_eq!(state_of(&dead), Some(json!("partial")), "{listed}");
    assert_eq!(state_of(&held), Some(json!("recording")), "{listed}");
    assert_eq!(rig.manifest(&dead).state, State::Partial, "the manifest says so too");
    rig.rec.stop_all();
}

#[test]
fn a_final_segment_that_fails_to_seal_ends_the_take_partial_with_the_error() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let take = rig.rec.take(&id).expect("running");
    wait_until("a unit", || take.progress().units > 0);
    take.fail_seal.store(true, Ordering::SeqCst);
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!(m.state, State::Partial, "{:?}", m.warnings);
    assert!(m.warnings.iter().any(|w| w.starts_with("error:") && w.contains("injected seal failure")), "{:?}", m.warnings);
}

#[test]
fn a_take_stopped_before_its_first_segment_ends_its_span_at_the_stop_clock() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let take = rig.rec.take(&id).expect("running");
    wait_until("a unit", || take.progress().units > 0);
    take.fail_seal.store(true, Ordering::SeqCst);
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!(m.state, State::Partial, "{:?}", m.warnings);
    assert!(m.span.t1_ns > 0, "the span ends where the clock stopped: {:?}", m.span);
}

#[test]
fn only_the_token_renews_the_lease_and_a_lapse_ends_the_take() {
    let rig = Rig::new();
    let started = rig.start(json!({"lease_s": 10}));
    let (id, token) = (id_of(&started), started["lease_token"].as_str().unwrap().to_owned());
    assert_eq!(started["lease_s"], 10);
    rig.clock.advance(Duration::from_secs(8));
    // Reads: by id, by device, with a wrong token. None renews.
    let by_id = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(by_id["state"], "recording");
    assert!(by_id.to_string().find(&token).is_none(), "the token is never echoed");
    assert!(by_id["lease_expires_in_s"].as_f64().unwrap() <= 2.0, "{by_id}");
    let by_device = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    assert_eq!((by_device["ring"].as_str(), by_device["takes"].as_array().map(Vec::len)), (Some("off"), Some(1)));
    let wrong = rig.call("record_status", json!({"id": id, "lease_token": "0".repeat(32)})).unwrap_err();
    assert!(wrong.contains("doesn't match"), "{wrong}");
    // The holder renews: 8 s more from the renewal is 16 s in, past the original 10.
    let renewed = rig.call("record_status", json!({"id": id, "lease_token": token})).unwrap();
    assert!(renewed["lease_expires_in_s"].as_f64().unwrap() > 9.0, "{renewed}");
    rig.clock.advance(Duration::from_secs(8));
    assert_eq!(rig.call("record_status", json!({"device": "pixel"})).unwrap()["takes"].as_array().unwrap().len(), 1, "still alive");
    // Nobody renews again: the next call past the lease finds it ended, finished and marked.
    rig.clock.advance(Duration::from_secs(3));
    let after = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(after["state"], "complete", "{after}");
    let m = rig.manifest(&id);
    assert!(m.warnings.iter().any(|w| w.starts_with("lease_lapsed")), "{:?}", m.warnings);
    check_files(&rig.dir("pixel", &id), &m);
}

#[test]
fn lease_s_zero_is_no_lease() {
    let rig = Rig::new();
    let started = rig.start(json!({"lease_s": 0}));
    assert_eq!(started["lease_s"], Value::Null);
    rig.clock.advance(Duration::from_secs(86_400));
    let status = rig.call("record_status", json!({"id": id_of(&started)})).unwrap();
    assert_eq!(status["state"], "recording");
    assert!(status.get("lease_expires_in_s").is_none());
    rig.rec.stop_all();
    assert!(rig.call("record_start", json!({"lease_s": 86_401})).unwrap_err().contains("at most 86400"));
}

#[test]
fn a_running_recording_cannot_be_deleted_and_a_stopped_one_can() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let err = rig.call("recording_delete", json!({"id": id})).unwrap_err();
    assert!(err.contains("record_stop"), "{err}");
    assert!(rig.dir("pixel", &id).is_dir(), "refusing leaves it alone");
    rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
    assert!(!rig.dir("pixel", &id).exists());
    assert!(rig.call("recording", json!({"id": id})).unwrap_err().contains("no recording"));
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"], json!([]));
}

#[test]
fn a_marker_lands_in_the_events_with_its_time_and_in_the_manifest() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    std::thread::sleep(ms(200));
    let first = rig.call("record_mark", json!({"id": id, "label": "login tapped"})).unwrap()["t_ns"].as_u64().unwrap();
    let both = rig.call("record_mark", json!({"device": "pixel", "label": "second"})).unwrap();
    let second = both["marked"][0]["t_ns"].as_u64().unwrap();
    assert!(second > first && first >= 200_000_000, "{first} {second}");
    assert_eq!(both["marked"][0]["id"], id);
    assert!(rig.call("record_mark", json!({"id": id, "label": " "})).is_err());
    assert!(rig.call("record_mark", json!({"id": id})).unwrap_err().contains("label"));
    assert!(rig.call("record_mark", json!({"device": "off", "label": "x"})).is_err());
    // On disk at once (a reader follows the writer), through the track reader.
    let events = rig.dir("pixel", &id).join("events.jsonl");
    let text = std::fs::read_to_string(&events).unwrap();
    let rows: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0]["track"].as_str(), rows[0]["type"].as_str(), rows[0]["args"]["label"].as_str()),
        (Some("marker"), Some("marker"), Some("login tapped"))
    );
    assert_eq!(rows[0]["t"], first);
    let page = sim_recording::recording::track::TrackReader::open(&events).unwrap().range(0, i64::MAX, 10, None).unwrap();
    assert_eq!(page.rows.len(), 2);
    let m = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!((m["markers"].as_u64(), m["tracks"]["events"]["count"].as_u64()), (Some(2), Some(2)));
    let err = rig.call("record_mark", json!({"id": id, "label": "late"})).unwrap_err();
    assert!(err.contains("isn't running"), "{err}");
}

#[test]
fn recordings_page_newest_first_and_keep_is_set_through_recording() {
    let rig = Rig::new();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = id_of(&rig.start(json!({})));
        rig.call("record_stop", json!({"id": id})).unwrap();
        ids.push(id);
        // Ids are named from the second: the next take starts in the next one (the recorders'
        // clocks move on this thread without waiting it out).
        super::skip_ahead(1_100_000_000);
    }
    let all = rig.call("recordings", json!({})).unwrap();
    let listed: Vec<&str> = all["recordings"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(listed, [&ids[2], &ids[1], &ids[0]]);
    assert_eq!(all["next_cursor"], Value::Null);
    let first = &all["recordings"][0];
    assert_eq!((first["device"].as_str(), first["state"].as_str(), first["keep"].as_bool()), (Some("pixel"), Some("complete"), Some(true)));
    assert_eq!(first["video"]["state"], "segments");
    let page = rig.call("recordings", json!({"limit": 2})).unwrap();
    assert_eq!(page["recordings"].as_array().unwrap().len(), 2);
    let rest = rig.call("recordings", json!({"limit": 2, "cursor": page["next_cursor"]})).unwrap();
    assert_eq!(rest["recordings"][0]["id"], json!(ids[0]));
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(rig.call("recordings", json!({"device": "other"})).unwrap()["recordings"], json!([]));
    assert!(rig.call("recordings", json!({"device": "../x"})).is_err());
    assert!(rig.call("recordings", json!({"limit": 0})).is_err());
    let unpinned = rig.call("recording", json!({"id": ids[0], "keep": false})).unwrap();
    assert_eq!(unpinned["keep"], false);
    assert!(!rig.manifest(&ids[0]).keep);
    assert!(rig.manifest(&ids[1]).keep);
    let kept = rig.call("record_start", json!({"keep": false})).unwrap();
    assert!(!rig.manifest(&id_of(&kept)).keep, "a take can start unpinned");
    rig.rec.stop_all();
}

#[test]
fn recording_label_names_and_clears_and_lists() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"][0]["label"], Value::Null);
    let named = rig.call("recording", json!({"id": id, "label": "  checkout crash  "})).unwrap();
    assert_eq!(named["label"], "checkout crash", "trimmed");
    assert_eq!(rig.manifest(&id).label.as_deref(), Some("checkout crash"));
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"][0]["label"], "checkout crash");
    assert!(rig.manifest(&id).keep, "naming leaves the pin alone");
    let padded = format!("  {}  ", "y".repeat(1000));
    assert!(rig.call("recording", json!({"id": id, "label": padded})).is_ok(), "the limit counts the trimmed text");
    rig.call("recording", json!({"id": id, "label": "checkout crash"})).unwrap();
    let err = rig.call("recording", json!({"id": id, "label": "x".repeat(1001)})).unwrap_err();
    assert!(err.contains("at most 1000"), "{err}");
    assert_eq!(rig.manifest(&id).label.as_deref(), Some("checkout crash"), "a refused label changes nothing");
    let cleared = rig.call("recording", json!({"id": id, "label": ""})).unwrap();
    assert_eq!(cleared["label"], Value::Null);
    assert_eq!(rig.manifest(&id).label, None);
    rig.rec.stop_all();
}

#[test]
fn what_cannot_be_recorded_says_why_and_leaves_nothing_behind() {
    let rig = Rig::new();
    let nothing_left = |rig: &Rig| assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"], json!([]));
    let err = rig.call("record_start", json!({"device": "off"})).unwrap_err();
    assert!(err.contains("isn't booted"), "{err}");
    let err = rig.call("record_start", json!({"device": "nope"})).unwrap_err();
    assert!(err.contains("no device"), "{err}");
    if cfg!(not(target_os = "macos")) {
        let err = rig.call("record_start", json!({"device": "iphone"})).unwrap_err();
        assert!(err.starts_with("unsupported") && err.contains("iOS simulators run only on macOS"), "{err}");
    }
    for (bad, says) in [
        (json!({"video": "hd"}), "`video` is an object"),
        (json!({"video": {"codec": "vp9"}}), "`video` takes fps, max_size, bitrate and transcode, not `codec`"),
        (json!({"video": {"transcode": "best"}}), "size, fast or off"),
        (json!({"video": {"fps": "fast"}}), "whole number"),
        (json!({"video": {"fps": 0}}), "fps"),
        (json!({"keep": "yes"}), "keep"),
    ] {
        let err = rig.call("record_start", bad.clone()).unwrap_err();
        assert!(err.contains(says), "{bad}: {err}");
    }
    nothing_left(&rig);
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 0, "no encoder was started for any of it");
}

#[test]
fn a_recording_asking_for_other_encoder_settings_than_the_one_running_is_refused_with_what_runs() {
    let rig = Rig::new();
    let first = rig.start(json!({"video": {"fps": 24, "max_size": 640}}));
    assert_eq!((first["fps"].as_u64(), first["max_size"].as_u64()), (Some(24), Some(640)));
    let err = rig.call("record_start", json!({"video": {"max_size": 0}})).unwrap_err();
    assert!(err.contains("full size") && err.contains("24 fps") && err.contains("640"), "{err}");
    let err = rig.call("record_start", json!({"video": {"fps": 60}})).unwrap_err();
    assert!(err.contains("60 fps") && err.contains("24 fps"), "{err}");
    // Leaving them out joins and takes what is in force; the recorder's keyframe interval is the GOP.
    let second = rig.start(json!({}));
    assert_eq!(
        (second["shared_encoder"].as_bool(), second["fps"].as_u64(), second["max_size"].as_u64()),
        (Some(true), Some(24), Some(640))
    );
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1, "two recordings, one encode");
    assert_eq!(rig.media.configs.lock().unwrap()[0].keyframe_interval, Duration::from_secs(1));
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"].as_array().unwrap().len(), 2, "the refused ones left no directory");
    let status = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    assert_eq!(status["takes"].as_array().unwrap().len(), 2);
    rig.rec.stop_all();
}

// ---------------------------------------------------------------------------------------------
// One encode for a stream and a recording.

mod with_a_stream {
    use sim_rtc::{InputSession, PublisherConfig, PublisherEvent, Sent};

    use super::*;
    use crate::stream::{Connected, MakeInput, Publication, Streams, Whip};

    struct Counting(Arc<AtomicUsize>);

    struct FakePublication(Arc<AtomicUsize>);

    impl Publication for FakePublication {
        fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
        }

        fn resource(&self) -> String {
            "http://127.0.0.1:8889/sim/whip/session-0".into()
        }

        fn close(self: Box<Self>) -> sim_rtc::Result<()> {
            Ok(())
        }
    }

    impl Whip for Counting {
        fn connect(
            &self,
            _: PublisherConfig,
            _: Option<InputSession>,
            _: Box<dyn FnMut(PublisherEvent) + Send>,
        ) -> sim_rtc::Result<Connected> {
            Ok(Connected { publication: Box::new(FakePublication(self.0.clone())), input_note: None })
        }
    }

    struct NoInput;

    impl crate::stream::DeviceInput for NoInput {
        fn call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            Ok(Value::Null)
        }
    }

    #[test]
    fn a_recording_beside_a_stream_adds_no_second_encode() {
        let rig = Rig::new();
        let sent = Arc::new(AtomicUsize::new(0));
        let make: MakeInput = Arc::new(|| Box::new(NoInput));
        let streams =
            Streams::new(rig.clock.clone(), rig.media.clone(), Arc::new(Counting(sent.clone())), make).with_hubs(rig.hubs.clone());
        let url = "http://127.0.0.1:8889/sim/whip";
        let stream = streams.call("stream_start", &json!({"whip_url": url}), &mut devices).expect("stream_start");
        assert_eq!(stream["shared"], false, "the stream opened the encoder");
        let started = rig.start(json!({}));
        assert_eq!(started["shared_encoder"], true, "{started}");
        let id = id_of(&started);
        let take = rig.rec.take(&id).expect("running");
        wait_until("the take to hold a unit", || take.progress().units > 0);
        rig.call("record_stop", json!({"id": id})).unwrap();
        let m = rig.manifest(&id);
        assert!(m.video.as_ref().unwrap().shared_encoder, "the manifest says a stream's encoder fed it");
        let recorded = check_files(&rig.dir("pixel", &id), &m).iter().map(|s| s.runs.len()).sum::<usize>();
        // One loop ran, and each encoded picture reached the stream once: the recording took the same units.
        let encodes = rig.media.encodes.load(Ordering::SeqCst);
        assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1, "one encode loop for both consumers");
        wait_until("the stream to have sent what was encoded", || sent.load(Ordering::SeqCst) == rig.media.encodes.load(Ordering::SeqCst));
        assert_eq!(sent.load(Ordering::SeqCst), rig.media.encodes.load(Ordering::SeqCst), "every encode is one unit for the stream");
        assert!(recorded > 0 && recorded <= encodes, "the recording holds {recorded} of the {encodes} encoded pictures");
        let stopped = streams.call("stream_stop", &json!({"stream_id": stream["stream_id"]}), &mut devices).expect("stream_stop");
        assert_eq!(stopped["state"], "ended");
    }
}

// ---------------------------------------------------------------------------------------------
// The segmenter on its own.

mod segmenter {
    use super::*;
    use crate::record::segments::Segmenter;

    fn unit(data: Vec<u8>, keyframe: bool, pts_ms: u64) -> Arc<AccessUnit> {
        Arc::new(AccessUnit { data, pts: ms(pts_ms), keyframe, heartbeat: false, encode_time: Duration::ZERO })
    }

    fn feed(seg: &mut Segmenter, from_ms: u64, to_ms: u64, key_every_ms: u64) -> Vec<Value> {
        let mut out = Vec::new();
        for t in (from_ms..to_ms).step_by(100) {
            let key = (t - from_ms).is_multiple_of(key_every_ms);
            let data = if key { idr(t as u8) } else { delta(t as u8) };
            for line in seg.push(unit(data, key, t), t * 1_000_000).unwrap() {
                out.push(serde_json::to_value(line).unwrap());
            }
        }
        out
    }

    #[test]
    fn a_segment_is_cut_at_the_first_idr_after_two_gops_and_the_tail_is_sealed_at_the_end() {
        let temp = Temp::new();
        let (mut seg, size) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        assert_eq!(size, (96, 160));
        let sealed = feed(&mut seg, 0, 5000, 1000);
        // IDRs at 0, 1, 2, ... s: cut at 2 s and 4 s.
        assert_eq!(
            sealed.iter().map(|l| (l["t_ns"].as_u64().unwrap(), l["end_ns"].as_u64().unwrap())).collect::<Vec<_>>(),
            [(0, 2_000_000_000), (2_000_000_000, 4_000_000_000)]
        );
        assert_eq!(sealed[0]["idr_t_ns"], json!([0, 1_000_000_000]));
        let end = seg.final_end(seg.last_t_ns().unwrap());
        assert_eq!(end, 5_000_000_000, "the last sample plus one frame gap");
        let tail = seg.seal(end).unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!((tail[0].t_ns, tail[0].end_ns, tail[0].samples), (4_000_000_000, 5_000_000_000, 10));
        assert_eq!(seg.sealed, 3);
        let lines = index(&temp.0);
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn units_before_the_first_idr_and_a_stray_keyframe_inside_a_segment() {
        let temp = Temp::new();
        let (mut seg, _) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        // A delta frame with nothing to hang it on is dropped, not an error.
        assert!(seg.push(unit(delta(1), false, 0), 0).unwrap().is_empty());
        assert_eq!(seg.held(), 0);
        // An extra IDR at 300 ms (a viewer's PLI) stays inside the segment, which still cuts at 2 s.
        let mut sealed = feed(&mut seg, 0, 1000, 1000);
        sealed.extend(
            seg.push(unit(idr(9), true, 300), 300_000_000)
                .map(|l| l.into_iter().map(|l| serde_json::to_value(l).unwrap()).collect::<Vec<_>>())
                .unwrap(),
        );
        assert!(sealed.is_empty());
    }

    #[test]
    fn a_new_sps_cuts_the_segment_there_and_writes_a_new_init() {
        let temp = Temp::new();
        let (mut seg, _) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        feed(&mut seg, 0, 900, 1000);
        // The encoder restarts with other parameter sets (a changed PPS) at an IDR 0.9 s in.
        let pps2: [u8; 4] = [0x68, 0xce, 0x3c, 0x81];
        let other = annexb(&[&SPS, &pps2, &[0x65, 0x88, 9, 0, 7]]);
        assert!(seg.push(unit(other, true, 900), 900_000_000).unwrap().is_empty());
        let lines = seg.seal(1_000_000_000).unwrap();
        assert_eq!(lines.len(), 2, "cut at the IDR with the new sets: {lines:?}");
        assert_eq!((lines[0].end_ns, lines[1].t_ns), (900_000_000, 900_000_000));
        assert_eq!(lines[0].init, None);
        assert_eq!(lines[1].init.as_deref(), Some("init-000001.mp4"));
        assert!(temp.0.join("video/init-000001.mp4").is_file());
    }

    #[test]
    fn a_first_unit_with_no_readable_parameter_sets_is_refused() {
        let temp = Temp::new();
        let err = Segmenter::create(&temp.0, &unit(annexb(&[&[0x65, 0x88, 0, 7]]), true, 0)).err().expect("refused");
        assert!(err.contains("no readable SPS"), "{err}");
    }
}

// ---------------------------------------------------------------------------------------------
// The real encoder on the synthetic device display (Linux, built with `openh264`).

#[cfg(all(target_os = "linux", feature = "openh264"))]
mod real_encoder {
    use sim_recording::recording::track::TrackReader;
    use sim_whep_tests::display::{BLUE, FakeDisplay};

    use super::*;
    use crate::stream::{HostMedia, SystemClock};

    const FPS: u32 = 30;

    fn display() -> FakeDisplay {
        let display = FakeDisplay::start(160, 288, FPS, BLUE);
        display.set_animating(true);
        display
    }

    fn lookup(display: &FakeDisplay) -> impl FnMut(&Value, bool) -> Result<Target, String> + '_ {
        move |_, _| {
            Ok(Target {
                avd_dir: Some(display.dir().to_owned()),
                screen: Some(display.size()),
                ..target("emulator-5554", Platform::Android, DeviceState::Booted)
            })
        }
    }

    fn recorders(root: &Temp, hubs: Arc<Hubs>) -> Arc<Recorders> {
        Recorders::new(
            root.0.join("recordings"),
            Arc::new(SystemClock),
            Arc::new(HostMedia),
            hubs,
            Arc::new(|_, _| Err("no device".into())),
        )
    }

    /// The SPS and PPS an init segment's `avcC` carries.
    fn parameter_sets(init: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let at = init.windows(4).position(|w| w == b"avcC").expect("an avcC box") + 4;
        let avcc = &init[at..];
        let sps_len = usize::from(u16::from_be_bytes([avcc[6], avcc[7]]));
        let sps = avcc[8..8 + sps_len].to_vec();
        let pps_at = 8 + sps_len + 1;
        let pps_len = usize::from(u16::from_be_bytes([avcc[pps_at], avcc[pps_at + 1]]));
        (sps, avcc[pps_at + 2..pps_at + 2 + pps_len].to_vec())
    }

    #[test]
    fn five_seconds_of_the_display_record_to_decodable_segments_within_a_frame_of_the_wall_time() {
        let (display, root) = (display(), Temp::new());
        let rec = recorders(&root, Arc::new(Hubs::new()));
        let mut find = lookup(&display);
        let origin = Instant::now();
        let started = rec.call("record_start", &json!({}), &mut find).expect("record_start");
        let started_at = Instant::now();
        let id = id_of(&started);
        let frames0 = display.frames_sent();
        wait_until("5 s of frames", || display.frames_sent() - frames0 >= u64::from(FPS) * 5);
        let stop_at = Instant::now();
        let m: Manifest = serde_json::from_value(rec.call("record_stop", &json!({"id": id}), &mut find).expect("record_stop")).unwrap();
        let stopped_at = Instant::now();
        let frames = display.frames_sent() - frames0;
        let dir = root.0.join("recordings/emulator-5554").join(&id);
        let segs = check_files(&dir, &m);
        let video = m.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), display.size());
        let samples: u64 = segs.iter().map(|s| s.runs.len() as u64).sum();
        // A cut waits for the first IDR after the segment has run 1.5 s, and the IDRs come every 1.5 s of the
        // take from the first one's phase: 5 s holds one cut or two as that phase falls (the unloaded run
        // on a quiet host cut twice, a loaded one's IDRs were late). Where the encoder kept up with the
        // display the take must have cut at least once; a starved one may not have reached an IDR yet.
        let kept_up = samples * 4 >= frames * 3;
        assert!(segs.len() >= if kept_up { 2 } else { 1 }, "5 s is a sealed segment and a tail: {:?}", index(&dir));
        // Every segment decodes from its own first sample with the init's parameter sets.
        let (sps, pps) = parameter_sets(&std::fs::read(dir.join("video/init.mp4")).unwrap());
        for (n, seg) in segs.iter().enumerate() {
            let len = u32_at(&seg.mdat, 0) as usize;
            let first = annexb(&[&sps, &pps, &seg.mdat[4..4 + len]]);
            let size = sim_encode::Decoder::new().expect("decoder").decode(&first).unwrap_or_else(|e| panic!("segment {n}: {e}"));
            assert_eq!(size, display.size(), "segment {n}");
        }
        // The span is the wall time the take ran within a frame. The take began somewhere between the
        // call and its return (the start waits for the first IDR) and ended somewhere between the
        // stop's call and its return, and a loaded host stretches both calls: the bounds are those
        // windows, not a fixed allowance around one instant.
        let shown = Duration::from_nanos(m.span.t1_ns);
        let frame = ms(1000 / u64::from(FPS));
        let (least, most) = (stop_at - started_at, stopped_at - origin);
        assert!(shown + frame * 2 + SCHEDULING >= least, "the take spans {shown:?}, under the {least:?} between its start and the stop");
        assert!(shown <= most + frame * 2 + SCHEDULING, "the take spans {shown:?}, over the {most:?} the call took");
        // The encoder keeps the newest frame: one that falls behind skips the frames it missed rather than
        // queuing them, so a loaded host records fewer samples than the display drew, never more (give
        // or take the ends). A quarter of them is the floor: below it the encoder stalled rather than lagged.
        assert!(samples <= frames + 6, "{samples} samples for {frames} frames drawn: more than the display drew");
        assert!(samples * 4 >= frames, "{samples} samples for {frames} frames drawn: the encoder stalled");
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }

    #[test]
    fn a_stream_and_a_recording_on_one_device_make_one_connection_and_one_encode() {
        use sim_rtc::{InputSession, PublisherConfig, PublisherEvent, Sent};

        use crate::stream::{Connected, MakeInput, Publication, Streams, Whip};

        struct Sink(Arc<AtomicUsize>);
        struct Pub(Arc<AtomicUsize>);

        impl Publication for Pub {
            fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
            }

            fn resource(&self) -> String {
                "http://127.0.0.1:8889/sim/whip/s".into()
            }

            fn close(self: Box<Self>) -> sim_rtc::Result<()> {
                Ok(())
            }
        }

        impl Whip for Sink {
            fn connect(
                &self,
                _: PublisherConfig,
                _: Option<InputSession>,
                _: Box<dyn FnMut(PublisherEvent) + Send>,
            ) -> sim_rtc::Result<Connected> {
                Ok(Connected { publication: Box::new(Pub(self.0.clone())), input_note: None })
            }
        }

        struct NoInput;

        impl crate::stream::DeviceInput for NoInput {
            fn call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
                Ok(Value::Null)
            }
        }

        let (display, root) = (display(), Temp::new());
        let hubs = Arc::new(Hubs::new());
        let rec = recorders(&root, hubs.clone());
        let sent = Arc::new(AtomicUsize::new(0));
        let make: MakeInput = Arc::new(|| Box::new(NoInput));
        let streams = Streams::new(Arc::new(SystemClock), Arc::new(HostMedia), Arc::new(Sink(sent.clone())), make).with_hubs(hubs);
        let mut find = lookup(&display);
        let stream = streams.call("stream_start", &json!({"whip_url": "http://127.0.0.1:8889/sim/whip"}), &mut find).expect("stream_start");
        assert_eq!(stream["shared"], false);
        let started = rec.call("record_start", &json!({}), &mut find).expect("record_start");
        assert_eq!(started["shared_encoder"], true, "{started}");
        let frames0 = display.frames_sent();
        wait_until("two seconds of frames", || display.frames_sent() - frames0 >= u64::from(FPS) * 2);
        let id = id_of(&started);
        let m: Manifest = serde_json::from_value(rec.call("record_stop", &json!({"id": id}), &mut find).unwrap()).unwrap();
        // The recorder's rotation watch (#1344) connects too, and reads no frames.
        assert_eq!(display.rotating(), 1, "one rotation watch");
        assert_eq!(display.connections() - display.rotating(), 1, "the display was read once for both consumers");
        check_files(&root.0.join("recordings/emulator-5554").join(&id), &m);
        assert!(sent.load(Ordering::SeqCst) > 0, "the stream got units too");
        streams.call("stream_stop", &json!({"stream_id": stream["stream_id"]}), &mut find).expect("stream_stop");
    }

    #[test]
    fn a_marker_is_found_by_the_track_reader_at_its_time_while_the_take_runs() {
        let (display, root) = (display(), Temp::new());
        let rec = recorders(&root, Arc::new(Hubs::new()));
        let mut find = lookup(&display);
        let id = id_of(&rec.call("record_start", &json!({}), &mut find).expect("record_start"));
        let t = rec.call("record_mark", &json!({"id": id, "label": "here"}), &mut find).expect("mark")["t_ns"].as_i64().unwrap();
        let events = root.0.join("recordings/emulator-5554").join(&id).join("events.jsonl");
        let row = TrackReader::open(&events).unwrap().row_at(t).unwrap().expect("a row at the marker");
        assert_eq!(row.parse::<sim_recording::recording::events::Event>().unwrap().args["label"], "here");
        rec.call("record_stop", &json!({"id": id}), &mut find).expect("record_stop");
    }
}

// ---------------------------------------------------------------------------------------------
// The owner (#1064): one process records a device, the others talk to it.

mod owners {
    use sim_recording::recording::queue::Limits;
    use sim_recording::recording::{Clock as ManifestClock, Device as ManifestDevice, Video};

    use super::*;

    /// A finished recording of `device` with `bytes` of video in it.
    fn seed(rig: &Rig, bytes: usize, keep: bool, video: VideoState, unix_s: u64) -> String {
        let device = ManifestDevice { id: "pixel".into(), name: "pixel".into(), platform: Some(Platform::Android), ..Default::default() };
        let clock = ManifestClock::start("CLOCK_MONOTONIC", 1_000, unix_s * 1_000_000_000);
        let r = rig.rec.store.create(device, Origin { kind: OriginKind::Manual, reason: None }, clock).unwrap();
        let id = r.manifest.id.clone();
        std::fs::create_dir_all(r.dir.join("video")).unwrap();
        std::fs::write(r.dir.join("video/seg-0.m4s"), vec![0u8; bytes]).unwrap();
        rig.rec
            .store
            .update("pixel", &id, |m| {
                m.state = State::Complete;
                m.keep = keep;
                m.video = Some(Video { state: video, codec: "h264".into(), ..Video::default() });
            })
            .unwrap();
        id
    }

    fn limited(rig: &Rig, limits: Limits) -> Arc<Recorders> {
        Recorders::with_limits(
            rig.root.0.join("recordings"),
            rig.clock.clone(),
            rig.media.clone(),
            Arc::new(Hubs::new()),
            Arc::new(devices),
            Ok(limits),
        )
    }

    fn exists(rig: &Rig, id: &str) -> bool {
        rig.dir("pixel", id).is_dir()
    }

    #[cfg(unix)]
    #[test]
    fn two_starts_on_one_device_from_two_processes_make_one_owner_one_client_and_one_encoder() {
        let a = Rig::new();
        let b_media = Arc::new(CountingMedia::default());
        let b = a.other_with(b_media.clone(), a.clock.clone());
        let first = a.start(json!({}));
        let second = b.call("record_start", &json!({}), &mut devices).expect("the client's start");
        assert_eq!(a.rec.takes().len(), 2, "both takes run in the owner");
        assert!(b.takes().is_empty(), "the client holds none");
        assert_eq!(second["shared_encoder"], true, "the owner's second take shares the owner's one encoder subscription");
        assert_eq!(a.media.runs.load(Ordering::SeqCst), 1, "one encode");
        assert_eq!(b_media.runs.load(Ordering::SeqCst), 0, "the client never opened an encoder");
        let info = owner::find(&a.rec.store, "pixel").expect("owner.json with its lock held");
        assert_eq!(info.pid, std::process::id());
        // Beside owner.json, or (a long temporary directory, as on macOS) a short name in the temporary directory.
        let socket = info.socket.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        assert!(socket == "owner.sock" || socket.starts_with("simee-owner-"), "{socket}");
        // The client reads the owner's takes, and stops them there.
        let status = b.call("record_status", &json!({"device": "pixel"}), &mut devices).unwrap();
        assert_eq!(status["takes"].as_array().map(Vec::len), Some(2), "{status}");
        for started in [&first, &second] {
            assert_eq!(b.call("record_stop", &json!({"id": id_of(started)}), &mut devices).unwrap()["state"], "complete");
        }
        assert!(owner::find(&a.rec.store, "pixel").is_none(), "the last take released the owner lock");
        assert!(!a.dir("pixel", "owner.json").exists());
        // The next starter, in the client's process, becomes the owner.
        let third = b.call("record_start", &json!({}), &mut devices).unwrap();
        assert_eq!(b.takes().len(), 1);
        assert_eq!(owner::find(&a.rec.store, "pixel").map(|i| i.pid), Some(std::process::id()));
        b.call("record_stop", &json!({"id": id_of(&third)}), &mut devices).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_probe_holding_the_lock_beside_a_dead_owners_file_never_makes_the_dead_owner_a_client() {
        let rig = Rig::new();
        let dir = rig.root.0.join("recordings/pixel");
        std::fs::create_dir_all(&dir).unwrap();
        let stale = owner::Info { pid: 2_000_000_000, started_unix_ms: 1, socket: dir.join("owner.sock"), build: "old".into() };
        std::fs::write(dir.join("owner.json"), serde_json::to_vec(&stale).unwrap()).unwrap();
        // What `find` does for a moment, held while the starter asks.
        let probe = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("owner.lock")).unwrap();
        probe.try_lock_shared().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(ms(150));
            drop(probe);
        });
        match owner::acquire(&rig.rec.store, "pixel").unwrap() {
            owner::Role::Owner(guard) => assert_eq!(guard.info().pid, std::process::id()),
            owner::Role::Client(info) => panic!("a dead owner's file was taken for an owner: {info:?}"),
        }
        release.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_start_that_reaches_a_process_that_let_go_of_the_device_takes_the_lock_again_first() {
        let rig = Rig::new();
        let Role::Owner(guard) = owner::acquire(&rig.rec.store, "pixel").unwrap() else { panic!("the first asker owns") };
        let socket = guard.info().socket.clone();
        rig.rec.own("pixel", guard).unwrap();
        // A client that connected while this process owned the device.
        let mut client = crate::Client::connect(&socket).expect("connects");
        // The last take ended and the lock went, as `release_if_idle` does, with the server still answering.
        let released = rig.rec.owned().remove("pixel").expect("owned");
        std::mem::forget(released._server);
        drop(released._guard);
        assert!(owner::find(&rig.rec.store, "pixel").is_none());
        assert!(rig.rec.in_owner("pixel", "record_start", &json!({}), &mut devices).is_none(), "not ours: nothing runs");
        let started = client.call("record_start", &json!({})).expect("the socket's start asks again who owns the device");
        let live = owner::find(&rig.rec.store, "pixel").expect("the take runs under an owner lock");
        assert_eq!(live.pid, std::process::id());
        rig.call("record_stop", json!({"id": id_of(&started)})).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn letting_go_of_an_idle_device_checks_takes_and_calls_under_one_hold_of_the_registry() {
        let rig = Rig::new();
        let Role::Owner(guard) = owner::acquire(&rig.rec.store, "pixel").unwrap() else { panic!("the first asker owns") };
        rig.rec.own("pixel", guard).unwrap();
        // A start that finds the registry locked is mid-claim. While the takes are being read, it
        // must not be able to claim the device and then lose the lock to a stale answer.
        let takes = rig.rec.takes();
        std::thread::scope(|s| {
            let release = s.spawn(|| rig.rec.release_if_idle("pixel"));
            wait_until("the release to hold the registry while it reads the takes", || rig.rec.owned.try_lock().is_err());
            drop(takes);
            release.join().unwrap();
        });
        assert!(owner::find(&rig.rec.store, "pixel").is_none(), "idle: let go");
    }

    #[cfg(unix)]
    #[test]
    fn a_dead_owners_file_behind_a_lock_a_new_owner_just_took_is_not_an_answer() {
        let rig = Rig::new();
        let dir = rig.root.0.join("recordings/pixel");
        std::fs::create_dir_all(&dir).unwrap();
        let stale = owner::Info { pid: 2_000_000_000, started_unix_ms: 1, socket: dir.join("owner.sock"), build: "old".into() };
        std::fs::write(dir.join("owner.json"), serde_json::to_vec(&stale).unwrap()).unwrap();
        // The new owner has the lock and hasn't replaced the file yet.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("owner.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(owner::find(&rig.rec.store, "pixel"), None, "the dead owner's info");
    }

    #[cfg(unix)]
    #[test]
    fn a_call_to_an_owner_of_another_build_is_refused_before_it_runs() {
        let rig = Rig::new();
        let socket = rig.root.0.join("o.sock");
        let handler: Arc<owner::Handler> = Arc::new(|m, _| match m {
            owner::IDENTITY => Ok(json!({"build": "0.0.0+other"})),
            _ => panic!("`{m}` ran on an owner of another build"),
        });
        let _server = owner::serve(&socket, handler).unwrap();
        let info = owner::Info { pid: std::process::id(), started_unix_ms: 1, socket, build: "0.0.0+other".into() };
        let err = owner::call(&info, "record_status", &json!({})).unwrap_err();
        assert!(err.contains("another") || err.contains("not this process's"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn an_owner_json_nobody_holds_the_lock_behind_is_ignored() {
        let rig = Rig::new();
        std::fs::create_dir_all(rig.root.0.join("recordings/pixel")).unwrap();
        let stale =
            owner::Info { pid: 4_000_000, started_unix_ms: 1, socket: rig.root.0.join("recordings/pixel/owner.sock"), build: "old".into() };
        std::fs::write(rig.root.0.join("recordings/pixel/owner.json"), serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(owner::find(&rig.rec.store, "pixel").is_none(), "no lock holder");
        let started = rig.start(json!({}));
        let live = owner::find(&rig.rec.store, "pixel").expect("the starter wrote its own");
        assert_eq!((live.pid, live.build == crate::forward::build()), (std::process::id(), true));
        rig.call("record_stop", json!({"id": id_of(&started)})).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_killed_owner_leaves_a_partial_take_after_recover_and_the_next_starter_owns() {
        let rig = Rig::new();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "record::tests::a_child_recorder_for_the_crash_test", "--nocapture", "--test-threads=1"])
            .env("SIMEE_RECORD_CHILD_ROOT", rig.root.0.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(Child)
            .expect("child");
        let id_file = rig.root.0.join("id.txt");
        wait_until("the child to record", || id_file.exists());
        let id = std::fs::read_to_string(&id_file).unwrap();
        assert!(rig.rec.store.recover("pixel").unwrap().owner_live, "a live owner's recordings are left alone");
        assert_eq!(rig.manifest(&id).state, State::Recording);
        child.0.kill().expect("SIGKILL");
        child.0.wait().expect("reaped");
        let recovery = rig.rec.store.recover("pixel").unwrap();
        assert!(!recovery.owner_live && recovery.partial == [id.clone()], "{recovery:?}: the lock was released and the take is partial");
        assert_eq!(rig.manifest(&id).state, State::Partial);
        let started = rig.start(json!({}));
        assert_eq!(owner::find(&rig.rec.store, "pixel").map(|i| i.pid), Some(std::process::id()), "the next starter is the owner");
        rig.call("record_stop", json!({"id": id_of(&started)})).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_holders_token_renews_a_take_owned_elsewhere() {
        let a = Rig::new();
        let b = a.other();
        let started = b.call("record_start", &json!({"lease_s": 10}), &mut devices).unwrap();
        let (id, token) = (id_of(&started), started["lease_token"].as_str().unwrap().to_owned());
        assert_eq!(a.rec.takes().len(), 0, "b was first: it owns the take");
        // A poller at 1 Hz reads the device and the id, neither of which renews, for three leases.
        let poller = a.other();
        for _ in 0..30 {
            a.clock.advance(Duration::from_secs(1));
            poller.call("record_status", &json!({"device": "pixel"}), &mut devices).unwrap();
            if b.take(&id).is_some() {
                poller.call("record_status", &json!({"id": id}), &mut devices).ok();
            }
        }
        assert!(b.take(&id).is_none(), "three leases of polling kept nothing alive");
        let manifest = a.manifest(&id);
        assert!(manifest.warnings.iter().any(|w| w.starts_with("lease_lapsed")), "{:?}", manifest.warnings);
        // The holder's renewals, through the owner, do.
        let started = b.call("record_start", &json!({"lease_s": 10}), &mut devices).unwrap();
        let (id, token2) = (id_of(&started), started["lease_token"].as_str().unwrap().to_owned());
        assert_ne!(token, token2);
        for _ in 0..3 {
            a.clock.advance(Duration::from_secs(8));
            poller.call("record_status", &json!({"id": id, "lease_token": token2}), &mut devices).unwrap();
        }
        assert!(b.take(&id).is_some(), "24 s on a 10 s lease, renewed by its holder through the owner");
        assert!(
            poller.call("record_status", &json!({"id": id, "lease_token": "wrong"}), &mut devices).unwrap_err().contains("lease_token")
        );
        b.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn manifest_writes_from_three_processes_racing_all_land() {
        let a = Rig::new();
        let (b, c) = (a.other(), a.other());
        let id = id_of(&a.start(json!({})));
        std::thread::scope(|s| {
            // The owner's own state changes (a marker rewrites the manifest) ...
            s.spawn(|| {
                for n in 0..20 {
                    a.call("record_mark", json!({"id": id, "label": format!("m{n}")})).unwrap();
                }
            });
            // ... a keep toggle from a client ...
            s.spawn(|| {
                for n in 0..20 {
                    b.call("recording", &json!({"id": id, "keep": n % 2 == 1}), &mut devices).unwrap();
                }
            });
            // ... and an attach-like change from a third process.
            s.spawn(|| {
                for n in 0..20 {
                    c.store.update("pixel", &id, |m| m.warnings.push(format!("attached-{n}"))).unwrap();
                }
            });
        });
        let m = a.manifest(&id);
        assert_eq!(m.markers, 20, "every marker landed");
        assert!(m.keep, "the last keep toggle (true) landed");
        assert_eq!(m.warnings.iter().filter(|w| w.starts_with("attached-")).count(), 20, "every attach landed: {:?}", m.warnings);
        a.rec.stop_all();
    }

    #[test]
    fn quota_prunes_only_unkept_oldest_first_and_never_a_running_take() {
        let rig = Rig::new();
        let oldest = seed(&rig, 1_500, false, VideoState::Webm, 1_795_000_000);
        let pinned = seed(&rig, 1_500, true, VideoState::Webm, 1_795_000_010);
        let newer = seed(&rig, 1_500, false, VideoState::Webm, 1_795_000_020);
        // One byte over: the oldest unkept recording is enough.
        let total = sim_recording::recording::queue::used(&rig.rec.store.usage(None).unwrap());
        let rec = limited(&rig, Limits { quota: total - 1, backlog: 1 << 30 });
        let started = rec.call("record_start", &json!({}), &mut devices).expect("room is made");
        assert!(!exists(&rig, &oldest), "the oldest unkept went");
        assert!(exists(&rig, &pinned) && exists(&rig, &newer), "a pinned one stays, and so does a newer one that wasn't needed");
        // Over again with the take running: the take can't be pruned, the pinned one is never touched.
        std::fs::write(rig.dir("pixel", &id_of(&started)).join("big"), vec![0u8; 4_000]).unwrap();
        let err = rec.call("record_start", &json!({}), &mut devices).unwrap_err();
        assert!(
            err.starts_with("quota: ") && err.contains(" KiB of ") && err.ends_with("; delete a recording or raise SIMEE_RECORDINGS_QUOTA"),
            "{err}"
        );
        assert!(!exists(&rig, &newer), "it tried the unkept one that was left");
        assert!(exists(&rig, &pinned) && rec.take(&id_of(&started)).is_some(), "neither a pinned recording nor a running one was pruned");
        rec.stop_all();
    }

    #[test]
    fn a_take_over_quota_with_nothing_to_prune_is_refused_naming_the_numbers_and_leaves_nothing() {
        let rig = Rig::new();
        let rec = limited(&rig, Limits { quota: 2_048, backlog: 1 << 30 });
        let pinned = seed(&rig, 3_072, true, VideoState::Webm, 1_795_000_000);
        let recordings = || {
            let names = std::fs::read_dir(rig.root.0.join("recordings/pixel")).unwrap().map(|e| e.unwrap().file_name());
            names.filter(|n| n.to_string_lossy().starts_with("rec-")).count()
        };
        let before = recordings();
        let err = rec.call("record_start", &json!({}), &mut devices).unwrap_err();
        assert!(err.starts_with("quota: 3.") || err.starts_with("quota: 4."), "{err}");
        assert!(err.ends_with(" KiB of 2.0 KiB; delete a recording or raise SIMEE_RECORDINGS_QUOTA"), "{err}");
        assert!(exists(&rig, &pinned), "a kept recording is never deleted on its own");
        assert_eq!(recordings(), before, "no recording directory was left");
        assert!(owner::find(&rig.rec.store, "pixel").is_none(), "a refused start doesn't leave its process the owner");
        // Unpinning it lets the next start make room.
        rec.call("recording", &json!({"id": pinned, "keep": false}), &mut devices).unwrap();
        let started = rec.call("record_start", &json!({}), &mut devices).expect("the unpinned one is pruned");
        assert!(!exists(&rig, &pinned));
        rec.call("record_stop", &json!({"id": id_of(&started)}), &mut devices).unwrap();
    }

    #[test]
    fn too_much_video_waiting_for_the_transcode_refuses_a_take_with_the_backlog_message() {
        let rig = Rig::new();
        let rec = limited(&rig, Limits { quota: 1 << 30, backlog: 4_096 });
        seed(&rig, 3_000, true, VideoState::Segments, 1_795_000_000);
        assert!(rec.call("record_start", &json!({}), &mut devices).is_ok(), "one is under the ceiling");
        rec.stop_all();
        seed(&rig, 3_000, true, VideoState::Transcoding, 1_795_000_010);
        let err = rec.call("record_start", &json!({}), &mut devices).unwrap_err();
        assert!(
            err.starts_with("transcode backlog: 3 recordings (") && err.ends_with("waiting; the worker runs at background priority"),
            "{err}"
        );
    }

    #[test]
    fn a_bad_quota_variable_is_said_not_ignored() {
        let rig = Rig::new();
        let rec = Recorders::with_limits(
            rig.root.0.join("recordings"),
            rig.clock.clone(),
            rig.media.clone(),
            Arc::new(Hubs::new()),
            Arc::new(devices),
            sim_recording::recording::queue::Limits::from_var(Some("lots")),
        );
        let err = rec.call("record_start", &json!({}), &mut devices).unwrap_err();
        assert!(err.starts_with("SIMEE_RECORDINGS_QUOTA: "), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn an_event_dispatched_in_another_process_lands_in_the_owners_events_with_a_time_on_the_shared_clock() {
        let a = Rig::new();
        let b = a.other();
        let id = id_of(&a.start(json!({})));
        let take = a.rec.take(&id).unwrap();
        let before = sim_hostclock::mono_ns();
        for n in 0..3 {
            let fed = b.feed(
                "pixel",
                "events",
                sim_hostclock::mono_ns(),
                json!({"track": "input", "type": "tap", "src": "api", "args": {"n": n}}),
            );
            assert_eq!(fed, Fed::Queued, "b is no owner: its line goes to a's queue");
        }
        let after = sim_hostclock::mono_ns();
        let path = a.dir("pixel", &id).join("events.jsonl");
        let read = || {
            std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .collect::<Vec<_>>()
        };
        wait_until("the events to reach the file", || {
            take.flush_events();
            read().len() == 3
        });
        let rows = read();
        for (n, row) in rows.iter().enumerate() {
            let t = row["t"].as_u64().unwrap();
            assert!(t >= before - take.origin_mono_ns && t <= after - take.origin_mono_ns, "t {t} is mono_ns minus the recording's origin");
            assert_eq!((row["type"].as_str(), row["args"]["n"].as_u64()), (Some("tap"), Some(n as u64)));
        }
        let line = std::fs::read_to_string(&path).unwrap();
        assert!(line.lines().all(|l| l.starts_with("{\"t\":")), "t is the first key: {line}");
        // A process with no owner to reach feeds nothing.
        a.call("record_stop", json!({"id": id})).unwrap();
        std::thread::sleep(OWNER_TTL + ms(50));
        assert_eq!(b.feed("pixel", "events", sim_hostclock::mono_ns(), json!({})), Fed::NoRecorder);
    }

    #[cfg(unix)]
    #[test]
    fn a_feed_that_lost_lines_leaves_gap_in_the_takes_warnings_and_a_bad_track_is_refused() {
        let a = Rig::new();
        let b = a.other();
        let id = id_of(&a.start(json!({})));
        let info = owner::find(&a.rec.store, "pixel").unwrap();
        let sent = owner::call(
            &info,
            FEED,
            &json!({"device": "pixel", "track": "events", "mono_ns": sim_hostclock::mono_ns(), "line": {"type": "tap"}, "dropped": 7}),
        )
        .unwrap();
        assert_eq!(sent, json!({"fed": 1}));
        let err = owner::call(&info, FEED, &json!({"device": "pixel", "track": "logs", "mono_ns": 1, "line": {}})).unwrap_err();
        assert!(err.contains("isn't fed to recordings"), "{err}");
        assert!(owner::call(&info, FEED, &json!({"device": "pixel", "track": "events", "mono_ns": 1, "line": 3})).is_err());
        assert!(
            owner::call(&info, "devices", &json!({})).unwrap_err().contains("isn't served on owner.sock"),
            "only the owner's methods are served"
        );
        for method in ["help", "form_factors"] {
            let err = owner::call(&info, method, &json!({})).unwrap_err();
            assert!(err.contains(&format!("`{method}` isn't served on owner.sock")), "{err}");
        }
        let stopped = b.call("record_stop", &json!({"id": id}), &mut devices).unwrap();
        assert!(stopped["warnings"].as_array().unwrap().iter().any(|w| w == "gap:events"), "{stopped}");
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_socket_is_private_to_its_user() {
        use std::os::unix::fs::PermissionsExt;
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        let info = owner::find(&rig.rec.store, "pixel").unwrap();
        assert_eq!(std::fs::metadata(&info.socket).unwrap().permissions().mode() & 0o077, 0, "no group or other access");
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert!(!info.socket.exists(), "the socket goes with the owner");
    }
}

/// The capture proxy's flows in a recording (#1044): through a real proxy's log (`record_flow`, the
/// path a completed flow takes) into a take's `network/flows.jsonl`.
mod flows {
    #![allow(clippy::unwrap_used)]

    use sim_netshape::proxy::{Flow as ProxyFlow, Proxy};

    use super::*;
    use crate::record::network::{line, tap_for};

    fn proxy(rig: &Rig, device: &str) -> (Proxy, PathBuf) {
        let dir = rig.root.0.join(format!("proxy-{device}"));
        std::fs::create_dir_all(&dir).unwrap();
        let px = Proxy::start(dir.join("p.conf")).unwrap();
        px.set_observer(Some(tap_for(device, &rig.rec)));
        (px, dir)
    }

    /// A flow that began `at_ns` after the recording's origin and ran `millis`.
    fn flow(take: &Take, at_ns: i128, millis: u64, url: &str) -> ProxyFlow {
        let mut f = ProxyFlow::connection("GET", "api.test", 443);
        f.started_mono_ns = u64::try_from(i128::from(take.origin_mono_ns) + at_ns).unwrap();
        f.millis = millis;
        f.url = Some(url.into());
        f.status = Some(200);
        f.bytes_down = 10;
        f.request_headers = vec![("authorization".into(), "Bearer s3cr3t-token".into()), (":method".into(), "GET".into())];
        f.inspect = Some("decrypted".into());
        f
    }

    fn rows(rig: &Rig, id: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(rig.dir("pixel", id).join("network/flows.jsonl")).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn a_completed_flow_lands_at_its_start_on_the_recording_clock_and_the_export_reads_it() {
        let rig = Rig::new();
        let (px, _dir) = proxy(&rig, "pixel");
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        let before = take.now_ns();
        px.record_flow(flow(&take, i128::from(before), 250, "https://api.test/v1?api_key=s3cr3t-key"));
        let after = take.now_ns();
        px.record_flow(flow(&take, i128::from(after) + 1_000_000_000, 40, "https://api.test/v2"));
        rig.call("record_stop", json!({"id": id})).unwrap();
        let got = rows(&rig, &id);
        assert_eq!(got.len(), 2);
        let (t, end) = (got[0]["t"].as_u64().unwrap(), got[0]["end"].as_u64().unwrap());
        assert!((before..=before + 1_000_000).contains(&t), "t {t} is the start, within 1 ms of the host stamp {before}");
        assert_eq!(end - t, 250_000_000, "end is the start plus the flow's duration");
        assert_eq!((got[0]["method"].as_str(), got[0]["status"].as_u64(), got[0]["bytes_in"].as_u64()), (Some("GET"), Some(200), Some(10)));
        assert_eq!(got[0]["headers"], json!({"authorization": "Bearer s3cr3t-token"}), "pseudo-headers are the method already");
        assert!(got[0].get("clipped").is_none() && got[0].get("dur_ns").is_none() && got[0].get("inspected").is_none());
        assert!(
            std::fs::read_to_string(rig.dir("pixel", &id).join("network/flows.jsonl")).unwrap().lines().all(|l| l.starts_with("{\"t\":"))
        );
        let m = rig.manifest(&id);
        let track = m.tracks.network.unwrap();
        assert_eq!(
            (track.file.as_str(), track.count, track.bodies, track.kind.as_deref()),
            ("network/flows.jsonl", 2, false, Some("inspect"))
        );
        // What the readers do with it: redacted by default, and a HAR export of the same file.
        let events = rig.call("recording_events", json!({"id": id, "track": "network"})).unwrap();
        let text = events.to_string();
        assert!(!text.contains("s3cr3t") && events["rows"].as_array().unwrap().len() == 2, "{text}");
        let har = rig.root.0.join("out.har");
        let out = rig.call("recording_export", json!({"id": id, "format": "har", "path": har.to_str().unwrap()})).unwrap();
        assert_eq!(out["entries"].as_u64(), Some(2), "{out}");
        assert!(!std::fs::read_to_string(&har).unwrap().contains("s3cr3t"));
        let range = json!({"id": id, "format": "har", "path": har.to_str().unwrap(), "range": {"from_ns": t + 100_000_000, "to_ns": t + 200_000_000}});
        let cut = rig.call("recording_export", range).unwrap();
        assert_eq!((cut["entries"].as_u64(), cut["clipped"].as_u64()), (Some(1), Some(1)), "a range keeps the flow that overlaps it");
    }

    /// The line written at the upgrade covers the handshake; the close adds one, with the same `seq`,
    /// whose duration and byte totals cover the socket (#3307).
    #[test]
    fn a_websocket_that_closes_gets_a_line_spanning_its_lifetime() {
        let rig = Rig::new();
        let (px, _dir) = proxy(&rig, "pixel");
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        let mut f = flow(&take, i128::from(take.now_ns()), 3, "wss://chat.test/socket");
        f.status = Some(101);
        f.ws_open = true;
        f.bytes_down = 0;
        px.record_flow(f);
        let seq = px.flows()[0].seq;
        let delta = sim_netshape::ws::Delta { keep: 1000, bytes_up: 70, bytes_down: 90, millis: 5000, closed: true, ..Default::default() };
        px.record_ws_news(seq, delta);
        rig.call("record_stop", json!({"id": id})).unwrap();
        let got = rows(&rig, &id);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!((got[0]["seq"].as_u64(), got[0].get("closed")), (Some(seq), None));
        assert_eq!(got[0]["end"].as_u64().unwrap() - got[0]["t"].as_u64().unwrap(), 3_000_000, "the handshake");
        assert_eq!((got[1]["seq"].as_u64(), got[1]["closed"].as_bool(), got[1]["t"].clone()), (Some(seq), Some(true), got[0]["t"].clone()));
        assert_eq!(got[1]["end"].as_u64().unwrap() - got[1]["t"].as_u64().unwrap(), 5_000_000_000, "the socket's lifetime");
        assert_eq!((got[1]["bytes_out"].as_u64(), got[1]["bytes_in"].as_u64()), (Some(70), Some(90)));
    }

    #[test]
    fn a_har_export_lists_a_closed_websocket_once_spanning_the_socket() {
        let rig = Rig::new();
        let (px, _dir) = proxy(&rig, "pixel");
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        let mut f = flow(&take, i128::from(take.now_ns()), 3, "wss://chat.test/socket");
        f.status = Some(101);
        f.ws_open = true;
        px.record_flow(f);
        px.record_flow(flow(&take, i128::from(take.now_ns()), 40, "https://api.test/plain"));
        let seq = px.flows()[0].seq;
        px.record_ws_news(seq, sim_netshape::ws::Delta { keep: 1000, millis: 5000, closed: true, ..Default::default() });
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert_eq!(rows(&rig, &id).len(), 3, "the track keeps both rows of the socket");
        let har = rig.root.0.join("ws.har");
        let out = rig.call("recording_export", json!({"id": id, "format": "har", "path": har.to_str().unwrap()})).unwrap();
        assert_eq!(out["entries"].as_u64(), Some(2), "{out}");
        let text = std::fs::read_to_string(&har).unwrap();
        let har: Value = serde_json::from_str(&text).unwrap();
        let ws: Vec<&Value> = har["log"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["request"]["url"].as_str() == Some("wss://chat.test/socket"))
            .collect();
        assert_eq!(ws.len(), 1, "{text}");
        assert!(ws[0]["time"].as_f64().unwrap() >= 5000.0, "spans the socket: {}", ws[0]["time"]);
    }

    #[test]
    fn rows_without_a_seq_pass_and_a_closed_row_replaces_its_open_one() {
        use crate::record::export::one_row_per_seq;
        let got = one_row_per_seq(vec![
            json!({"url": "a"}),
            json!({"seq": 1, "url": "ws"}),
            json!({"seq": 2, "url": "b"}),
            json!({"seq": 1, "url": "ws", "closed": true}),
            json!({"url": "a"}),
        ]);
        assert_eq!(got.iter().map(|r| r["url"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "ws", "b", "a"]);
        assert_eq!(got[1]["closed"], json!(true));
    }

    #[test]
    fn a_flow_that_began_before_the_recording_is_clipped_to_zero_and_one_that_ended_before_it_is_not_written() {
        let rig = Rig::new();
        let (px, _dir) = proxy(&rig, "pixel");
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        let now = i128::from(take.now_ns());
        // The host's monotonic clock may be young (a fresh Windows boot): spans are cut to fit before the origin.
        let before = i128::from(take.origin_mono_ns) / 2;
        let to_ms = |ns: i128| u64::try_from(ns / 1_000_000).unwrap();
        // Queued in order: when the spanning flow is written, the one before it has been seen.
        px.record_flow(flow(&take, -before, to_ms(before / 2), "https://api.test/before"));
        px.record_flow(flow(&take, -before, to_ms(before + 1_000_000_000), "https://api.test/spans"));
        rig.call("record_stop", json!({"id": id})).unwrap();
        let got = rows(&rig, &id);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0]["t"].as_i64(), got[0]["clipped"].as_bool()), (Some(0), Some(true)));
        let end = got[0]["end"].as_i64().unwrap();
        assert!((1_000_000_000 - 1_000_000..=1_000_000_000 + now as i64).contains(&end), "ended 1 s after the origin: {end}");
        assert_eq!(rig.manifest(&id).tracks.network.unwrap().count, 1);
    }

    #[test]
    fn a_flow_from_a_proxy_without_a_monotonic_stamp_is_placed_through_its_wall_start() {
        let mut f = ProxyFlow::connection("CONNECT", "host.test", 443);
        f.started_mono_ns = 0;
        f.started_ms = 10_000;
        let (mono, body) = line(&f, 50_000_000_000, 12_000);
        assert_eq!(mono, 48_000_000_000, "two seconds before now on both clocks");
        assert_eq!(body["url"], "host.test:443", "a tunnel has the target only");
        assert_eq!(body["inspected"], false);
    }

    #[test]
    fn nothing_is_written_or_copied_without_a_recorder_and_a_recorder_started_later_is_picked_up() {
        let rig = Rig::new();
        let (px, _dir) = proxy(&rig, "pixel");
        px.record_flow(ProxyFlow::connection("CONNECT", "a.test", 443));
        assert!(!rig.root.0.join("recordings/pixel").exists(), "no recording was made");
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        let mut late = flow(&take, i128::from(take.now_ns()), 5, "https://a.test/");
        late.inspect = None;
        px.record_flow(late);
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert_eq!(rows(&rig, &id).len(), 1);
        assert_eq!(rig.manifest(&id).tracks.network.unwrap().kind.as_deref(), Some("proxy"), "no flow was decrypted");
        // Another device's recorder gets none of it.
        let other = Rig::new();
        let (px2, _d) = proxy(&other, "iphone");
        let id2 = id_of(&other.start(json!({"device": "pixel"})));
        px2.record_flow(ProxyFlow::connection("CONNECT", "a.test", 443));
        std::thread::sleep(ms(100));
        other.call("record_stop", json!({"id": id2})).unwrap();
        assert!(rows(&other, &id2).is_empty() && other.manifest(&id2).tracks.network.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_proxy_in_another_process_feeds_the_owner_and_a_lost_line_is_a_gap() {
        let a = Rig::new();
        let b = a.other();
        let id = id_of(&a.start(json!({})));
        let take = a.rec.take(&id).unwrap();
        let dir = a.root.0.join("proxy-b");
        std::fs::create_dir_all(&dir).unwrap();
        let px = Proxy::start(dir.join("p.conf")).unwrap();
        px.set_observer(Some(tap_for("pixel", &b)));
        let before = take.now_ns();
        px.record_flow(flow(&take, i128::from(before), 20, "https://api.test/other"));
        wait_until("the flow to reach the owner", || rows(&a, &id).len() == 1);
        let t = rows(&a, &id)[0]["t"].as_u64().unwrap();
        assert!((before..=before + 1_000_000).contains(&t), "{t} vs {before}");
        let info = owner::find(&a.rec.store, "pixel").unwrap();
        let line = json!({"method": "GET", "url": "https://api.test/x", "dur_ns": 1});
        let fed = owner::call(
            &info,
            FEED,
            &json!({"device": "pixel", "track": "network", "mono_ns": take.origin_mono_ns, "line": line, "dropped": 3}),
        );
        assert_eq!(fed.unwrap(), json!({"fed": 1}));
        let stopped = b.call("record_stop", &json!({"id": id}), &mut devices).unwrap();
        assert!(stopped["warnings"].as_array().unwrap().iter().any(|w| w == "gap:network (3 flows lost)"), "{stopped}");
        assert_eq!(stopped["tracks"]["network"]["dropped"], 3, "{stopped}");
    }

    #[test]
    fn a_line_fed_after_the_take_finished_is_dropped_and_leaves_the_manifest_alone() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        let take = rig.rec.take(&id).unwrap();
        rig.call("record_stop", json!({"id": id})).unwrap();
        let done = rig.manifest(&id);
        assert!(done.tracks.network.is_none() && done.state == State::Complete);
        let before = std::fs::read_to_string(rig.dir("pixel", &id).join("events.jsonl")).unwrap_or_default();
        // The window between a feeder copying the take and `finish` closing its files, after it.
        take.feed("network", take.origin_mono_ns + 1, &json!({"dur_ns": 5, "method": "GET", "url": "u"})).unwrap();
        take.feed("events", take.origin_mono_ns + 1, &json!({"type": "tap"})).unwrap();
        assert!(!rig.dir("pixel", &id).join("network/flows.jsonl").exists(), "the track isn't reopened");
        assert_eq!(std::fs::read_to_string(rig.dir("pixel", &id).join("events.jsonl")).unwrap_or_default(), before);
        assert_eq!(rig.manifest(&id), done, "the manifest isn't rewritten after Complete");
    }

    /// A flow queue for `pixel` whose sends wait for the test: the owner is slow. Open the gate with one `()` per line.
    fn stuck_flows(rig: &Rig) -> std::sync::mpsc::Sender<()> {
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let feeder = feed::Feeder::new(
            64,
            Arc::new(move |_| {
                let _ = gate_rx.lock().unwrap().recv();
                Ok(())
            }),
        );
        rig.rec.feeders.lock().unwrap().insert(("pixel".into(), "network:local".into()), feeder);
        gate_tx
    }

    fn queue_flows(rig: &Rig, n: u64) {
        let feeder = rig.rec.feeders.lock().unwrap().get(&("pixel".to_owned(), "network:local".to_owned())).cloned().unwrap();
        for i in 0..n {
            feeder.push(feed::Line { mono_ns: i, body: json!({"method": "GET", "url": "u", "dur_ns": 1}) });
        }
    }

    #[test]
    fn flows_still_unsent_at_stop_are_counted_in_the_recording_and_other_takes_keep_theirs() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        let gate = stuck_flows(&rig);
        // One in flight and two queued behind it when the stop comes: all three are lost to the take.
        queue_flows(&rig, 3);
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        let warnings = stopped["warnings"].as_array().unwrap();
        assert!(warnings.iter().any(|w| w == "gap:network (3 flows lost)"), "{stopped}");
        assert_eq!(rig.manifest(&id).tracks.network.unwrap().dropped, 3);
        // The queue wasn't emptied: a later line's wait is for its own position only.
        let feeder = rig.rec.feeders.lock().unwrap().get(&("pixel".to_owned(), "network:local".to_owned())).cloned().unwrap();
        assert_eq!(feeder.len(), 2, "the stop discarded nothing");
        for _ in 0..3 {
            let _ = gate.send(());
        }
    }

    #[test]
    fn stop_all_drains_every_take_at_once() {
        let rig = Rig::new();
        let ids = [id_of(&rig.start(json!({}))), id_of(&rig.start(json!({})))];
        let gate = stuck_flows(&rig);
        queue_flows(&rig, 2);
        let feeder = rig.rec.feeders.lock().unwrap().get(&("pixel".to_owned(), "network:local".to_owned())).cloned().unwrap();
        rig.rec.stop_all();
        // Each take waits the full DRAIN for a stuck owner, on its own thread: both waited at once,
        // not one after the other (which would take twice as long).
        assert_eq!(feeder.peak_drains(), 2, "the takes drained one at a time");
        for id in &ids {
            assert_eq!(rig.manifest(id).tracks.network.unwrap().dropped, 2, "{id}");
        }
        for _ in 0..2 {
            let _ = gate.send(());
        }
    }
}

/// The events track's hook (#1041): what the dispatcher writes for a call on a recorded device.
mod events_hook {
    #![allow(clippy::unwrap_used)]

    use super::events::{self, Note, track_of};
    use super::*;

    fn rows(rig: &Rig, id: &str) -> Vec<Value> {
        std::fs::read_to_string(rig.dir("pixel", id).join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Runs `method` as the dispatcher does: stamped before, written after.
    fn call(rig: &Rig, method: &str, p: Value, ok: bool, took: Duration) -> Option<u64> {
        let started = rig.rec.begin_call(method)?;
        std::thread::sleep(took);
        rig.rec.end_call(&mut devices, method, &p, started, ok);
        Some(started)
    }

    #[test]
    fn methods_go_to_the_track_of_their_kind_and_reads_to_none() {
        for (method, track) in [
            ("tap", "input"),
            ("swipe", "input"),
            ("touch", "input"),
            ("key", "input"),
            ("type", "input"),
            ("button", "input"),
            ("rotary", "input"),
            ("watch_gesture", "input"),
            ("rotate", "device"),
            ("fold", "device"),
            ("boot", "device"),
            ("shutdown", "device"),
            ("appearance", "device"),
            ("location", "device"),
            ("network_shape", "device"),
            ("keyboard_language", "device"),
            ("keyboard_layout", "device"),
            ("locale", "device"),
            ("launch", "app"),
            ("terminate", "app"),
            ("install", "app"),
            ("uninstall", "app"),
            ("open_url", "app"),
        ] {
            assert_eq!(track_of(method), Some(track), "{method}");
        }
        for method in ["screen", "screenshot", "devices", "apps", "record_start", "perf_series", "stream_start", "logs", "info"] {
            assert_eq!(track_of(method), None, "{method} isn't an event");
        }
    }

    #[test]
    fn input_calls_on_a_recorded_device_become_rows_with_their_span_and_outcome() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        let t0 = sim_hostclock::mono_ns();
        call(&rig, "tap", json!({"device": "pixel", "platform": "android", "x": 10, "y": 20}), true, Duration::ZERO).unwrap();
        call(&rig, "swipe", json!({"device": "pixel", "x1": 1, "y1": 2, "x2": 3, "y2": 4}), true, ms(20)).unwrap();
        call(&rig, "rotate", json!({"device": "pixel", "rotation": 90}), false, Duration::ZERO).unwrap();
        call(&rig, "launch", json!({"device": "pixel", "bundle_id": "com.example"}), true, Duration::ZERO).unwrap();
        rig.call("record_stop", json!({"id": id})).unwrap();
        let rows = rows(&rig, &id);
        let seen: Vec<(&str, &str)> = rows.iter().map(|r| (r["track"].as_str().unwrap(), r["type"].as_str().unwrap())).collect();
        assert_eq!(seen, [("input", "tap"), ("input", "swipe"), ("device", "rotate"), ("app", "launch")]);
        assert_eq!(rows[0]["args"], json!({"device": "pixel", "x": 10, "y": 20}), "args are raw, less the platform");
        assert_eq!((rows[0]["src"].as_str(), rows[0]["ok"].as_bool()), (Some("api"), Some(true)));
        assert!(rows[1]["d"].as_u64().unwrap() >= 20_000_000, "a swipe is a range: {}", rows[1]);
        assert_eq!(rows[2]["ok"], false, "a failed call says so");
        let t: Vec<i64> = rows.iter().map(|r| r["t"].as_i64().unwrap()).collect();
        assert!(t.windows(2).all(|w| w[0] <= w[1]) && t[0] >= 0, "{t:?}");
        // The clock is the recording's: t is nanoseconds since its origin on the host's clock.
        let origin = rig.manifest(&id).clock.origin_mono_ns;
        assert!(u64::try_from(t[0]).unwrap() + origin >= t0, "stamped at the call's start");
        let m = rig.manifest(&id);
        assert_eq!(m.tracks.events.map(|e| e.count), Some(4));
    }

    #[test]
    fn no_recorder_means_no_stamp_no_lookup_and_no_file() {
        let rig = Rig::new();
        assert_eq!(rig.rec.begin_call("tap"), None);
        assert!(!rig.rec.any_recorder());
        // A recorded device elsewhere on the host opens the gate, a read still doesn't write.
        let id = id_of(&rig.start(json!({})));
        assert_eq!(rig.rec.begin_call("screen"), None, "a read is never an event");
        assert!(rig.rec.begin_call("tap").is_some());
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert!(rows(&rig, &id).is_empty(), "nothing was written without a hooked call");
        // After the stop the answer lapses with its cache.
        std::thread::sleep(OWNER_TTL + ms(50));
        assert!(!rig.rec.any_recorder());
        assert_eq!(rig.rec.begin_call("tap"), None);
    }

    #[test]
    fn the_gate_asks_the_device_only_when_a_recorder_exists() {
        let rig = Rig::new();
        let asked = AtomicUsize::new(0);
        let mut counting = |p: &Value, s: bool| {
            asked.fetch_add(1, Ordering::SeqCst);
            devices(p, s)
        };
        if let Some(started) = rig.rec.begin_call("tap") {
            rig.rec.end_call(&mut counting, "tap", &json!({}), started, true);
        }
        assert_eq!(asked.load(Ordering::SeqCst), 0, "no recorder: no lookup");
    }

    #[test]
    fn events_land_on_the_recorded_device_only() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({"device": "pixel"})));
        call(&rig, "tap", json!({"device": "iphone", "x": 1, "y": 1}), true, Duration::ZERO).unwrap();
        call(&rig, "tap", json!({"device": "pixel", "x": 2, "y": 2}), true, Duration::ZERO).unwrap();
        rig.call("record_stop", json!({"id": id})).unwrap();
        let rows = rows(&rig, &id);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["args"]["x"], 2);
    }

    #[cfg(unix)]
    /// The owner shuts down while another process dispatches calls on its device: the calls keep
    /// returning, nothing panics, the lines sent before are in `events.jsonl` and those after are
    /// counted as dropped.
    #[test]
    fn an_owner_that_goes_away_mid_run_loses_later_lines_as_counted_drops_and_never_stops_a_call() {
        owner_goes_away_mid_run(false);
    }

    #[cfg(unix)]
    /// The same when the owner crashes: its `owner.json` and socket stay behind, and a send is
    /// refused rather than finding no file.
    #[test]
    fn an_owner_that_crashes_mid_run_loses_later_lines_as_counted_drops_and_never_stops_a_call() {
        owner_goes_away_mid_run(true);
    }

    #[cfg(unix)]
    fn owner_goes_away_mid_run(crash: bool) {
        let a = Rig::new();
        let b = a.other();
        let id = id_of(&a.start(json!({})));
        // Dispatches `tap` from b's registry as its dispatcher does; how long the hook held the call.
        let tap = |x: u64| {
            let began = Instant::now();
            let started = b.begin_call("tap").expect("b sees a's recorder");
            b.end_call(&mut devices, "tap", &json!({"device": "pixel", "x": x, "y": 1}), started, true);
            began.elapsed()
        };
        for x in 0..3 {
            tap(x);
        }
        // The events file is flushed once a recording second; the test flushes it itself.
        let take = a.rec.take(&id).unwrap();
        wait_until("b's lines to reach a's events", || {
            take.flush_events();
            rows(&a, &id).len() == 3
        });
        assert_eq!(b.feed("pixel", "events", sim_hostclock::mono_ns(), json!({"type": "probe"})), Fed::Queued);
        wait_until("the probe to reach a's events", || {
            take.flush_events();
            rows(&a, &id).len() == 4
        });
        // b remembers who owns the device for `OWNER_TTL`, so it keeps sending to a for a moment
        // after a goes. Its caches' clock is held from here: however slow the host, that moment
        // lasts until the test moves the clock on.
        let held = sim_hostclock::mono_ns();
        b.cache_clock.store(held, Ordering::SeqCst);
        assert!(b.any_recorder() && b.records("pixel"), "b sees a's recorder");
        // a stops answering, its take running on. A clean shutdown (dropping `Owned`) releases the
        // lock and deletes `owner.json` and the socket; a crash leaves both files behind, with
        // nobody listening on the socket.
        let owned = a.rec.owned().remove("pixel").expect("a owned pixel");
        let info = owned._guard.info().clone();
        drop(owned);
        if crash {
            let dir = a.rec.store.device_dir("pixel").expect("pixel's directory");
            std::fs::write(dir.join("owner.json"), serde_json::to_vec(&info).unwrap()).unwrap();
            drop(std::os::unix::net::UnixListener::bind(&info.socket).expect("a socket left behind"));
            let refused = std::os::unix::net::UnixStream::connect(&info.socket).expect_err("nobody listens");
            assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
        }
        let feeder = b.feeders.lock().unwrap().get(&("pixel".to_owned(), "events".to_owned())).cloned().expect("b's events feeder");
        let mark = feeder.mark();
        // A refused owner is retried 5 times, 20 ms apart, not 25: the shape is the same, the wait a fifth.
        owner::test_hooks::CONNECT_ATTEMPTS.store(5, Ordering::SeqCst);
        for x in 10..13 {
            assert!(tap(x) < ms(100), "the hook never waits for the owner");
            if x == 10 {
                // A stalled host: the feeder's first send fails, after `owner::call`'s ~100 ms of
                // retries, before the next line. That failure must not forget b's route.
                std::thread::sleep(ms(700));
            }
        }
        assert_eq!(feeder.mark(), mark + 3, "b still routed the three lines to a");
        let settled = Instant::now();
        let lost = feeder.drain(mark + 3, settled + Duration::from_secs(10));
        assert!(settled.elapsed() < Duration::from_secs(9), "every send ended: none waits on a gone owner");
        assert_eq!(lost, 3, "the three lines sent after the owner left are counted as dropped");
        // The moment passes: with no owner left, b's calls still return and feed nothing.
        b.cache_clock.store(held + u64::try_from(OWNER_TTL.as_nanos()).unwrap(), Ordering::SeqCst);
        assert_eq!(b.begin_call("tap"), None, "nobody records the device any more");
        assert_eq!(b.feed("pixel", "events", sim_hostclock::mono_ns(), json!({})), Fed::NoRecorder);
        a.rec.stop_all();
        let rows = rows(&a, &id);
        let xs: Vec<u64> = rows.iter().filter(|r| r["type"] == "tap").map(|r| r["args"]["x"].as_u64().unwrap()).collect();
        assert_eq!(xs, [0, 1, 2], "the lines before the owner left are in events.jsonl, and only those");
    }

    #[test]
    fn typed_text_is_redacted_where_events_leave_and_a_direct_input_is_a_desktop_event() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        call(&rig, "type", json!({"device": "pixel", "text": "hunter2-password"}), true, Duration::ZERO).unwrap();
        let t = sim_hostclock::mono_ns();
        let note = Note { track: "input", kind: "tap", src: "desktop", args: json!({"x": 5, "y": 6}), t_ns: t, d_ns: 0, ok: None };
        assert_eq!(rig.rec.note("pixel", note), Fed::Local(1));
        let note = Note { track: "input", kind: "tap", src: "desktop", args: json!({}), t_ns: t, d_ns: 0, ok: None };
        assert_eq!(rig.rec.note("iphone", note), Fed::NoRecorder);
        rig.call("record_stop", json!({"id": id})).unwrap();
        let raw = std::fs::read_to_string(rig.dir("pixel", &id).join("events.jsonl")).unwrap();
        assert!(raw.contains("hunter2-password"), "the file keeps the raw row");
        let page = rig.call("recording_events", json!({"id": id, "track": "events"})).unwrap();
        let text = page.to_string();
        assert!(!text.contains("hunter2"), "typed text leaves redacted: {text}");
        let rows = rows(&rig, &id);
        assert_eq!((rows[1]["src"].as_str(), rows[1].get("ok")), (Some("desktop"), None));
    }

    #[test]
    fn as_source_names_the_front_end_and_restores_it() {
        let rig = Rig::new();
        let id = id_of(&rig.start(json!({})));
        super::super::as_source("mcp", || call(&rig, "tap", json!({"x": 1, "y": 1}), true, Duration::ZERO)).unwrap();
        call(&rig, "tap", json!({"x": 1, "y": 1}), true, Duration::ZERO).unwrap();
        rig.call("record_stop", json!({"id": id})).unwrap();
        let src: Vec<String> = rows(&rig, &id).iter().map(|r| r["src"].as_str().unwrap().to_owned()).collect();
        assert_eq!(src, ["mcp", "api"]);
    }

    #[test]
    fn a_recorder_that_starts_while_a_scan_is_out_is_not_overwritten_by_its_stale_no() {
        let rig = Rig::new();
        assert!(!rig.rec.any_recorder(), "cached: nobody records");
        // A recording starting here is seen at once, not after the cache's 250 ms.
        let id = id_of(&rig.start(json!({})));
        assert!(rig.rec.any_recorder());
        rig.call("record_stop", json!({"id": id})).unwrap();
        // The scan's store is conditional on the word it began with: an epoch bump in between fails it.
        let word = rig.rec.seen.load(Ordering::Acquire);
        rig.rec.recorder_started();
        let stale = events::pack(events::unpack(word).0, false, u64::MAX >> 9);
        assert!(rig.rec.seen.compare_exchange(word, stale, Ordering::AcqRel, Ordering::Acquire).is_err());
        assert_eq!(events::unpack(events::pack(7, true, 99)), (7, true, 99));
    }

    #[cfg(unix)]
    /// The dispatcher itself: a real `tap` on a fake running device, with a fake take on it.
    #[test]
    fn the_dispatcher_writes_the_event_of_a_real_call_and_nothing_for_a_read_or_another_device() {
        use sim_android::testing::fake_emulator;
        use sim_core::form_factor::FormFactor;

        let root = sim_core::scratch::Scratch::short("sa-ev");
        let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sdk).unwrap();
        std::fs::write(sdk.join("system.img"), b"s").unwrap();
        std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").unwrap();
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).unwrap();
        let _fake = fake_emulator(&android, "fold");
        let mut session = crate::methods::Session::with_android(android);

        let rig = Rig::new();
        let mut fold = |_: &Value, _: bool| Ok(target("fold", Platform::Android, DeviceState::Booted));
        let id = id_of(&rig.rec.call("record_start", &json!({}), &mut fold).unwrap());
        events::REGISTRY.with(|r| *r.borrow_mut() = Some(rig.rec.clone()));
        let call = |s: &mut crate::methods::Session, m: &str, p: Value| crate::methods::call(s, m, &p);
        call(&mut session, "tap", json!({"device": "fold", "x": 10, "y": 20})).unwrap();
        call(&mut session, "screen", json!({"device": "fold"})).unwrap();
        let failed = call(&mut session, "tap", json!({"device": "no-such-device", "x": 1, "y": 1}));
        assert!(failed.is_err());
        events::REGISTRY.with(|r| *r.borrow_mut() = None);
        rig.rec.call("record_stop", &json!({"id": id}), &mut fold).unwrap();
        let rows: Vec<Value> = std::fs::read_to_string(rig.dir("fold", &id).join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let seen: Vec<(&str, Option<bool>)> = rows.iter().map(|r| (r["type"].as_str().unwrap(), r["ok"].as_bool())).collect();
        assert_eq!(seen, [("tap", Some(true))], "the tap on the recorded device only: {rows:?}");
        assert_eq!(rows[0]["args"], json!({"device": "fold", "x": 10, "y": 20}));
    }
}

#[cfg(unix)]
/// A source whose lines the test writes; stopping it closes them.
pub(super) struct Fake {
    pub writer: Arc<Mutex<Option<std::io::PipeWriter>>>,
    pub stopped: Arc<AtomicBool>,
}

#[cfg(unix)]
impl Fake {
    pub fn write(&self, line: &str) {
        std::io::Write::write_all(self.writer.lock().unwrap().as_mut().expect("open"), format!("{line}\n").as_bytes()).unwrap();
    }
}

#[cfg(unix)]
/// Gives every take a logcat in epoch format; how many were started, and the last one.
pub(super) fn fake_sources(rec: &Recorders) -> (Arc<AtomicUsize>, Arc<Mutex<Option<Fake>>>) {
    let (started, last) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(None)));
    let (count, slot) = (started.clone(), last.clone());
    rec.set_log_sources(Arc::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        let (reader, writer) = std::io::pipe().unwrap();
        let writer = Arc::new(Mutex::new(Some(writer)));
        let stopped = Arc::new(AtomicBool::new(false));
        let (w, s) = (writer.clone(), stopped.clone());
        *slot.lock().unwrap() = Some(Fake { writer, stopped });
        Ok(vec![super::logs::LogSource {
            name: "logcat".into(),
            clock: "host-wall".into(),
            format: super::logs::Format::Logcat(sim_core::logline::LogcatFormat::Epoch),
            timebase: None,
            lines: Box::new(std::io::BufReader::new(reader)),
            stop: Box::new(move || {
                s.store(true, Ordering::SeqCst);
                w.lock().unwrap().take();
            }),
        }])
    }));
    (started, last)
}

#[cfg(unix)]
/// A logcat line in epoch format stamped now.
pub(super) fn epoch_now() -> String {
    let ns = wall_ns();
    format!("{}.{:06}", ns / 1_000_000_000, ns % 1_000_000_000 / 1_000)
}

/// The log tap in a take (#1042): a fake source's lines into `logs/<source>.jsonl` and the
/// manifest, and no source at all when the take asks for no logs.
#[cfg(unix)]
mod log_tap {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_takes_log_lines_land_in_its_logs_file_on_the_recording_clock_and_in_the_manifest() {
        let rig = Rig::new();
        let (started, fake) = fake_sources(&rig.rec);
        let id = id_of(&rig.start(json!({})));
        assert_eq!(started.load(Ordering::SeqCst), 1, "logs are on by default");
        let m = rig.manifest(&id);
        assert_eq!(m.tracks.logs.len(), 1, "the track is named while the take runs");
        let origin = m.clock.origin_mono_ns;
        let t0 = sim_hostclock::mono_ns();
        {
            let guard = fake.lock().unwrap();
            let fake = guard.as_ref().unwrap();
            let now = epoch_now();
            fake.write(&format!("{now}  10  11 E Crash: boom"));
            fake.write(&format!("{now}  10  11 E Crash: \tat Foo.bar(Foo.java:1)"));
            fake.write(&format!("{now}  10  12 I Net: login password=hunter2"));
        }
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        let t1 = sim_hostclock::mono_ns();
        assert!(fake.lock().unwrap().as_ref().unwrap().stopped.load(Ordering::SeqCst), "the stop ended the source");
        let raw = std::fs::read_to_string(rig.dir("pixel", &id).join("logs/logcat.jsonl")).unwrap();
        let rows: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(rows.len(), 2, "{raw}");
        assert!(raw.lines().all(|l| l.starts_with("{\"t\":")), "t is the first key: {raw}");
        assert_eq!((rows[0]["lvl"].as_str(), rows[0]["tag"].as_str()), (Some("E"), Some("Crash")));
        assert_eq!(rows[0]["msg"], "boom\n\tat Foo.bar(Foo.java:1)", "a multi-line message is one row");
        for row in &rows {
            let t = row["t"].as_u64().unwrap();
            // The wall stamp maps through the take's clock to within the logcat's microsecond.
            assert!(t + origin + 1_000_000 >= t0 && t + origin <= t1, "t {t} is in the take");
        }
        let track = &rig.manifest(&id).tracks.logs[0];
        assert_eq!(
            (track.source.as_str(), track.file.as_str(), track.count, track.clock.as_str()),
            ("logcat", "logs/logcat.jsonl", 2, "host-wall")
        );
        assert!(
            stopped["warnings"].as_array().is_none_or(|w| !w.iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("clock_")))),
            "{stopped}"
        );
        // The logs track reads back, redacted.
        let page = rig.call("recording_events", json!({"id": id, "track": "logs"})).unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 2, "{page}");
        assert!(!page.to_string().contains("hunter2"), "{page}");
    }

    #[test]
    fn a_take_without_logs_starts_no_source_and_has_no_logs_track() {
        let rig = Rig::new();
        let (started, _) = fake_sources(&rig.rec);
        let id = id_of(&rig.start(json!({"logs": false})));
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert!(rig.manifest(&id).tracks.logs.is_empty());
        assert!(!rig.dir("pixel", &id).join("logs").exists());
        let err = rig.call("record_start", json!({"logs": "yes"})).unwrap_err();
        assert!(err.contains("logs"), "{err}");
    }

    #[test]
    fn a_source_that_cannot_start_is_a_warning_not_a_failed_take() {
        let rig = Rig::new();
        rig.rec.set_log_sources(Arc::new(|_, _| Err("adb: not found".into())));
        let id = id_of(&rig.start(json!({})));
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        assert!(stopped["warnings"].as_array().unwrap().iter().any(|w| w == "error: logs: adb: not found"), "{stopped}");
    }
}

/// The guest clock pair in a take (#1043): read before the logs start, so guest-stamped lines map
/// through it; read again at `record_stop` and checked; kept in the manifest's `clock.guest`.
#[cfg(unix)]
mod guest_clock {
    #![allow(clippy::unwrap_used)]

    use std::collections::VecDeque;

    use sim_core::clock::{CLOCK_SKEW_GUEST, MonotonicPair};

    use super::*;

    const S: u64 = 1_000_000_000;

    /// Answers each read with the next of `pairs` (an error once they run out); how many reads,
    /// and for which platforms.
    fn fake_pairs(rec: &Recorders, pairs: Vec<Result<MonotonicPair, String>>) -> Arc<Mutex<Vec<Platform>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let queue = Mutex::new(VecDeque::from(pairs));
        let seen = asked.clone();
        rec.set_guest_pairs(Arc::new(move |_, platform| {
            seen.lock().unwrap().push(platform);
            queue.lock().unwrap().pop_front().unwrap_or_else(|| Err("no more pairs".into())).map(Some)
        }));
        asked
    }

    /// A logcat on the guest's monotonic clock, as Android's live source prints it.
    fn monotonic_source(rec: &Recorders) -> Arc<Mutex<Option<Fake>>> {
        let last = Arc::new(Mutex::new(None));
        let slot = last.clone();
        rec.set_log_sources(Arc::new(move |_, _| {
            let (reader, writer) = std::io::pipe().unwrap();
            let writer = Arc::new(Mutex::new(Some(writer)));
            let stopped = Arc::new(AtomicBool::new(false));
            let (w, s) = (writer.clone(), stopped.clone());
            *slot.lock().unwrap() = Some(Fake { writer, stopped });
            Ok(vec![super::logs::LogSource {
                name: "logcat".into(),
                clock: "guest-monotonic".into(),
                format: super::logs::Format::Logcat(sim_core::logline::LogcatFormat::Monotonic),
                timebase: None,
                lines: Box::new(std::io::BufReader::new(reader)),
                stop: Box::new(move || {
                    s.store(true, Ordering::SeqCst);
                    w.lock().unwrap().take();
                }),
            }])
        }));
        last
    }

    fn pair(guest_ns: u64, host_mono_ns: u64) -> MonotonicPair {
        MonotonicPair { guest_ns, host_mono_ns, bracket_ns: 2_000_000, reads: 8 }
    }

    fn warnings(v: &Value) -> Vec<String> {
        v["warnings"].as_array().map(|w| w.iter().filter_map(|w| w.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    }

    #[test]
    fn guest_stamped_lines_map_through_the_start_pair_and_both_pairs_are_kept() {
        let rig = Rig::new();
        // The guest's 100 s is the host's now: a line stamped 100 s + d was logged d after now.
        let host0 = sim_hostclock::mono_ns();
        let (start, stop) = (pair(100 * S, host0), pair(100 * S + 120 * S, host0 + 120 * S));
        let asked = fake_pairs(&rig.rec, vec![Ok(start), Ok(stop)]);
        let fake = monotonic_source(&rig.rec);
        let id = id_of(&rig.start(json!({})));
        assert_eq!(rig.manifest(&id).clock.guest.and_then(|g| g.monotonic_pair), Some(start), "kept while the take runs");
        let origin = rig.manifest(&id).clock.origin_mono_ns;
        // Stamped 1 s after the pair; the take began after it, so the row's `t` is 1 s less the gap.
        fake.lock().unwrap().as_ref().unwrap().write("   101.000000  10  11 I T: after the pair");
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        assert_eq!(*asked.lock().unwrap(), [Platform::Android, Platform::Android], "read at start and at stop");
        let raw = std::fs::read_to_string(rig.dir("pixel", &id).join("logs/logcat.jsonl")).unwrap();
        let row: Value = serde_json::from_str(raw.lines().next().expect("a row")).unwrap();
        assert_eq!(row["t"].as_u64().unwrap(), host0 + S - origin, "{raw}");
        assert_eq!(row["src_t"].as_u64().unwrap(), 101 * S);
        let guest = rig.manifest(&id).clock.guest.unwrap();
        assert_eq!((guest.monotonic_pair, guest.stop_pair), (Some(start), Some(stop)));
        let w = warnings(&stopped);
        assert!(!w.iter().any(|w| w.starts_with("clock_")), "the pairs agree: {w:?}");
    }

    #[test]
    fn pairs_that_disagree_over_a_minute_warn_clock_skew_guest() {
        let rig = Rig::new();
        let host0 = sim_hostclock::mono_ns();
        // Two minutes apart on the host, the guest 10 ms short: over 2 ms plus the brackets.
        let drifted = pair(100 * S + 120 * S - 10_000_000, host0 + 120 * S);
        fake_pairs(&rig.rec, vec![Ok(pair(100 * S, host0)), Ok(drifted)]);
        let id = id_of(&rig.start(json!({})));
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        assert!(warnings(&stopped).contains(&CLOCK_SKEW_GUEST.to_owned()), "{stopped}");
        assert_eq!(rig.manifest(&id).clock.guest.unwrap().stop_pair, Some(drifted));
    }

    #[test]
    fn a_stop_pair_that_never_answers_delays_the_stop_by_at_most_its_wait_and_keeps_the_take() {
        let rig = Rig::new();
        let host0 = sim_hostclock::mono_ns();
        let start = pair(100 * S, host0);
        // The second read (at stop) blocks until the test ends: a wedged adbd.
        let (release, wedged) = std::sync::mpsc::channel::<()>();
        let wedged = Mutex::new(wedged);
        let reads = Arc::new(AtomicUsize::new(0));
        let n = reads.clone();
        rig.rec.set_guest_pairs(Arc::new(move |_, _| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(Some(start));
            }
            let _ = wedged.lock().unwrap().recv();
            Err("released".into())
        }));
        let id = id_of(&rig.start(json!({})));
        let began = Instant::now();
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        let took = began.elapsed();
        assert!(took < STOP_PAIR_WAIT + Duration::from_secs(3), "the stop waited {took:?} on adb");
        assert_eq!(reads.load(Ordering::SeqCst), 2, "read at start and at stop");
        let w = warnings(&stopped);
        assert!(w.iter().any(|w| w.starts_with("error: guest clock at stop: no answer within 2 s")), "{w:?}");
        let m = rig.manifest(&id);
        assert!(!m.state.is_live(), "the take finished: {:?}", m.state);
        let guest = m.clock.guest.unwrap();
        assert_eq!((guest.monotonic_pair, guest.stop_pair), (Some(start), None), "the start pair is kept");
        drop(release);
    }

    #[test]
    fn a_pair_that_cannot_be_read_is_a_warning_and_no_pair_is_asked_at_stop() {
        let rig = Rig::new();
        let asked = fake_pairs(&rig.rec, vec![Err("adb: no device".into())]);
        let id = id_of(&rig.start(json!({})));
        let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
        assert!(warnings(&stopped).contains(&"error: guest clock: adb: no device".to_owned()), "{stopped}");
        assert_eq!(asked.lock().unwrap().len(), 1, "no start pair, so none at stop");
        assert_eq!(rig.manifest(&id).clock.guest, None);
    }
}

/// The audio tap in a take (#1057): a fake source's timestamped buffers into `audio/` and the
/// manifest, with a missing buffer left a gap; no source without `audio`; a source that can't
/// start refuses the take whole.
mod audio_tap {
    #![allow(clippy::unwrap_used)]

    use std::sync::mpsc::{Sender, channel};

    use sim_audio::stream::{Buffer, Item};
    use sim_recording::recording::audio::{self, IndexLine};

    use super::*;

    const RATE: u32 = 48_000;
    const BUF: usize = 512;

    type Feed = Arc<Mutex<Option<Sender<Item>>>>;

    /// Gives every take a source fed through the returned sender; how many were started.
    fn fake_audio(rec: &Recorders) -> (Arc<AtomicUsize>, Feed) {
        let (started, feed): (Arc<AtomicUsize>, Feed) = (Arc::default(), Arc::default());
        let (count, slot) = (started.clone(), feed.clone());
        rec.set_audio_sources(Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = channel();
            *slot.lock().unwrap() = Some(tx);
            let stop = slot.clone();
            Ok(super::super::audio::AudioSource {
                next: Box::new(move || Ok(rx.recv().ok())),
                stop: Box::new(move || drop(stop.lock().unwrap().take())),
            })
        }));
        (started, feed)
    }

    /// Waits until the host clock reads more than the 50 ms the tests put a buffer before the take's
    /// origin. Where the clock counts from the process's first read (Windows), a test that is the
    /// process's first reads a few ms at its start and `origin - 50 ms` would wrap below zero.
    fn clock_past_the_pre_roll() {
        wait_until("the host clock to pass 50 ms", || sim_hostclock::mono_ns() > 50_000_000);
    }

    fn buffer(t_mono_ns: u64, value: i16) -> Buffer {
        Buffer { t_mono_ns, sample_rate: RATE, pcm: vec![value; BUF * 2], discontinuity: false }
    }

    #[test]
    fn a_takes_audio_lands_in_segments_on_the_recording_clock_with_gaps_kept() {
        clock_past_the_pre_roll();
        let rig = Rig::new();
        let (started, feed) = fake_audio(&rig.rec);
        let answer = rig.start(json!({"audio": true}));
        assert_eq!(answer["audio"], true);
        let id = id_of(&answer);
        assert_eq!(started.load(Ordering::SeqCst), 1);
        let origin = rig.manifest(&id).clock.origin_mono_ns;
        let step = audio::frames_to_ns(BUF as u64, RATE);
        let t0 = origin + 100_000_000;
        {
            let guard = feed.lock().unwrap();
            let tx = guard.as_ref().unwrap();
            // Before the take: dropped. Then three buffers, one missing, two more.
            tx.send(buffer(origin - 50_000_000, 9).into()).unwrap();
            for i in [0u64, 1, 2, 4, 5] {
                tx.send(buffer(t0 + i * step, 1000 + i as i16).into()).unwrap();
            }
        }
        wait_until("the first buffer to name the track", || rig.manifest(&id).audio.is_some());
        let stopped: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
        assert!(feed.lock().unwrap().is_none(), "the stop ended the source");
        let track = stopped.audio.expect("an audio track");
        assert_eq!((track.state, track.codec.as_str(), track.sample_rate), (VideoState::Segments, "pcm", Some(RATE)));
        let dir = rig.dir("pixel", &id);
        let lines = audio::read_index(&dir).unwrap();
        assert_eq!(
            lines,
            vec![
                IndexLine { seq: 0, t_ns: 100_000_000, samples: 3 * BUF as u64, rate: RATE },
                IndexLine { seq: 1, t_ns: 100_000_000 + 4 * step, samples: 2 * BUF as u64, rate: RATE },
            ]
        );
        assert_eq!(audio::gaps(&lines).len(), 1, "the missing buffer is a gap, not silence");
        let first = std::fs::read(dir.join("audio").join(audio::segment_file(0))).unwrap();
        assert_eq!(first.len(), 3 * BUF * audio::FRAME_BYTES);
        assert_eq!(i16::from_le_bytes([first[0], first[1]]), 1000);
        assert!(stopped.warnings.iter().all(|w| !w.contains("audio")), "{:?}", stopped.warnings);
    }

    /// Review of #1057: a tap rebuilt at 44.1 kHz mid-take is a segment of its own at that rate,
    /// not a failed take and not 44.1 kHz samples labeled 48 kHz.
    #[test]
    fn a_rate_change_mid_take_is_a_segment_at_its_own_rate() {
        let rig = Rig::new();
        let (_, feed) = fake_audio(&rig.rec);
        let id = id_of(&rig.start(json!({"audio": true})));
        let origin = rig.manifest(&id).clock.origin_mono_ns;
        {
            let guard = feed.lock().unwrap();
            let tx = guard.as_ref().unwrap();
            tx.send(Buffer { t_mono_ns: origin + 100_000_000, sample_rate: RATE, pcm: vec![1; 480 * 2], discontinuity: false }.into())
                .unwrap();
            // #3144: the rebuild's mark has no samples and writes nothing.
            tx.send(Item::RebuildBegan { t_mono_ns: origin + 105_000_000 }).unwrap();
            tx.send(Buffer { t_mono_ns: origin + 110_000_000, sample_rate: 44_100, pcm: vec![2; 441 * 2], discontinuity: true }.into())
                .unwrap();
        }
        wait_until("the first buffer to name the track", || rig.manifest(&id).audio.is_some());
        let stopped: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
        assert!(stopped.warnings.iter().all(|w| !w.contains("audio")), "{:?}", stopped.warnings);
        assert_eq!(stopped.audio.and_then(|a| a.sample_rate), Some(RATE), "the manifest names the first rate");
        let lines = audio::read_index(&rig.dir("pixel", &id)).unwrap();
        assert_eq!(
            lines,
            vec![
                IndexLine { seq: 0, t_ns: 100_000_000, samples: 480, rate: RATE },
                IndexLine { seq: 1, t_ns: 110_000_000, samples: 441, rate: 44_100 },
            ]
        );
    }

    #[test]
    fn no_audio_asked_starts_no_source_and_a_source_that_cannot_start_refuses_the_take() {
        let rig = Rig::new();
        let (started, _) = fake_audio(&rig.rec);
        let id = id_of(&rig.start(json!({})));
        rig.call("record_stop", json!({"id": id})).unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert!(rig.manifest(&id).audio.is_none());
        assert!(!rig.dir("pixel", &id).join("audio").exists());
        assert!(rig.call("record_start", json!({"audio": "yes"})).unwrap_err().contains("audio"));

        rig.rec.set_audio_sources(Arc::new(|_, _| Err("audio capture needs macOS 14.2 or later".into())));
        let err = rig.call("record_start", json!({"audio": true})).unwrap_err();
        assert_eq!(err, "audio: audio capture needs macOS 14.2 or later");
        let all = rig.call("recordings", json!({})).unwrap();
        assert_eq!(all["recordings"].as_array().map(Vec::len), Some(1), "the refused take left nothing: {all}");
    }

    /// #1058: an Android device's emu tee into `audio/`: each ring record at its own stamp on the
    /// recording clock, one from before the take dropped, a gap emu marks starting a segment, and
    /// what was written before the stop still landing.
    #[cfg(unix)]
    #[test]
    fn an_android_tee_lands_in_segments_on_the_recording_clock() {
        use sim_android::audio::{AudioTee, TeeHold};
        use sim_core::audio_tee::{Layout, SLOT_HEADER_LEN, Writer};
        clock_past_the_pre_roll();
        let rig = Rig::new();
        let path = rig.root.0.join("audio-1-tee.ring");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let mut w = Writer::create(file, Layout { slots: 64, slot_len: (SLOT_HEADER_LEN + BUF * audio::FRAME_BYTES) as u32 }).unwrap();
        let ring = path.clone();
        rig.rec.set_audio_sources(Arc::new(move |_, _| {
            // Port 0: no console, so letting go of the hold fails quietly.
            let tee = AudioTee::open(&ring, TeeHold::new(0, "rec-test"))?;
            Ok(super::super::audio::tee_source(tee, std::time::Duration::from_millis(1)))
        }));
        let id = id_of(&rig.start(json!({"audio": true})));
        let origin = rig.manifest(&id).clock.origin_mono_ns;
        let step = audio::frames_to_ns(BUF as u64, RATE);
        let t0 = origin + 100_000_000;
        w.push(origin - 50_000_000, RATE, &vec![9; BUF * 2]).unwrap();
        for i in 0..3u64 {
            w.push(t0 + i * step, RATE, &vec![1000 + i as i16; BUF * 2]).unwrap();
        }
        w.gap();
        w.push(t0 + 5 * step, RATE, &vec![7; BUF * 2]).unwrap();
        wait_until("the first buffer to name the track", || rig.manifest(&id).audio.is_some());
        let stopped: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
        assert!(stopped.warnings.iter().all(|w| !w.contains("audio")), "{:?}", stopped.warnings);
        assert_eq!(stopped.audio.and_then(|a| a.sample_rate), Some(RATE));
        let dir = rig.dir("pixel", &id);
        assert_eq!(
            audio::read_index(&dir).unwrap(),
            vec![
                IndexLine { seq: 0, t_ns: 100_000_000, samples: 3 * BUF as u64, rate: RATE },
                IndexLine { seq: 1, t_ns: 100_000_000 + 5 * step, samples: BUF as u64, rate: RATE },
            ]
        );
        let first = std::fs::read(dir.join("audio").join(audio::segment_file(0))).unwrap();
        assert_eq!(i16::from_le_bytes([first[0], first[1]]), 1000);
    }

    #[test]
    fn a_source_that_fails_mid_take_is_a_warning_and_keeps_what_it_wrote() {
        let rig = Rig::new();
        let sent = Arc::new(AtomicUsize::new(0));
        let n = sent.clone();
        rig.rec.set_audio_sources(Arc::new(move |_, _| {
            let n = n.clone();
            let origin = Arc::new(AtomicU64::new(0));
            Ok(super::super::audio::AudioSource {
                next: Box::new(move || {
                    if origin.load(Ordering::SeqCst) == 0 {
                        origin.store(sim_hostclock::mono_ns(), Ordering::SeqCst);
                    }
                    match n.fetch_add(1, Ordering::SeqCst) {
                        0 => Ok(Some(buffer(origin.load(Ordering::SeqCst), 7).into())),
                        _ => Err("the audio helper's stream ended in a record".into()),
                    }
                }),
                stop: Box::new(|| {}),
            })
        }));
        let id = id_of(&rig.start(json!({"audio": true})));
        let stopped: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
        assert!(
            stopped.warnings.iter().any(|w| w == "error: audio: the audio helper's stream ended in a record"),
            "{:?}",
            stopped.warnings
        );
        assert_eq!(stopped.audio.and_then(|a| a.sample_rate), Some(RATE));
        assert_eq!(audio::read_index(&rig.dir("pixel", &id)).unwrap().len(), 1);
    }
}
