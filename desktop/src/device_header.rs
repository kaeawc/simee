//! The foreground app in the device header (#3443, part of #2501): the app's name and bundle id
//! from `foreground`, refreshed when it changes.
//!
//! [`Header`] is pure state: answers go in, the clock is a parameter. [`Watch`] is the window's
//! side: the read runs on a thread of its own (the API worker), at most once a second, and
//! after each input once the app has had a moment to change. iOS shows what `foreground`
//! returns, or nothing: a failed or empty answer clears the line.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{Theme, type_};
use rune::{El, Tx, col, text};
use serde_json::{Value, json};

use crate::State;

/// The least time between two reads, in milliseconds.
const MIN_GAP_MS: u64 = 1000;
/// How often an idle device is read, in milliseconds.
const IDLE_MS: u64 = 3000;
/// How long after an input the app is read, in milliseconds: a launch or a back takes a moment.
const SETTLE_MS: u64 = 400;

/// The foreground app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub bundle_id: String,
}

impl App {
    /// Reads a `foreground` answer: its `bundle_id`, null when no app is known. `foreground`
    /// carries no label, so the name is the bundle id's last part, capitalized.
    pub fn parse(v: &Value) -> Option<App> {
        let id = v["bundle_id"].as_str().filter(|s| !s.is_empty())?;
        let last = id.rsplit('.').find(|p| !p.is_empty()).unwrap_or(id);
        let mut c = last.chars();
        let name = c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect());
        Some(App { name, bundle_id: id.to_owned() })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    app: Option<App>,
    /// When (ms) the last read started.
    last_ms: Option<u64>,
    /// When (ms) an input asked for a read.
    input_ms: Option<u64>,
}

impl Header {
    pub fn app(&self) -> Option<&App> {
        self.app.as_ref()
    }

    /// An input went to the device at `now_ms`.
    pub fn note_input(&mut self, now_ms: u64) {
        self.input_ms = Some(now_ms);
    }

    /// Whether a read starts now: never within a second of the last; after an input once it has
    /// settled; else when the idle period is up.
    pub fn due(&self, now_ms: u64) -> bool {
        let Some(last) = self.last_ms else { return true };
        if now_ms < last + MIN_GAP_MS {
            return false;
        }
        self.input_ms.is_some_and(|i| i > last && now_ms >= i + SETTLE_MS) || now_ms >= last + IDLE_MS
    }

    /// How long until [`due`](Self::due) can be true, in milliseconds.
    pub fn wait_ms(&self, now_ms: u64) -> u64 {
        let Some(last) = self.last_ms else { return 0 };
        let idle = (last + IDLE_MS).saturating_sub(now_ms);
        let input = self.input_ms.filter(|i| *i > last).map_or(u64::MAX, |i| (i + SETTLE_MS).max(last + MIN_GAP_MS).saturating_sub(now_ms));
        idle.min(input)
    }

    pub fn started(&mut self, now_ms: u64) {
        self.last_ms = Some(now_ms);
    }

    /// Takes an answer. A failed read shows nothing. Returns whether the header changed.
    pub fn apply(&mut self, answer: Result<Value, String>) -> bool {
        let app = answer.ok().and_then(|v| App::parse(&v));
        std::mem::replace(&mut self.app, app.clone()) != app
    }

    /// The device changed: nothing is known of the new one.
    pub fn reset(&mut self) {
        *self = Header::default();
    }
}

struct Landed(String, Result<Value, String>);

#[derive(Default)]
pub struct Watch {
    pub header: Header,
    pub device: Option<String>,
    busy: bool,
    inbox: Arc<Mutex<Vec<Landed>>>,
}

/// Every poll: lands the answer, reads the selected device's foreground when it's due. Returns
/// whether something on screen changed.
pub fn poll(s: &mut State, tx: &mut Tx, now_ms: u64) -> bool {
    let mut changed = false;
    for Landed(device, answer) in std::mem::take(&mut *s.foreground.inbox.lock().unwrap_or_else(|e| e.into_inner())) {
        s.foreground.busy = false;
        if s.foreground.device.as_deref() == Some(device.as_str()) {
            changed |= s.foreground.header.apply(answer);
        }
    }
    let selected = s.selected.clone().filter(|_| !s.offline);
    if s.foreground.device != selected {
        s.foreground.device = selected;
        s.foreground.header.reset();
        changed = true;
    }
    let Some(device) = s.foreground.device.clone() else { return changed };
    if !s.foreground.busy && s.foreground.header.due(now_ms) {
        s.foreground.busy = true;
        s.foreground.header.started(now_ms);
        let (call, inbox, waker) = (s.api, s.foreground.inbox.clone(), s.waker.clone());
        std::thread::spawn(move || {
            let answer = call(&mut sim_api::Session::default(), "foreground", &json!({"device": device}));
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push(Landed(device, answer));
            if let Some(w) = waker {
                w();
            }
        });
    }
    tx.wake_after(Duration::from_millis(s.foreground.header.wait_ms(now_ms).max(250)));
    changed
}

/// The app under the device's name: its name and bundle id; nothing with no app known.
pub fn view(s: &State, t: Theme) -> Option<El> {
    let app = s.foreground.header.app()?;
    Some(
        col()
            .key("device-header")
            .label(format!("Foreground app: {} ({})", app.name, app.bundle_id))
            .shrink()
            .min_w(0.0)
            .child(text(app.name.clone()).key("device-header-app").font(type_::LABEL).color(t.text).truncate())
            .child(text(app.bundle_id.clone()).key("device-header-bundle").font(type_::LABEL).color(t.text_secondary).truncate()),
    )
}

// ----- scenes -----------------------------------------------------------------------------------

fn demo(s: &mut State, answer: Result<Value, String>) {
    crate::resources::scene(s);
    s.selected = Some("pixel_tablet".into());
    s.foreground.device = s.selected.clone();
    s.foreground.header.apply(answer);
}

fn settings(s: &mut State) {
    demo(s, Ok(json!({"bundle_id": "com.android.settings", "activity": "com.android.settings.Settings"})));
}

fn none(s: &mut State) {
    demo(s, Ok(json!({"bundle_id": null})));
}

/// The device header's headless scenes.
pub static SCENES: &[crate::Scene] = &[("device-header", settings), ("device-header-none", none)];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn answer(id: &str) -> Result<Value, String> {
        Ok(json!({"bundle_id": id, "pid": 7, "activity": null}))
    }

    #[test]
    fn device_header_names_the_app_from_its_bundle_id() {
        let a = App::parse(&answer("com.android.settings").unwrap()).unwrap();
        assert_eq!((a.name.as_str(), a.bundle_id.as_str()), ("Settings", "com.android.settings"));
        assert_eq!(App::parse(&json!({"bundle_id": null})), None);
        assert_eq!(App::parse(&json!({"bundle_id": ""})), None);
        assert_eq!(App::parse(&json!({})), None);
    }

    #[test]
    fn device_header_shows_and_updates_from_a_fake_foreground() {
        let mut h = Header::default();
        assert!(h.app().is_none());
        assert!(h.apply(answer("com.apple.Preferences")));
        assert_eq!(h.app().map(|a| a.bundle_id.as_str()), Some("com.apple.Preferences"));
        assert!(!h.apply(answer("com.apple.Preferences")), "the same app is no change");
        assert!(h.apply(answer("com.apple.mobilesafari")));
        assert_eq!(h.app().map(|a| a.name.as_str()), Some("Mobilesafari"));
        assert!(h.apply(Err("no foreground".into())), "a failed read shows nothing");
        assert!(h.app().is_none());
    }

    #[test]
    fn device_header_reads_at_most_once_a_second_and_after_an_input() {
        let mut h = Header::default();
        assert!(h.due(0), "the first read is at once");
        h.started(0);
        assert!(!h.due(500) && !h.due(2999), "idle: nothing before the period");
        assert!(h.due(IDLE_MS));
        h.started(IDLE_MS);
        h.note_input(IDLE_MS + 100);
        assert!(!h.due(IDLE_MS + 300), "an input waits for the app to settle");
        assert!(!h.due(IDLE_MS + 500) || IDLE_MS + 500 >= IDLE_MS + MIN_GAP_MS);
        assert!(h.due(IDLE_MS + MIN_GAP_MS), "then reads, but not within a second of the last");
        h.started(IDLE_MS + MIN_GAP_MS);
        assert!(!h.due(IDLE_MS + MIN_GAP_MS + 1), "an input already read for asks nothing");
        // An input right after a read still waits out the second.
        h.note_input(IDLE_MS + MIN_GAP_MS + 10);
        assert!(!h.due(IDLE_MS + MIN_GAP_MS + 500));
        assert!(h.due(IDLE_MS + 2 * MIN_GAP_MS));
        assert!(h.wait_ms(IDLE_MS + MIN_GAP_MS + 500) <= MIN_GAP_MS);
    }

    #[test]
    fn device_header_scenes_render_the_app_or_nothing() {
        for (scene, shown) in [(settings as fn(&mut State), true), (none, false)] {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 900.0), Env::new(true, 2.0));
            rt.frame(0.0);
            for k in ["device-header", "device-header-app", "device-header-bundle"] {
                assert_eq!(rt.find(k).is_some(), shown, "{k}");
            }
        }
    }
}
