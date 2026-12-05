//! Log lines for a recording (docs/design/record-playback.md, "The files" and "One clock"):
//! `adb logcat -v threadtime,monotonic,usec` (or `epoch`) and `log stream --style ndjson` (or
//! `compact`, for a runtime without ndjson) parsed into [`LogLine`]s, multi-line messages joined, each line's own stamp mapped onto the recording
//! clock, and the bounded queue the tap stages lines in. Pure: the caller spawns the processes
//! and reads the clocks. A line that doesn't parse is skipped, never a panic.

use std::collections::VecDeque;

use serde::Serialize;
use serde_json::Value;

use crate::clock::{ClockMap, GuestClock, Timebase};

/// `|mapped - arrival|` above this stamps the line on arrival and raises a skew warning.
pub const SKEW_NS: u64 = 2_000_000_000;
/// The manifest warning for logcat lines stamped on arrival.
pub const CLOCK_SKEW_LOGCAT: &str = "clock_skew:logcat";
/// The same for the unified log.
pub const CLOCK_SKEW_UNIFIED: &str = "clock_skew:unified-log";
/// Lines were stamped on arrival because no mapping exists yet.
pub const CLOCK_UNMAPPED_LOGCAT: &str = "clock_unmapped:logcat";
pub const CLOCK_UNMAPPED_UNIFIED: &str = "clock_unmapped:unified-log";
/// The manifest warning for lines the staging queue dropped.
pub const GAP_LOGS: &str = "gap:logs";
/// The staging queue's size: a slow disk never blocks the reader.
pub const STAGING_BYTES: usize = 4 << 20;

/// What a logcat line's leading stamp is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogcatFormat {
    /// `-v threadtime,monotonic,usec`: the guest's `CLOCK_MONOTONIC`.
    Monotonic,
    /// `-v threadtime,epoch,usec`: the guest's wall clock, Unix seconds.
    Epoch,
}

/// A line's own stamp, in the source's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamp {
    /// Android guest `CLOCK_MONOTONIC`, ns.
    GuestMonotonic(u64),
    /// Wall time, Unix ns.
    Wall(u64),
    /// Host mach *continuous* time ticks (iOS `machTimestamp`; they count the host's sleep).
    HostTicks(u64),
}

/// Which source a line came from, for warnings and the file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Logcat,
    Unified,
}

/// One parsed line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub source: Source,
    /// `V D I W E F`; the unified log's `Default` is `I`.
    pub lvl: char,
    pub tag: String,
    pub pid: u32,
    pub tid: Option<u32>,
    pub msg: String,
    pub stamp: Stamp,
}

/// The `logs/<source>.jsonl` row, serialized from [`LogLine::row`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub t: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src_t: Option<u64>,
    pub lvl: String,
    pub tag: String,
    pub pid: u32,
    pub msg: String,
}

impl LogLine {
    /// The row at recording time `t`; `src_t` is the source's own stamp in ns (ticks as they came
    /// for the unified log's), kept so a mapping can be redone.
    pub fn row(&self, t: u64) -> Row {
        let src_t = match self.stamp {
            Stamp::GuestMonotonic(n) | Stamp::Wall(n) | Stamp::HostTicks(n) => Some(n),
        };
        Row { t, src_t, lvl: self.lvl.to_string(), tag: self.tag.clone(), pid: self.pid, msg: self.msg.clone() }
    }

    fn weight(&self) -> usize {
        self.tag.len() + self.msg.len() + 48
    }
}

/// `1234.567890` (or `1795000000.123456`) as ns: seconds, then up to nine fraction digits.
fn parse_seconds(s: &str) -> Option<u64> {
    let (secs, frac) = s.split_once('.').unwrap_or((s, ""));
    if secs.is_empty() || frac.len() > 9 || !secs.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac_ns: u64 = if frac.is_empty() { 0 } else { frac.parse::<u64>().ok()? * 10u64.pow(9 - u32::try_from(frac.len()).ok()?) };
    secs.parse::<u64>().ok()?.checked_mul(1_000_000_000)?.checked_add(frac_ns)
}

/// A logcat line: `<stamp> <pid> <tid> <P> <tag>: <message>`. `None` for the `--------- beginning
/// of` banners and anything else that isn't one.
pub fn parse_logcat(line: &str, fmt: LogcatFormat) -> Option<LogLine> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut rest = line.trim_start();
    let mut head = [""; 3];
    for h in &mut head {
        let end = rest.find(char::is_whitespace)?;
        *h = &rest[..end];
        rest = rest[end..].trim_start();
    }
    let ns = parse_seconds(head[0])?;
    let pid = head[1].parse().ok()?;
    let tid = head[2].parse().ok()?;
    let mut chars = rest.chars();
    let lvl = chars.next().filter(|c| "VDIWEFS".contains(*c))?;
    if !chars.next().is_some_and(char::is_whitespace) {
        return None;
    }
    let rest = chars.as_str().trim_start();
    let colon = rest.find(':')?;
    let msg = rest[colon + 1..].strip_prefix(' ').unwrap_or(&rest[colon + 1..]);
    let stamp = match fmt {
        LogcatFormat::Monotonic => Stamp::GuestMonotonic(ns),
        LogcatFormat::Epoch => Stamp::Wall(ns),
    };
    Some(LogLine { source: Source::Logcat, lvl, tag: rest[..colon].trim_end().to_owned(), pid, tid: Some(tid), msg: msg.to_owned(), stamp })
}

/// `2026-11-26 09:58:57.210123+0000` (`log`'s `timestamp`) as Unix ns.
pub(crate) fn parse_unified_wall(s: &str) -> Option<u64> {
    let (date, time) = s.split_once([' ', 'T'])?;
    let mut d = date.splitn(3, '-');
    let (y, m, day): (i64, i64, i64) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    let zone_at = time.find(['+', '-', 'Z']);
    let (clock, zone) = zone_at.map_or((time, ""), |i| time.split_at(i));
    let mut t = clock.splitn(3, ':');
    let (hh, mm): (i64, i64) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?);
    let ss = parse_seconds(t.next()?)?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 {
        return None;
    }
    let offset_s = match zone.as_bytes() {
        [] | [b'Z'] => 0,
        [sign @ (b'+' | b'-'), rest @ ..] if rest.len() == 4 || rest.len() == 5 => {
            let digits: String = rest.iter().filter(|b| **b != b':').map(|b| char::from(*b)).collect();
            let v: i64 = digits.parse().ok()?;
            let secs = (v / 100) * 3600 + (v % 100) * 60;
            if *sign == b'-' { -secs } else { secs }
        }
        _ => return None,
    };
    // The year is bounded, so this arithmetic cannot overflow; the final ns product is checked.
    let secs = crate::cert::days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 - offset_s;
    u64::try_from(secs).ok()?.checked_mul(1_000_000_000)?.checked_add(ss)
}

/// One `log stream --style ndjson` object. The stamp is `machTimestamp` (host ticks) when
/// present, else `timestamp` as wall time. `None` for anything but an object with an
/// `eventMessage` and a stamp.
pub fn parse_unified_ndjson(line: &str) -> Option<LogLine> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let o = v.as_object()?;
    let msg = o.get("eventMessage")?.as_str()?.to_owned();
    let stamp = match o.get("machTimestamp").and_then(Value::as_u64) {
        Some(t) => Stamp::HostTicks(t),
        None => Stamp::Wall(parse_unified_wall(o.get("timestamp")?.as_str()?)?),
    };
    let lvl = match o.get("messageType").and_then(Value::as_str) {
        Some("Debug") => 'D',
        Some("Error") => 'E',
        Some("Fault") => 'F',
        _ => 'I',
    };
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("");
    let tag = match (text("subsystem"), text("category")) {
        ("", "") => std::path::Path::new(text("processImagePath")).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
        (s, "") => s.to_owned(),
        (s, c) => format!("{s}:{c}"),
    };
    let pid = o.get("processID").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()).unwrap_or(0);
    let tid = o.get("threadID").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
    Some(LogLine { source: Source::Unified, lvl, tag, pid, tid, msg, stamp })
}

/// One `log stream --style compact` line, for a runtime with no ndjson style:
/// `<date> <time> <Ty> <process>[<pid>:<tid, hex>] [<subsystem>:<category>] <message>`, the
/// subsystem part only when the message has one. The stamp is the host's local time to the
/// millisecond with no zone, so the caller passes the host's offset east of UTC in seconds
/// (`utc_offset_s`). Types: `Df` (Default) and `I` are `I`, `Db` is `D`, `E` is `E`, `F` and `Fa`
/// (Fault) are `F`; another type reads as `I`. `None` for the header (`Timestamp Ty
/// Process[PID:TID]`), the `Filtering the log data` banner and anything else that isn't one.
pub fn parse_unified_compact(line: &str, utc_offset_s: i64) -> Option<LogLine> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut rest = line.trim_start();
    let mut head = [""; 3];
    for h in &mut head {
        let end = rest.find(char::is_whitespace)?;
        *h = &rest[..end];
        rest = rest[end..].trim_start();
    }
    let [date, time, ty] = head;
    let utc = parse_unified_wall(&format!("{date} {time}"))?;
    let wall = u64::try_from(i128::from(utc) - i128::from(utc_offset_s) * 1_000_000_000).ok()?;
    // The process name may hold spaces and brackets: its `[pid:tid]` is the first bracket that parses.
    let (process, pid, tid, after) = rest.match_indices('[').find_map(|(at, _)| {
        let close = at + rest[at..].find(']')?;
        let (pid, tid) = rest[at + 1..close].split_once(':')?;
        let pid = pid.parse::<u32>().ok()?;
        let tid = u64::from_str_radix(tid, 16).ok()?;
        Some((rest[..at].trim_end(), pid, u32::try_from(tid).ok(), &rest[close + 1..]))
    })?;
    let after = after.strip_prefix(' ').unwrap_or(after);
    // `[subsystem:category]` names no spaces; a bracket that does is the message's own.
    let subsystem = after.strip_prefix('[').and_then(|s| {
        let close = s.find(']')?;
        let tag = &s[..close];
        (tag.contains(':') && !tag.contains(char::is_whitespace)).then(|| (tag, &s[close + 1..]))
    });
    let (tag, msg) = match subsystem {
        Some((tag, msg)) => (tag, msg.strip_prefix(' ').unwrap_or(msg)),
        None => (process, after),
    };
    let lvl = match ty {
        "Db" => 'D',
        "E" => 'E',
        "F" | "Fa" => 'F',
        _ => 'I',
    };
    Some(LogLine { source: Source::Unified, lvl, tag: tag.to_owned(), pid, tid, msg: msg.to_owned(), stamp: Stamp::Wall(wall) })
}

/// Joins consecutive lines of one message: logcat prints a multi-line message as one line per
/// message line, each with its own header and the same stamp, pid, tid, level and tag. Logcat
/// stamps to the microsecond, so two separate messages from one thread, at one level and tag, in
/// the same microsecond look the same and are joined; that is rare and not told apart here.
#[derive(Debug, Default)]
pub struct Joiner {
    pending: Option<LogLine>,
}

impl Joiner {
    /// Adds `line`; returns the message it completed, if it started a different one.
    pub fn push(&mut self, line: LogLine) -> Option<LogLine> {
        match &mut self.pending {
            Some(p) if (p.stamp, p.pid, p.tid, p.lvl, &p.tag) == (line.stamp, line.pid, line.tid, line.lvl, &line.tag) => {
                p.msg.push('\n');
                p.msg.push_str(&line.msg);
                None
            }
            slot => slot.replace(line),
        }
    }

    /// The message still open, at a pause or the end of input.
    pub fn flush(&mut self) -> Option<LogLine> {
        self.pending.take()
    }
}

/// The clocks a line's stamp maps through.
#[derive(Clone, Copy, Debug)]
pub struct Clocks<'a> {
    pub wall: &'a ClockMap,
    pub guest: &'a GuestClock,
    /// Apple's `mach_timebase_info`; `None` on an Android-only recording.
    pub timebase: Option<Timebase>,
    /// How far the host's mach continuous clock (what `machTimestamp` counts, sleep included) is
    /// ahead of its uptime clock, in nanoseconds (`sim_hostclock::continuous_offset_ns`, read once
    /// when the tap starts). 0 on a host that never slept.
    pub continuous_offset_ns: u64,
}

/// `line` on the recording clock, and the warning it raises, if any. The time is the host's
/// monotonic nanoseconds (the same base as `arrival_mono_ns`), not time from the recording's
/// origin: the tap subtracts `origin_mono_ns` to get a row's `t`. The mapped time is trusted
/// unless it is more than [`SKEW_NS`] from `arrival_mono_ns` (when the line was read): then the
/// line is stamped on arrival with a skew warning. A stamp with no mapping yet (no guest pair,
/// no timebase) is stamped on arrival too, with an `unmapped` warning.
pub fn map_stamp(line: &LogLine, clocks: &Clocks<'_>, arrival_mono_ns: u64) -> (u64, Option<&'static str>) {
    let (skew, unmapped) = match line.source {
        Source::Logcat => (CLOCK_SKEW_LOGCAT, CLOCK_UNMAPPED_LOGCAT),
        Source::Unified => (CLOCK_SKEW_UNIFIED, CLOCK_UNMAPPED_UNIFIED),
    };
    let mapped = match line.stamp {
        Stamp::GuestMonotonic(ns) => clocks.guest.guest_monotonic_to_mono(ns),
        Stamp::Wall(ns) => clocks.wall.wall_to_mono(ns),
        Stamp::HostTicks(ticks) => clocks.timebase.and_then(|tb| {
            if tb.denom == 0 {
                return None;
            }
            let ns = u128::from(ticks) * u128::from(tb.numer) / u128::from(tb.denom);
            let ns = u64::try_from(ns).unwrap_or(u64::MAX);
            // Continuous time counts sleep; the recording clock (uptime) doesn't.
            ns.checked_sub(clocks.continuous_offset_ns)
        }),
    };
    match mapped {
        None => (arrival_mono_ns, Some(unmapped)),
        Some(t) if t.abs_diff(arrival_mono_ns) > SKEW_NS => (arrival_mono_ns, Some(skew)),
        Some(t) => (t, None),
    }
}

/// What [`Staging::drain`] took.
#[derive(Debug, PartialEq, Eq)]
pub struct Drained {
    /// Each line with its recording time.
    pub lines: Vec<(LogLine, u64)>,
    /// [`GAP_LOGS`] and how many lines were dropped, when any were.
    pub gap: Option<(&'static str, u64)>,
}

/// The tap's staging queue: bounded in bytes, dropping the oldest lines when the writer falls
/// behind, so the reader never blocks.
#[derive(Debug)]
pub struct Staging {
    lines: VecDeque<(LogLine, u64)>,
    bytes: usize,
    cap: usize,
    dropped: u64,
}

impl Staging {
    pub fn new(cap_bytes: usize) -> Self {
        Self { lines: VecDeque::new(), bytes: 0, cap: cap_bytes, dropped: 0 }
    }

    /// Stages `line` with its recording time `t`; older lines go if it doesn't fit. A line
    /// larger than the whole queue is dropped itself.
    pub fn push(&mut self, line: LogLine, t: u64) {
        let w = line.weight();
        if w > self.cap {
            self.dropped += 1;
            return;
        }
        while self.bytes + w > self.cap {
            let Some((old, _)) = self.lines.pop_front() else { break };
            self.bytes -= old.weight();
            self.dropped += 1;
        }
        self.bytes += w;
        self.lines.push_back((line, t));
    }

    /// Everything staged, oldest first, and the [`GAP_LOGS`] warning with the count when lines
    /// were dropped since the last drain.
    pub fn drain(&mut self) -> Drained {
        self.bytes = 0;
        let gap = (self.dropped > 0).then_some((GAP_LOGS, self.dropped));
        self.dropped = 0;
        Drained { lines: self.lines.drain(..).collect(), gap }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::clock::{GuestClock, MonotonicPair, Snapshot};

    const S: u64 = 1_000_000_000;
    // Fixture lines in the shape `adb logcat -v threadtime,monotonic,usec` prints; pids and
    // messages are invented.
    const MONO: &str = "  1234.567890   642   680 I WindowManager: Display id=0 rotation changed to 3 from 0";
    const EPOCH: &str = "1795000000.123456  4242  4243 E MyApp   : failed: code=7";
    // The shape `log stream --style ndjson` prints (field names confirmed on iOS 27.2 by
    // `real_ndjson_field_names_and_values`; values invented).
    const NDJSON: &str = r#"{"machTimestamp":123456789012,"timestamp":"2026-11-26 09:58:57.210123+0000","processID":321,"threadID":4096,"subsystem":"com.example.app","category":"net","messageType":"Error","eventMessage":"request failed","processImagePath":"/Applications/Example.app/Example"}"#;

    fn guest() -> GuestClock {
        GuestClock {
            monotonic_pair: Some(MonotonicPair { guest_ns: 1000 * S, host_mono_ns: 5000 * S, bracket_ns: 4_000_000, reads: 8 }),
            ..GuestClock::default()
        }
    }

    fn clocks<'a>(map: &'a ClockMap, g: &'a GuestClock) -> Clocks<'a> {
        Clocks { wall: map, guest: g, timebase: Some(Timebase { numer: 125, denom: 3 }), continuous_offset_ns: 0 }
    }

    #[test]
    fn logcat_monotonic_fields() {
        let l = parse_logcat(MONO, LogcatFormat::Monotonic).unwrap();
        assert_eq!((l.lvl, l.tag.as_str(), l.pid, l.tid), ('I', "WindowManager", 642, Some(680)));
        assert_eq!(l.msg, "Display id=0 rotation changed to 3 from 0");
        assert_eq!(l.stamp, Stamp::GuestMonotonic(1_234_567_890_000));
    }

    #[test]
    fn logcat_epoch_keeps_padded_tags_and_colons_in_messages() {
        let l = parse_logcat(EPOCH, LogcatFormat::Epoch).unwrap();
        assert_eq!((l.tag.as_str(), l.msg.as_str()), ("MyApp", "failed: code=7"));
        assert_eq!(l.stamp, Stamp::Wall(1_795_000_000_123_456_000));
    }

    #[test]
    fn malformed_logcat_lines_are_skipped() {
        for bad in [
            "",
            "--------- beginning of main",
            "11-26 09:58:57.210   642   680 I WindowManager: threadtime without monotonic",
            "  1234.567890   642   680 X tag: bad priority",
            "  1234.567890   642   680 I no colon here",
            "  1234.567890   abc   680 I tag: pid",
            "  1234.5678901234   642   680 I tag: too many digits",
            "\u{0}\u{1}\u{2}",
            "  99999999999999999999.5   642   680 I tag: overflow",
        ] {
            assert_eq!(parse_logcat(bad, LogcatFormat::Monotonic), None, "{bad:?}");
        }
    }

    #[test]
    fn ndjson_fields() {
        let l = parse_unified_ndjson(NDJSON).unwrap();
        assert_eq!((l.lvl, l.tag.as_str(), l.pid, l.tid), ('E', "com.example.app:net", 321, Some(4096)));
        assert_eq!(l.msg, "request failed");
        assert_eq!(l.stamp, Stamp::HostTicks(123_456_789_012));
    }

    #[test]
    fn ndjson_without_machtimestamp_uses_the_wall_time_and_tags_by_process() {
        let l = parse_unified_ndjson(
            r#"{"timestamp":"2026-11-26 09:58:57.210123+0100","processID":1,"messageType":"Default","eventMessage":"a\nb","processImagePath":"/usr/libexec/thing"}"#,
        )
        .unwrap();
        assert_eq!((l.lvl, l.tag.as_str(), l.msg.as_str()), ('I', "thing", "a\nb"));
        // 2026-11-26 08:58:57.210123 UTC.
        assert_eq!(l.stamp, Stamp::Wall(1_795_683_537_210_123_000));
    }

    #[test]
    fn malformed_ndjson_is_skipped() {
        for bad in [
            "",
            "{",
            "[1]",
            "null",
            r#"{"eventMessage":"x"}"#,
            r#"{"eventMessage":7,"machTimestamp":1}"#,
            r#"{"eventMessage":"x","timestamp":"soon"}"#,
            "\u{0}",
        ] {
            assert_eq!(parse_unified_ndjson(bad), None, "{bad:?}");
        }
    }

    // `log stream --style compact` lines as a simulator printed them (duo.rs' fixtures, 2026-11-29),
    // and the header `log` prints first.
    const COMPACT: &str = "2026-11-29 14:36:19.571 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] DCMPose: 166.6° (0.93 fold:0.95): partiallyOpen";
    const COMPACT_HEADER: &str = "Timestamp               Ty Process[PID:TID]";

    #[test]
    fn compact_fields_with_the_hosts_utc_offset() {
        let l = parse_unified_compact(COMPACT, 0).unwrap();
        assert_eq!(
            (l.source, l.lvl, l.tag.as_str(), l.pid, l.tid),
            (Source::Unified, 'I', "com.apple.SpringBoard:DevicePose", 59554, Some(0x1b92_e9b5))
        );
        assert_eq!(l.msg, "DCMPose: 166.6° (0.93 fold:0.95): partiallyOpen");
        let utc = parse_unified_wall("2026-11-29 14:36:19.571+0000").unwrap();
        assert_eq!(l.stamp, Stamp::Wall(utc));
        // The stamp is local time: an hour east of UTC is an hour earlier in Unix time.
        assert_eq!(parse_unified_compact(COMPACT, 3600).unwrap().stamp, Stamp::Wall(utc - 3600 * S));
    }

    #[test]
    fn compact_types_map_to_levels_and_a_line_without_a_subsystem_is_tagged_by_its_process() {
        for (ty, lvl) in [("Df", 'I'), ("I ", 'I'), ("Db", 'D'), ("E ", 'E'), ("F ", 'F'), ("Fa", 'F')] {
            let line = format!("2026-11-29 14:36:19.571 {ty} backboardd[64:2f1] touch began");
            let l = parse_unified_compact(&line, 0).unwrap_or_else(|| panic!("{line}"));
            assert_eq!((l.lvl, l.tag.as_str(), l.pid, l.msg.as_str()), (lvl, "backboardd", 64, "touch began"), "{ty}");
        }
        // A message that starts with a bracket but has no subsystem:category is the message.
        let l = parse_unified_compact("2026-11-29 14:36:19.571 E  MyApp[7:a] [not a tag] boom", 0).unwrap();
        assert_eq!((l.tag.as_str(), l.msg.as_str()), ("MyApp", "[not a tag] boom"));
    }

    #[test]
    fn malformed_compact_lines_are_skipped() {
        for bad in [
            "",
            COMPACT_HEADER,
            "Filtering the log data using \"process == 1\"",
            "2026-11-29 14:36:19.571 Df SpringBoard 59554 no brackets",
            "2026-11-29 14:36:19.571 Df SpringBoard[x:1] pid",
            "2026-13-29 14:36:19.571 Df SpringBoard[1:1] month",
            "99999-11-29 14:36:19.571 Df SpringBoard[1:1] year",
            "2026-11-29 14:36:19.571",
        ] {
            assert_eq!(parse_unified_compact(bad, 0), None, "{bad:?}");
        }
    }

    #[test]
    fn joiner_joins_one_message_and_splits_the_next() {
        let mk =
            |msg: &str, stamp: &str| parse_logcat(&format!("  {stamp}   1   2 E AndroidRuntime: {msg}"), LogcatFormat::Monotonic).unwrap();
        let mut j = Joiner::default();
        assert_eq!(j.push(mk("FATAL EXCEPTION", "10.000001")), None);
        assert_eq!(j.push(mk("\tat a.b.C", "10.000001")), None);
        let done = j.push(mk("next", "10.000002")).unwrap();
        assert_eq!(done.msg, "FATAL EXCEPTION\n\tat a.b.C");
        assert_eq!(j.flush().unwrap().msg, "next");
        assert_eq!(j.flush(), None);
    }

    #[test]
    fn a_known_offset_maps_exactly() {
        let map = ClockMap::new(Snapshot { mono_ns: 5000 * S, unix_ns: 1_795_000_000 * S });
        let g = guest();
        let c = clocks(&map, &g);
        let mono = parse_logcat("  1002.500000   1   2 I t: m", LogcatFormat::Monotonic).unwrap();
        assert_eq!(map_stamp(&mono, &c, 5002 * S + S / 2 + 1000), (5002 * S + S / 2, None));
        let epoch = parse_logcat("1795000003.000000   1   2 I t: m", LogcatFormat::Epoch).unwrap();
        assert_eq!(map_stamp(&epoch, &c, 5003 * S), (5003 * S, None));
        // 125/3 ns per tick: 24 ticks is 1000 ns.
        let ios = LogLine { stamp: Stamp::HostTicks(24 * 5000 * S / 1000), source: Source::Unified, ..mono.clone() };
        assert_eq!(map_stamp(&ios, &c, 5000 * S), (5000 * S, None));
    }

    #[test]
    fn a_host_that_slept_maps_continuous_ticks_onto_uptime() {
        let map = ClockMap::new(Snapshot { mono_ns: 5000 * S, unix_ns: 1_795_000_000 * S });
        let g = guest();
        let slept = 71_642 * S;
        let c = Clocks { continuous_offset_ns: slept, ..clocks(&map, &g) };
        let base = parse_logcat("  1.0   1   2 I t: m", LogcatFormat::Monotonic).unwrap();
        // 125/3 ns per tick; a stamp is uptime plus the sleep, in ticks.
        let ticks = |ns: u64| u64::try_from(u128::from(ns) * 3 / 125).unwrap();
        let ios = LogLine { stamp: Stamp::HostTicks(ticks(5000 * S + slept)), source: Source::Unified, ..base.clone() };
        assert_eq!(map_stamp(&ios, &c, 5000 * S), (5000 * S, None));
        // Without the offset the same line is 71,642 s off: stamped on arrival, with a warning.
        let awake = clocks(&map, &g);
        assert_eq!(map_stamp(&ios, &awake, 5000 * S), (5000 * S, Some(CLOCK_SKEW_UNIFIED)));
        // A stamp from before the last sleep can't map: stamped on arrival.
        let early = LogLine { stamp: Stamp::HostTicks(ticks(slept / 2)), ..ios };
        assert_eq!(map_stamp(&early, &c, 5000 * S), (5000 * S, Some(CLOCK_UNMAPPED_UNIFIED)));
    }

    #[test]
    fn skew_beyond_two_seconds_stamps_on_arrival() {
        let map = ClockMap::new(Snapshot { mono_ns: 5000 * S, unix_ns: 1_795_000_000 * S });
        let g = guest();
        let c = clocks(&map, &g);
        let l = parse_logcat("  1000.000000   1   2 I t: m", LogcatFormat::Monotonic).unwrap();
        assert_eq!(map_stamp(&l, &c, 5002 * S), (5000 * S, None), "exactly 2 s is still trusted");
        assert_eq!(map_stamp(&l, &c, 5002 * S + 1), (5002 * S + 1, Some(CLOCK_SKEW_LOGCAT)));
        let u = LogLine { source: Source::Unified, stamp: Stamp::Wall(1_795_000_100 * S), ..l };
        assert_eq!(map_stamp(&u, &c, 5000 * S), (5000 * S, Some(CLOCK_SKEW_UNIFIED)));
    }

    #[test]
    fn no_mapping_stamps_on_arrival() {
        let map = ClockMap::default();
        let g = GuestClock::default();
        let c = Clocks { wall: &map, guest: &g, timebase: None, continuous_offset_ns: 0 };
        let l = parse_logcat("  1.0   1   2 I t: m", LogcatFormat::Monotonic).unwrap();
        assert_eq!(map_stamp(&l, &c, 7), (7, Some(CLOCK_UNMAPPED_LOGCAT)));
        let u = parse_unified_ndjson(NDJSON).unwrap();
        assert_eq!(map_stamp(&u, &c, 7), (7, Some(CLOCK_UNMAPPED_UNIFIED)));
    }

    #[test]
    fn row_serializes_the_design_shape() {
        let l = parse_logcat(MONO, LogcatFormat::Monotonic).unwrap();
        let v = serde_json::to_value(l.row(42)).unwrap();
        assert_eq!(v["t"], 42);
        assert_eq!(v["src_t"], 1_234_567_890_000u64);
        assert_eq!((v["lvl"].as_str(), v["pid"].as_u64()), (Some("I"), Some(642)));
    }

    #[test]
    fn a_burst_drops_the_oldest_and_reports_the_gap() {
        let line = parse_logcat(MONO, LogcatFormat::Monotonic).unwrap();
        let cap = 1 << 20;
        let mut q = Staging::new(cap);
        for t in 0..100_000 {
            q.push(line.clone(), t);
        }
        let Drained { lines: kept, gap } = q.drain();
        assert!(!kept.is_empty() && kept.len() < 100_000);
        assert!(kept.len() * line.weight() <= cap);
        assert_eq!(kept.last().unwrap().1, 99_999, "the newest survive");
        assert!(kept.windows(2).all(|w| w[0].1 < w[1].1));
        assert_eq!(gap, Some((GAP_LOGS, 100_000 - kept.len() as u64)));
        assert_eq!(q.drain(), Drained { lines: Vec::new(), gap: None });
    }

    #[test]
    fn an_absurd_year_is_skipped_not_an_overflow() {
        for y in ["999999999999", "9223372036854775807", "1969", "10000"] {
            let l = format!(r#"{{"timestamp":"{y}-01-01 00:00:00.000000+0000","eventMessage":"x"}}"#);
            assert_eq!(parse_unified_ndjson(&l), None, "{y}");
        }
        let ok = r#"{"timestamp":"2500-12-31 23:59:59.999999+0000","eventMessage":"x"}"#;
        assert!(parse_unified_ndjson(ok).is_some());
    }

    // Real output (#1042): `adb logcat -d -v threadtime,monotonic,usec` (and `epoch`) from an
    // API 36 google_apis arm64 image under emu, and `simctl spawn <udid> log stream --style ndjson
    // --level debug` from an iOS 27.2 simulator (Xcode 27.2, macOS 26.6), cut to lines naming no
    // host user.
    const REAL_MONO: &str = include_str!("../testdata/logcat-threadtime-monotonic-usec-api36.txt");
    const REAL_EPOCH: &str = include_str!("../testdata/logcat-threadtime-epoch-usec-api36.txt");
    const REAL_NDJSON: &str = include_str!("../testdata/log-stream-ndjson-ios27.2.ndjson");

    #[test]
    fn real_logcat_lines_parse_and_only_the_banners_are_skipped() {
        for (text, fmt) in [(REAL_MONO, LogcatFormat::Monotonic), (REAL_EPOCH, LogcatFormat::Epoch)] {
            for line in text.lines() {
                let parsed = parse_logcat(line, fmt);
                assert_eq!(parsed.is_none(), line.starts_with("---------"), "{line:?}");
            }
        }
        let first = REAL_MONO.lines().find_map(|l| parse_logcat(l, LogcatFormat::Monotonic)).unwrap();
        assert_eq!((first.lvl, first.tag.as_str(), first.pid, first.tid), ('D', "WM-DelayedWorkTracker", 3453, Some(3453)));
        assert_eq!(first.stamp, Stamp::GuestMonotonic(374_560_578_000));
        let epoch = REAL_EPOCH.lines().find_map(|l| parse_logcat(l, LogcatFormat::Epoch)).unwrap();
        assert_eq!(epoch.stamp, Stamp::Wall(1_796_357_840_015_155_000));
    }

    #[test]
    fn a_real_stack_trace_joins_into_one_message() {
        let mut joiner = Joiner::default();
        let mut messages: Vec<LogLine> =
            REAL_MONO.lines().filter_map(|l| parse_logcat(l, LogcatFormat::Monotonic)).filter_map(|l| joiner.push(l)).collect();
        messages.extend(joiner.flush());
        let trace = messages.iter().find(|m| m.msg.starts_with("[AppCertManager] Exception")).unwrap();
        assert_eq!((trace.tag.as_str(), trace.lvl, trace.msg.lines().count()), ("GLSUser", 'W', 39));
        assert!(trace.msg.ends_with("\t... 11 more"), "{:?}", trace.msg);
    }

    #[test]
    fn real_ndjson_field_names_and_values() {
        let objects: Vec<Value> = REAL_NDJSON.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let parsed: Vec<LogLine> = REAL_NDJSON.lines().filter_map(parse_unified_ndjson).collect();
        // Every log and activity event parses; the stream's closing `{"count":…,"finished":1}` doesn't.
        assert_eq!(parsed.len(), objects.iter().filter(|o| o.get("eventType").is_some()).count());
        assert!(objects.iter().any(|o| o.get("finished").is_some()));
        assert!(parsed.iter().all(|l| matches!(l.stamp, Stamp::HostTicks(_)) && l.pid > 0 && l.tid.is_some()));
        let button = parsed.iter().find(|l| l.msg.starts_with("performInitialButtonDownActions")).unwrap();
        assert_eq!((button.lvl, button.tag.as_str()), ('I', "com.apple.SpringBoard.buttons:Home"));
        assert!(parsed.iter().any(|l| l.lvl == 'D'));
        // `timestamp` carries the host's zone as `±HHMM` (the fixture's zone is rewritten), which the fallback reads.
        let ts = objects[0]["timestamp"].as_str().unwrap();
        assert_eq!(ts.len(), "2026-12-03 20:17:31.683880+0100".len());
        assert!(parse_unified_wall(ts).is_some(), "{ts}");
    }

    #[test]
    fn a_line_bigger_than_the_queue_is_dropped_alone() {
        let small = parse_logcat(MONO, LogcatFormat::Monotonic).unwrap();
        let mut q = Staging::new(small.weight() * 2);
        q.push(small.clone(), 1);
        let mut big = small.clone();
        big.msg = "x".repeat(10_000);
        q.push(big, 2);
        let d = q.drain();
        assert_eq!(d.lines, vec![(small, 1)], "the queued line survives");
        assert_eq!(d.gap, Some((GAP_LOGS, 1)));
    }
}
