//! The events track's source (#1041): every input, device and app call the dispatcher runs on a
//! device someone records becomes one `events.jsonl` line, stamped on the host's monotonic clock
//! at the call's start with the call's span as `d`, and `note_input` does the same for input a
//! front end sends without the API (the desktop's `Hid` calls and `display.sock` lines).
//!
//! Lines go through [`Recorders::feed`], which appends to this process's takes or queues the line
//! for the device's owner in another process. Arguments are written raw; they are redacted on the
//! way out (`recording_events`, the exports), as the design says.

use std::cell::Cell;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::{Fed, OWNER_TTL, Recorders, global, owner};
use crate::methods::Session;
use crate::stream::Target;

/// The track a method's event goes to, or `None` for a method that isn't an event (reads, and
/// whatever acts on the host rather than on a device).
pub(crate) fn track_of(method: &str) -> Option<&'static str> {
    Some(match method {
        "tap" | "swipe" | "touch" | "key" | "type" | "select" | "button" | "rotary" | "watch_gesture" | "remote_swipe" | "touchpad"
        | "stylus" | "pointer" | "xr" | "vision" => "input",
        "rotate" | "fold" | "boot" | "shutdown" | "park" | "unpark" | "appearance" | "location" | "network_shape" | "network_mock"
        | "network_inspect" | "network_clear" | "status_bar" | "clear_status_bar" | "content_size" | "increase_contrast"
        | "dynamic_island" | "backlight" | "keyboard_language" | "keyboard_layout" | "locale" | "hardware_keyboard" | "battery"
        | "cellular" | "sensor" | "memory_warning" | "biometric" | "shake" | "phone_call" | "sms" | "vehicle" | "car_start"
        | "car_stop" | "carplay" | "audio_volume" | "audio_route" | "audio_mute" | "profile" | "privacy" | "erase" => "device",
        // The console injects fingers, events, SMS and calls; its commands are content (redacted on the way out).
        "console" => "device",
        // A payload or extras delivered to an app: recorded, their content redacted on the way out.
        "launch" | "terminate" | "install" | "uninstall" | "open_url" | "kill" | "push" | "notify" => "app",
        _ => return None,
    })
}

thread_local! {
    static SOURCE: Cell<&'static str> = const { Cell::new("api") };
}

/// Runs `f` with the events of the calls it makes saying `src` (`mcp`, say) instead of `api`.
pub fn as_source<T>(src: &'static str, f: impl FnOnce() -> T) -> T {
    let before = SOURCE.replace(src);
    let out = f();
    SOURCE.set(before);
    out
}

/// The cache word: the epoch in the top 8 bits, the answer in the next, the expiry (host
/// monotonic ns, at most 2^55) below.
pub(super) fn pack(epoch: u8, found: bool, until: u64) -> u64 {
    u64::from(epoch) << 56 | u64::from(found) << 55 | until & ((1 << 55) - 1)
}

pub(super) fn unpack(word: u64) -> (u8, bool, u64) {
    ((word >> 56) as u8, word >> 55 & 1 == 1, word & ((1 << 55) - 1))
}

/// A call (or a direct input) as an event.
pub(crate) struct Note<'a> {
    pub track: &'a str,
    pub kind: &'a str,
    pub src: &'a str,
    pub args: Value,
    /// The host's monotonic clock when it began, and how long it took.
    pub t_ns: u64,
    pub d_ns: u64,
    pub ok: Option<bool>,
}

impl Recorders {
    /// Whether any recorder exists on the host, here or in another process: what keeps a call on a
    /// device nobody records from costing more than a clock read and an atomic load. The answer
    /// is remembered for [`OWNER_TTL`] in one word (epoch, answer, expiry); a recording started
    /// here bumps the epoch, so a scan that began before it can't store its stale answer.
    pub(crate) fn any_recorder(&self) -> bool {
        loop {
            let now = self.cache_now();
            let word = self.seen.load(Ordering::Acquire);
            let (epoch, found, until) = unpack(word);
            if now < until {
                return found;
            }
            let found = !self.owned().is_empty() || self.owner_on_disk();
            let ttl = u64::try_from(OWNER_TTL.as_nanos()).unwrap_or(u64::MAX);
            let next = pack(epoch, found, now.saturating_add(ttl));
            if self.seen.compare_exchange(word, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return found;
            }
            // A recording started (or another thread scanned) meanwhile: ask again.
        }
    }

    /// Whether some device's recordings directory has a live owner.
    fn owner_on_disk(&self) -> bool {
        let Ok(dirs) = std::fs::read_dir(self.store.root()) else { return false };
        dirs.flatten().filter_map(|d| d.file_name().into_string().ok()).any(|device| owner::find(&self.store, &device).is_some())
    }

    /// Forgets that nobody recorded: a recording starts here.
    pub(super) fn recorder_started(&self) {
        let _ = self.seen.try_update(Ordering::AcqRel, Ordering::Acquire, |w| Some(pack(unpack(w).0.wrapping_add(1), false, 0)));
    }

    /// Hands `note` to the recorders of `device`.
    pub(crate) fn note(&self, device: &str, note: Note<'_>) -> Fed {
        let mut body = json!({"track": note.track, "type": note.kind, "src": note.src, "args": note.args});
        if note.d_ns > 0 {
            body["d"] = json!(i64::try_from(note.d_ns).unwrap_or(i64::MAX));
        }
        if let Some(ok) = note.ok {
            body["ok"] = ok.into();
        }
        self.feed(device, "events", note.t_ns, body)
    }

    /// The call `method` is about to run: its start on the host clock when its event is wanted
    /// (the method is one, and some recorder exists), else `None`.
    pub(crate) fn begin_call(&self, method: &str) -> Option<u64> {
        track_of(method)?;
        self.any_recorder().then(self.mono)
    }

    /// Writes the event of a call that `begin_call` said to; `lookup` names its device.
    pub(crate) fn end_call(&self, lookup: &mut crate::stream::Lookup<'_>, method: &str, p: &Value, started: u64, ok: bool) {
        let Some(track) = track_of(method) else { return };
        let d_ns = (self.mono)().saturating_sub(started);
        // A device that is gone after the call (`shutdown`) is still named by its parameter.
        let device = match lookup(p, false) {
            Ok(t) => t.udid,
            Err(_) => match p.get("device").and_then(Value::as_str) {
                Some(d) if sim_core::perf::valid_device(d) => d.to_owned(),
                _ => return,
            },
        };
        let mut args = p.clone();
        if let Some(fields) = args.as_object_mut() {
            fields.remove("platform");
        }
        let src = SOURCE.get();
        self.note(&device, Note { track, kind: method, src, args, t_ns: started, d_ns, ok: Some(ok) });
    }
}

#[cfg(test)]
thread_local! {
    /// A test's own registry for the calls its thread dispatches.
    pub(crate) static REGISTRY: std::cell::RefCell<Option<std::sync::Arc<Recorders>>> = const { std::cell::RefCell::new(None) };
}

fn registry() -> Option<std::sync::Arc<Recorders>> {
    #[cfg(test)]
    if let Some(own) = REGISTRY.with(|r| r.borrow().clone()) {
        return Some(own);
    }
    global().ok().cloned()
}

/// What the dispatcher holds across a call: the host-clock start, or nothing.
pub(crate) fn begin(method: &str) -> Option<u64> {
    track_of(method)?;
    registry()?.begin_call(method)
}

/// Writes the event of a call [`begin`] stamped.
pub(crate) fn end(s: &mut Session, method: &str, p: &Value, started: u64, ok: bool) {
    let Some(recorders) = registry() else { return };
    let mut find = |p: &Value, screen: bool| -> Result<Target, String> { crate::stream::lookup(s, p, screen) };
    recorders.end_call(&mut find, method, p, started, ok);
}

/// Records input a front end sent without the API: `kind` (`tap`, `swipe`, `key`...) on
/// `device`, begun at `t_ns` on the host's monotonic clock (`sim_hostclock::mono_ns`) and lasting
/// `d_ns`. A no-op when nobody records the device; delivered to its owner, here or in another
/// process, when someone does. Returns whether a recorder exists.
pub fn note_input(device: &str, kind: &str, args: Value, t_ns: u64, d_ns: u64) -> bool {
    // A watcher of the device reads after it (#2119).
    sim_core::a11y::watch::pokes::poke(device, sim_core::a11y::watch::Cause::simee(kind));
    let Some(recorders) = registry() else { return false };
    if !recorders.any_recorder() {
        return false;
    }
    let note = Note { track: "input", kind, src: "desktop", args, t_ns, d_ns, ok: None };
    recorders.note(device, note) != Fed::NoRecorder
}
