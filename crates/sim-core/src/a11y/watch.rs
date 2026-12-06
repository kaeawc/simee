//! Watching the screen (#2119): what makes a watcher read again, when it reads, and what a change
//! says caused it. Pure: the clock is passed in, and the transport is the caller's
//! (`sim_coresim::axwatch` on iOS).
//!
//! - Triggers ([`Cause`]): simee's own calls on the device (an input or an app call, poked through
//!   [`pokes`] by the dispatcher and by front ends that send input without the API) and the
//!   accessibility notifications the device sends (on iOS, the helper's pid-0 `AXObserver`).
//! - The debounce ([`Debounce`]) follows `docs/observe.md` "Debounce" (AutoMobile's
//!   `HierarchyDebouncer.kt`): a read at most every [`Timings::interval`], none before
//!   [`Timings::quick`] after the first trigger, and none inside the animation window that a read
//!   whose structural hash (bounds left out) didn't change opens. On top of that, how the screen
//!   is let settle ([`Settle`], owner decision C on #2119): by default a read waits until no
//!   trigger has come for [`Timings::quiet`] (at most [`Timings::quiet_cap`] after the first); a
//!   device whose automation mode is already on is settled by its apps instead (iOS's run-loop-idle
//!   and animations-done actions), so the quiet wait is skipped.
//! - Causes merge ([`Causes`]): every trigger a read answers is kept once with its count, in the
//!   order first seen, so a change says what led to it.
//! - Hashing an iOS observation ([`observation_hashes`]): the whole screen with and without
//!   bounds, with the wire format's byte stream and FNV-1a (`wire::canonical_bytes`).

use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::A11yNode;
use super::ios_ax::Observation;
use super::wire;

/// What made a watcher read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Cause {
    /// A simee call on the device: an input (`tap`, `swipe`, `type`) or an app call (`launch`,
    /// `terminate`, `open_url`), from the API or from a front end's own input.
    Simee { method: String },
    /// An accessibility notification the device sent: its number, its name in simee's words
    /// ([`notification_name`]), the event a 4002 names, and the process it is about.
    Accessibility {
        notification: u32,
        name: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        event: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pid: Option<i32>,
    },
}

impl Cause {
    pub fn simee(method: &str) -> Self {
        Cause::Simee { method: method.to_string() }
    }

    pub fn accessibility(notification: u32, event: Option<String>, pid: Option<i32>) -> Self {
        Cause::Accessibility { notification, name: notification_name(notification), event, pid }
    }
}

/// The iOS accessibility notifications a watcher reads after (#2117's spike S2,
/// `docs/research/a11y-tree.md`). 1025 is left out: it fires 100+ times in 6 s on an idle screen.
pub const IOS_NOTIFICATIONS: [u32; 8] = [1000, 1001, 1005, 1017, 1021, 1072, 4002, 5000];

/// The name simee gives an iOS accessibility notification (inferred from payloads and timing in
/// spike S2; Apple's headers don't name them).
pub fn notification_name(n: u32) -> &'static str {
    match n {
        1000 => "screen_changed",
        1001 => "layout_changed",
        1005 => "value_changed",
        1017 => "focus_changed",
        1021 => "app_switched",
        1072 => "web_load",
        4002 => "event",
        5000 => "app_launched",
        _ => "other",
    }
}

/// The events a 4002 carries when an app answers the settle actions; they are answers, never
/// triggers (reading after them would read after every settle).
pub const SETTLE_EVENTS: [&str; 2] = ["RunLoopIsIdle", "AnimationsNonActive"];

/// One cause and how many times it came.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CauseCount {
    #[serde(flatten)]
    pub cause: Cause,
    pub count: u32,
}

/// The causes one read answers, each once with its count, in the order first seen. Past
/// [`Causes::MAX`] distinct causes the rest are only counted in `dropped`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Causes {
    pub causes: Vec<CauseCount>,
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Causes {
    pub const MAX: usize = 16;

    pub fn add(&mut self, cause: Cause) {
        if let Some(c) = self.causes.iter_mut().find(|c| c.cause == cause) {
            c.count = c.count.saturating_add(1);
        } else if self.causes.len() < Self::MAX {
            self.causes.push(CauseCount { cause, count: 1 });
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Another read's causes, folded in (a read that found no change hands its causes on).
    pub fn merge(&mut self, other: Causes) {
        for c in other.causes {
            for _ in 0..c.count {
                self.add(c.cause.clone());
            }
        }
        self.dropped = self.dropped.saturating_add(other.dropped);
    }

    pub fn is_empty(&self) -> bool {
        self.causes.is_empty() && self.dropped == 0
    }
}

/// How a read is let settle (owner decision C on #2119).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Settle {
    /// Read once no trigger has come for [`Timings::quiet`]: the default.
    Quiet,
    /// The device's automation mode is on, so its apps answer run-loop-idle and animations-done:
    /// read once they have, with no quiet wait. Never turned on for this.
    Actions,
}

/// The debounce's timings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timings {
    /// The least time from the first trigger to a read (`QUICK_MS`).
    pub quick: Duration,
    /// The least time between two reads' starts (`INTERVAL_MS`).
    pub interval: Duration,
    /// The animation window after a read whose structure didn't change (`ANIMATION_MS`).
    pub animation: Duration,
    /// [`Settle::Quiet`]: how long no trigger must come before a read.
    pub quiet: Duration,
    /// [`Settle::Quiet`]: the longest a stream of triggers holds a read back from the first.
    pub quiet_cap: Duration,
}

impl Default for Timings {
    /// Android's reader's 5 ms, 250 ms and 100 ms; a 300 ms quiet wait (UIKit's standard animation
    /// lasts 0.3 s to 0.35 s) held back at most 2 s.
    fn default() -> Self {
        Self {
            quick: Duration::from_millis(5),
            interval: Duration::from_millis(250),
            animation: Duration::from_millis(100),
            quiet: Duration::from_millis(300),
            quiet_cap: Duration::from_secs(2),
        }
    }
}

/// What a read found against the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing changed, bounds included.
    Same,
    /// Something changed; `structural` when more than bounds did.
    Changed { structural: bool },
}

/// When to read, and whether a read changed anything. Feed it triggers ([`Debounce::trigger`]),
/// read once [`Debounce::due`] has passed, bracketing the read with [`Debounce::begin_read`] and
/// [`Debounce::end_read`].
#[derive(Clone, Debug)]
pub struct Debounce {
    t: Timings,
    first: Option<Instant>,
    last_trigger: Option<Instant>,
    pending: Causes,
    /// The causes of the read under way.
    reading: Causes,
    last_start: Option<Instant>,
    animation_end: Option<Instant>,
    last_structural: Option<u64>,
    last_full: Option<u64>,
}

impl Debounce {
    pub fn new(t: Timings) -> Self {
        Self {
            t,
            first: None,
            last_trigger: None,
            pending: Causes::default(),
            reading: Causes::default(),
            last_start: None,
            animation_end: None,
            last_structural: None,
            last_full: None,
        }
    }

    pub fn timings(&self) -> Timings {
        self.t
    }

    /// The read every later one is compared with (a watch's first, whole read).
    pub fn base(&mut self, now: Instant, structural: u64, full: u64) {
        self.last_start = Some(now);
        self.last_structural = Some(structural);
        self.last_full = Some(full);
    }

    /// A trigger came at `now`.
    pub fn trigger(&mut self, now: Instant, cause: Cause) {
        self.first.get_or_insert(now);
        self.last_trigger = Some(now);
        self.pending.add(cause);
    }

    /// Whether a trigger waits for a read.
    pub fn pending(&self) -> bool {
        self.first.is_some()
    }

    /// When the pending read may run, settled `settle`'s way; `None` when nothing is pending.
    pub fn due(&self, settle: Settle) -> Option<Instant> {
        let first = self.first?;
        let mut at = first + self.t.quick;
        if let Some(start) = self.last_start {
            at = at.max(start + self.t.interval);
        }
        if let Some(end) = self.animation_end {
            at = at.max(end);
        }
        if settle == Settle::Quiet {
            let quiet = self.last_trigger.unwrap_or(first) + self.t.quiet;
            at = at.max(quiet.min(first + self.t.quiet_cap));
        }
        Some(at)
    }

    /// A read starts at `now`: the triggers so far are its causes; later ones wait for the next.
    pub fn begin_read(&mut self, now: Instant) {
        self.first = None;
        self.last_trigger = None;
        self.last_start = Some(now);
        self.reading = std::mem::take(&mut self.pending);
    }

    /// The read that began last ended at `now` with these hashes: what it found, and the causes
    /// it answered (a read that found nothing drops them: they led nowhere).
    pub fn end_read(&mut self, now: Instant, structural: u64, full: u64) -> (Outcome, Causes) {
        let causes = std::mem::take(&mut self.reading);
        let same_structure = self.last_structural == Some(structural);
        if same_structure {
            // Boxes moved or nothing did: an animation, so the next read waits out its window.
            self.animation_end = Some(now + self.t.animation);
        } else {
            self.animation_end = None;
            self.last_structural = Some(structural);
        }
        if self.last_full == Some(full) {
            return (Outcome::Same, Causes::default());
        }
        self.last_full = Some(full);
        (Outcome::Changed { structural: !same_structure }, causes)
    }
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new(Timings::default())
    }
}

/// An iOS observation's two hashes, `(structural, full)`: every window (its pid, bundle, kind,
/// class, focus and tree) and the focus, the structural one with every `bounds` left out. A node's
/// AX identity (`native.ax_id`, which changes when an unchanged element is rebuilt), its path and
/// its reading order aren't hashed; read errors aren't either.
pub fn observation_hashes(o: &Observation) -> (u64, u64) {
    let hash = |bounds: bool| {
        let windows: Vec<Value> = o
            .windows
            .iter()
            .map(|w| {
                let mut v = json!({
                    "pid": w.pid,
                    "bundle": w.bundle_id,
                    "kind": w.kind.as_str(),
                    "class": w.class,
                    "focused": w.focused,
                    "root": node_value(&w.root, bounds),
                });
                if bounds {
                    v["bounds"] = json!(w.bounds);
                }
                v
            })
            .collect();
        let focus = o.focus.as_ref().map(|f| json!({"window": f.window, "key": f.key}));
        wire::fnv1a64(&wire::canonical_bytes(&json!({"windows": windows, "focus": focus})))
    };
    (hash(false), hash(true))
}

fn node_value(n: &A11yNode, bounds: bool) -> Value {
    let mut m = Map::new();
    m.insert("role".into(), json!(n.role));
    for (k, v) in [("label", &n.label), ("value", &n.value), ("hint", &n.hint), ("identifier", &n.identifier)] {
        m.insert(k.into(), json!(v));
    }
    for (k, v) in [
        ("enabled", n.enabled),
        ("focusable", n.focusable),
        ("focused", n.focused),
        ("selected", n.selected),
        ("checked", n.checked),
        ("heading", n.heading),
    ] {
        m.insert(k.into(), json!(v));
    }
    m.insert("actions".into(), json!(n.actions));
    if bounds {
        m.insert("bounds".into(), json!(n.bounds));
    }
    let native: Map<String, Value> = n.native.iter().filter(|(k, _)| k.as_str() != "ax_id").map(|(k, v)| (k.clone(), v.clone())).collect();
    m.insert("native".into(), Value::Object(native));
    m.insert("children".into(), Value::Array(n.children.iter().map(|c| node_value(c, bounds)).collect()));
    Value::Object(m)
}

// ---- The iOS helper's watch frames ------------------------------------------------------------

/// The request that turns a new connection to the helper into its trigger stream.
pub fn ios_watch_request() -> Vec<u8> {
    br#"{"op":"watch"}"#.to_vec()
}

/// The `settle` request: the helper runs the settle actions on each app on screen (SpringBoard's
/// pid when none is) and waits up to `wait_ms` for their answers, but only when the device's
/// automation mode is already on; otherwise it answers at once.
pub fn ios_settle_request(springboard: Option<i32>, wait_ms: u64) -> Vec<u8> {
    let mut req = json!({"op": "settle", "wait_ms": wait_ms});
    if let Some(pid) = springboard {
        req["springboard"] = json!(pid);
    }
    req.to_string().into_bytes()
}

/// What the helper sends on its trigger stream, or answers to `settle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IosWatchMessage {
    /// The stream is open: whether automation mode is on, and whether opening it turned
    /// ApplicationAccessibility on.
    Watching { automation: bool, enabled_app_accessibility: bool },
    /// A notification that should lead to a read.
    Trigger(Cause),
    /// `settle`'s answer: whether automation mode is on (no action was run when it isn't), the
    /// apps it ran the actions on, and how many answered each.
    Settled(Settled),
}

/// How a read was let settle, as [`IosWatchMessage::Settled`] says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Settled {
    pub automation: bool,
    pub apps: u32,
    pub idle: u32,
    pub animations_done: u32,
    pub ms: u64,
}

/// Parses one frame of the helper's trigger stream, or its answer to `settle`.
pub fn parse_ios_watch(body: &[u8]) -> Result<IosWatchMessage, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    let num = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    match v.get("t").and_then(Value::as_str) {
        Some("watching") => {
            Ok(IosWatchMessage::Watching { automation: flag("automation"), enabled_app_accessibility: flag("enabled_app_accessibility") })
        }
        Some("trigger") => {
            let n = v.get("n").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or("a trigger without its number")?;
            let event = v.get("event").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let pid = v.get("pid").and_then(Value::as_i64).and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 0);
            Ok(IosWatchMessage::Trigger(Cause::accessibility(n, event, pid)))
        }
        Some("settle") => Ok(IosWatchMessage::Settled(Settled {
            automation: flag("automation"),
            apps: u32::try_from(num("apps")).unwrap_or(u32::MAX),
            idle: u32::try_from(num("idle")).unwrap_or(u32::MAX),
            animations_done: u32::try_from(num("animations_done")).unwrap_or(u32::MAX),
            ms: v.get("ms").and_then(Value::as_f64).filter(|m| m.is_finite() && *m >= 0.0).map_or(0, |m| m.round() as u64),
        })),
        Some("error") => Err(format!(
            "the helper refused the request ({}): {}",
            v.get("code").and_then(Value::as_str).unwrap_or("error"),
            v.get("message").and_then(Value::as_str).unwrap_or("no message")
        )),
        Some(other) => Err(format!("the helper sent `{other}`, which this simee doesn't know")),
        None => Err("the helper's answer has no `t`".into()),
    }
}

// ---- simee's own input -----------------------------------------------------------------------

/// The process's registry of watchers, by device: the dispatcher and front ends poke it after
/// simee's own input and app calls, and each watcher of that device gets the cause. A watcher
/// subscribes with a channel; dropping its [`pokes::Subscription`] leaves.
pub mod pokes {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Mutex, mpsc};

    use super::Cause;

    /// What a watcher's channel carries: a trigger, or the end of a source it reads.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Event {
        Trigger(Cause),
        /// A trigger source ended (the helper's stream closed), with why.
        Ended(String),
    }

    type Entry = (u64, String, mpsc::Sender<Event>);

    static WATCHERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static NEXT: AtomicU64 = AtomicU64::new(1);

    /// A watcher's place in the registry; dropping it leaves.
    #[derive(Debug)]
    pub struct Subscription(u64);

    impl Drop for Subscription {
        fn drop(&mut self) {
            let mut list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            list.retain(|(id, _, _)| *id != self.0);
            COUNT.store(list.len(), Ordering::Relaxed);
        }
    }

    /// `tx` gets every poke for `device` until the subscription drops.
    pub fn subscribe(device: &str, tx: mpsc::Sender<Event>) -> Subscription {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        list.push((id, device.to_string(), tx));
        COUNT.store(list.len(), Ordering::Relaxed);
        Subscription(id)
    }

    /// Whether anyone watches any device: one atomic load, for the dispatcher's every call.
    pub fn any() -> bool {
        COUNT.load(Ordering::Relaxed) > 0
    }

    /// Tells `device`'s watchers that simee did `cause` on it. A no-op when nobody watches.
    pub fn poke(device: &str, cause: Cause) {
        if !any() {
            return;
        }
        let list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, d, tx) in list.iter() {
            if d == device {
                // A watcher whose receiver is gone leaves when its subscription drops.
                tx.send(Event::Trigger(cause.clone())).ok();
            }
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
