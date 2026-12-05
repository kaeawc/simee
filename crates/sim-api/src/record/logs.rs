//! The log tap (#1042; design: docs/design/record-playback.md, "The files" and "One clock"): a
//! [`LogSource`] (a device's `adb logcat` or `log stream`, a fake in tests) read on a thread of
//! its own into a bounded in-memory staging queue, and drained by the recorder into
//! `logs/<source>.jsonl` with each line's own stamp mapped onto the recording clock.
//!
//! The reader never waits for the disk: a slow writer makes the staging queue drop its oldest
//! lines, and the drain reports them as `gap:logs`. The parsing, the joining of multi-line
//! messages, the 2 s skew rule and the queue are `sim_core::logline`'s; this module runs them.
//! Which live sources a device has (and starting them) is #1043's: until then the recorder is
//! given none, and tests give it fakes.

use std::io::BufRead;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sim_core::clock::Timebase;
use sim_core::logline::{self, Clocks, Joiner, LogLine, LogcatFormat, STAGING_BYTES, Staging};
use sim_core::recording::LogTrack;
use sim_core::recording::track::TrackSink;

use sim_core::platform::Platform;

/// How a source prints its lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `adb logcat -v threadtime,monotonic,usec` (or `epoch`).
    Logcat(LogcatFormat),
    /// `log stream --style ndjson`.
    Ndjson,
    /// `log stream --style compact`, for a runtime with no ndjson: local time, so the host's
    /// offset east of UTC in seconds.
    Compact { utc_offset_s: i64 },
}

/// One running log source of a device.
pub struct LogSource {
    /// The file's name: `logs/<name>.jsonl` (`logcat`, `unified-log`).
    pub name: String,
    /// The clock its own stamps are on, as the manifest names it (`guest-monotonic`, `host-wall`,
    /// `host-ticks`).
    pub clock: String,
    pub format: Format,
    /// Apple's `mach_timebase_info`, for a source stamped in host ticks.
    pub timebase: Option<Timebase>,
    /// Its output, a line at a time; the end of it ends the tap.
    pub lines: Box<dyn BufRead + Send>,
    /// Ends the source (stops its process), so that `lines` ends.
    pub stop: Box<dyn FnOnce() + Send>,
}

/// What starts a device's log sources (by its id and platform) when a recording wants its logs.
pub type LogSources = dyn Fn(&str, Platform) -> Result<Vec<LogSource>, String> + Send + Sync;

/// No live source yet (#1043): a recording's logs track stays empty.
pub(crate) fn no_sources(_: &str, _: Platform) -> Result<Vec<LogSource>, String> {
    Ok(Vec::new())
}

/// How long a stopping tap waits for its reader to see the end of its source.
pub(super) const STOP_WAIT: Duration = Duration::from_secs(1);

/// What one drain wrote.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Drained {
    /// Lines appended to the sink.
    pub written: u64,
    /// The warnings the lines raised (`clock_skew:logcat`, `gap:logs`...), each once.
    pub warnings: Vec<String>,
}

/// One source being read: its reader thread and the staging queue between it and the drain.
pub(super) struct Tap {
    pub name: String,
    pub clock: String,
    timebase: Option<Timebase>,
    /// The host's sleep since boot, read once when the tap started.
    continuous_offset_ns: u64,
    staging: Arc<Mutex<Staging>>,
    /// Set by the reader when its source ended.
    done: Arc<(Mutex<bool>, Condvar)>,
    reader: Option<JoinHandle<()>>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Tap {
    /// Starts reading `source`; each line is staged with its arrival on `mono`.
    pub fn start(source: LogSource, mono: fn() -> u64) -> Result<Tap, String> {
        Tap::with_staging(source, mono, STAGING_BYTES)
    }

    pub fn with_staging(source: LogSource, mono: fn() -> u64, cap_bytes: usize) -> Result<Tap, String> {
        let LogSource { name, clock, format, timebase, lines, stop } = source;
        let staging = Arc::new(Mutex::new(Staging::new(cap_bytes)));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let (into, flag) = (staging.clone(), done.clone());
        let reader = std::thread::Builder::new()
            .name(format!("simee-record-log-{name}"))
            .spawn(move || {
                read(lines, format, |line| locked(&into).push(line, mono()));
                *locked(&flag.0) = true;
                flag.1.notify_all();
            })
            .map_err(|e| format!("logs: {name}: {e}"))?;
        Ok(Tap {
            name,
            clock,
            timebase,
            continuous_offset_ns: sim_hostclock::continuous_offset_ns(),
            staging,
            done,
            reader: Some(reader),
            stop: Some(stop),
        })
    }

    /// Appends what is staged to `sink`, in time order, on the recording clock (`origin_mono_ns`
    /// its zero). A line from before the origin isn't the recording's. `wall` and `guest` map
    /// the lines' own stamps.
    pub fn drain(
        &self,
        sink: &mut dyn TrackSink,
        origin_mono_ns: u64,
        wall: &sim_core::clock::ClockMap,
        guest: &sim_core::clock::GuestClock,
    ) -> Drained {
        let staged = locked(&self.staging).drain();
        let clocks = Clocks { wall, guest, timebase: self.timebase, continuous_offset_ns: self.continuous_offset_ns };
        let mut out = Drained::default();
        let mut warn = |w: &str| {
            if !out.warnings.iter().any(|seen| seen == w) {
                out.warnings.push(w.to_owned());
            }
        };
        if let Some((gap, _)) = staged.gap {
            warn(gap);
        }
        let mut rows: Vec<(u64, LogLine)> = Vec::with_capacity(staged.lines.len());
        for (line, arrival) in staged.lines {
            let (mono, warning) = logline::map_stamp(&line, &clocks, arrival);
            if let Some(w) = warning {
                warn(w);
            }
            if let Some(t) = mono.checked_sub(origin_mono_ns) {
                rows.push((t, line));
            }
        }
        // Stamps mapped and stamps on arrival can cross: each batch goes down in time order.
        rows.sort_by_key(|(t, _)| *t);
        for (t, line) in rows {
            let Ok(bytes) = serde_json::to_vec(&line.row(t)) else { continue };
            sink.append(i64::try_from(t).unwrap_or(i64::MAX), &bytes);
            out.written += 1;
        }
        out
    }

    /// Stops the source and waits up to `wait` for its reader to see the end; a reader that
    /// doesn't is left to end on its own (its lines are no longer drained).
    pub fn stop(&mut self, wait: Duration) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
        let deadline = Instant::now() + wait;
        let mut done = locked(&self.done.0);
        while !*done {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
            done = self.done.1.wait_timeout(done, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        let ended = *done;
        drop(done);
        if ended && let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    /// The manifest's entry for this source with `count` lines.
    pub fn track(&self, count: u64) -> LogTrack {
        LogTrack { source: self.name.clone(), file: file(&self.name), count, clock: self.clock.clone() }
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

/// `logs/<name>.jsonl`.
pub(super) fn file(name: &str) -> String {
    format!("logs/{name}.jsonl")
}

/// Reads `lines` to their end in `format`, handing each complete message to `stage`. Logcat's
/// multi-line messages are joined; a compact-style message's continuation lines (printed without
/// a header) are appended to it. A line that parses as nothing else is skipped.
pub(super) fn read(mut lines: Box<dyn BufRead + Send>, format: Format, mut stage: impl FnMut(LogLine)) {
    let mut joiner = Joiner::default();
    let mut pending: Option<LogLine> = None;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match lines.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim_end_matches(['\r', '\n']);
        match format {
            Format::Logcat(fmt) => {
                if let Some(done) = logline::parse_logcat(text, fmt).and_then(|l| joiner.push(l)) {
                    stage(done);
                }
            }
            Format::Ndjson => {
                if let Some(line) = logline::parse_unified_ndjson(text) {
                    stage(line);
                }
            }
            Format::Compact { utc_offset_s } => match logline::parse_unified_compact(text, utc_offset_s) {
                Some(line) => {
                    if let Some(done) = pending.replace(line) {
                        stage(done);
                    }
                }
                None => {
                    if let Some(p) = pending.as_mut() {
                        p.msg.push('\n');
                        p.msg.push_str(text);
                    }
                }
            },
        }
    }
    if let Some(last) = joiner.flush().or(pending) {
        stage(last);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::Cursor;

    use sim_core::clock::{ClockMap, GuestClock, MonotonicPair, Snapshot};
    use sim_core::recording::track::RingSink;

    use super::*;

    const S: u64 = 1_000_000_000;

    fn lines(text: &str) -> Box<dyn BufRead + Send> {
        Box::new(Cursor::new(text.as_bytes().to_vec()))
    }

    fn collect(text: &str, format: Format) -> Vec<LogLine> {
        let mut out = Vec::new();
        read(lines(text), format, |l| out.push(l));
        out
    }

    #[test]
    fn logcat_joins_a_multi_line_message_and_skips_banners() {
        let text = "--------- beginning of main\n\
                    100.000001  10  11 E Crash: java.lang.IllegalStateException\n\
                    100.000001  10  11 E Crash: \tat Foo.bar(Foo.java:1)\n\
                    100.000002  10  11 I Other: next\n";
        let got = collect(text, Format::Logcat(LogcatFormat::Monotonic));
        let msgs: Vec<&str> = got.iter().map(|l| l.msg.as_str()).collect();
        assert_eq!(msgs, ["java.lang.IllegalStateException\n\tat Foo.bar(Foo.java:1)", "next"], "the last message is flushed at the end");
    }

    #[test]
    fn compact_continuation_lines_join_their_message_and_the_header_is_skipped() {
        let text = "Timestamp               Ty Process[PID:TID]\n\
                    2026-11-29 14:36:19.571 E  MyApp[7:a] first line\n\
                    second line\n\
                    2026-11-29 14:36:19.600 Df MyApp[7:a] next\n";
        let got = collect(text, Format::Compact { utc_offset_s: 0 });
        let msgs: Vec<&str> = got.iter().map(|l| l.msg.as_str()).collect();
        assert_eq!(msgs, ["first line\nsecond line", "next"]);
    }

    #[test]
    fn ndjson_lines_are_read_one_object_each() {
        let text = "{\"timestamp\":\"2026-11-26 09:58:57.000000+0000\",\"processID\":1,\"messageType\":\"Error\",\"eventMessage\":\"a\"}\nnot json\n";
        let got = collect(text, Format::Ndjson);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].lvl, got[0].msg.as_str()), ('E', "a"));
    }

    fn source(text: &str, format: Format) -> (LogSource, Arc<std::sync::atomic::AtomicBool>) {
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stopped.clone();
        let source = LogSource {
            name: "logcat".into(),
            clock: "guest-monotonic".into(),
            format,
            timebase: None,
            lines: lines(text),
            stop: Box::new(move || flag.store(true, std::sync::atomic::Ordering::SeqCst)),
        };
        (source, stopped)
    }

    fn wait_done(tap: &Tap) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !*locked(&tap.done.0) {
            assert!(Instant::now() < deadline, "the reader ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn rows(sink: &RingSink) -> Vec<serde_json::Value> {
        sink.iter().map(|(_, l)| serde_json::from_slice(l).unwrap()).collect()
    }

    #[test]
    fn a_burst_is_staged_without_a_drain_and_the_oldest_lines_go_with_a_gap_warning() {
        // 100k lines read with nothing draining: the reader reaches the end of its source anyway.
        let mut text = String::new();
        for n in 0..100_000 {
            text.push_str(&format!("{}.000000  10  11 I Burst: line {n}\n", 100 + n));
        }
        let (src, _) = source(&text, Format::Logcat(LogcatFormat::Monotonic));
        let tap = Tap::with_staging(src, || 7 * S, 64 << 10).unwrap();
        wait_done(&tap);
        let mut sink = RingSink::new(Duration::from_secs(3600), usize::MAX);
        let drained = tap.drain(&mut sink, 0, &ClockMap::new(Snapshot { mono_ns: 0, unix_ns: 0 }), &GuestClock::default());
        assert!(drained.written > 0 && drained.written < 100_000, "{}", drained.written);
        assert!(drained.warnings.contains(&"gap:logs".to_owned()), "{:?}", drained.warnings);
        let last = rows(&sink).last().cloned().unwrap();
        assert_eq!(last["msg"], "line 99999", "the newest lines are the ones kept");
    }

    #[test]
    fn stamps_map_through_the_guest_pair_and_lines_before_the_origin_are_left_out() {
        // The guest's 1000 s is the host's 5000 s; the recording began at host 5000.5 s.
        let text = "1000.000000  10  11 I T: before\n1001.000000  10  11 I T: after\n1001.000000  10  11 W T: other\n";
        let (src, stopped) = source(text, Format::Logcat(LogcatFormat::Monotonic));
        let tap = Tap::start(src, || 5001 * S).unwrap();
        wait_done(&tap);
        let guest = GuestClock {
            monotonic_pair: Some(MonotonicPair { guest_ns: 1000 * S, host_mono_ns: 5000 * S, bracket_ns: 1_000, reads: 8 }),
            ..GuestClock::default()
        };
        let mut sink = RingSink::new(Duration::from_secs(3600), usize::MAX);
        let wall = ClockMap::new(Snapshot { mono_ns: 0, unix_ns: 0 });
        let drained = tap.drain(&mut sink, 5000 * S + S / 2, &wall, &guest);
        assert_eq!(drained, Drained { written: 2, warnings: vec![] });
        let rows = rows(&sink);
        assert_eq!(rows[0], serde_json::json!({"t": S / 2, "src_t": 1001 * S, "lvl": "I", "tag": "T", "pid": 10, "msg": "after"}));
        assert_eq!(rows[1]["lvl"], "W");
        let mut tap = tap;
        tap.stop(STOP_WAIT);
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst), "stopping a tap stops its source");
        assert_eq!(
            tap.track(2),
            LogTrack { source: "logcat".into(), file: "logs/logcat.jsonl".into(), count: 2, clock: "guest-monotonic".into() }
        );
    }

    #[test]
    fn an_unmapped_stamp_is_written_on_arrival_with_a_warning() {
        let (src, _) = source("1.000000  10  11 I T: no pair yet\n", Format::Logcat(LogcatFormat::Monotonic));
        let tap = Tap::start(src, || 42 * S).unwrap();
        wait_done(&tap);
        let mut sink = RingSink::new(Duration::from_secs(3600), usize::MAX);
        let drained = tap.drain(&mut sink, 40 * S, &ClockMap::new(Snapshot { mono_ns: 0, unix_ns: 0 }), &GuestClock::default());
        assert_eq!(drained.warnings, ["clock_unmapped:logcat"]);
        assert_eq!(rows(&sink)[0]["t"], 2 * S, "stamped when it was read");
    }
}
