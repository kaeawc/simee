use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};

use super::*;
use crate::methods;

/// An observe frame of one window whose root's label is `label`, read `seq`.
fn frame(seq: u64, label: &str) -> Value {
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e1", "seq": seq,
        "captured_ns": 1, "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3, "displays": [], "focus": null,
        "windows": [{"id": 1, "kind": "app", "hash": "h", "root": {"key": "k", "label": label, "children": []}}]
    })
}

/// A diff frame from read `seq - 1` to `seq` (its content doesn't matter to the feed).
fn diff(seq: u64) -> Value {
    json!({"wire": 1, "frame": "diff", "epoch": "e1", "seq": seq, "base_seq": seq - 1, "windows": {"added": [], "removed": [], "changed": []}})
}

enum Step {
    /// A diff and the whole frame after it.
    Diff(Value, Value),
    /// A whole frame that replaced what the stream held.
    Reset(Value),
    Fail(String),
}

/// A reader whose watches give what the test sends them.
#[derive(Clone, Default)]
struct Fake {
    watches: Arc<AtomicUsize>,
    senders: Arc<Mutex<Vec<Sender<Step>>>>,
    /// What `observe` and `watch` refuse with, when set.
    refuse: Arc<Mutex<Option<String>>>,
}

impl Fake {
    /// Sends `step` to the latest watch.
    fn send(&self, step: Step) {
        let senders = self.senders.lock().expect("lock");
        senders.last().expect("a watch").send(step).expect("the stream is there");
    }

    fn watches(&self) -> usize {
        self.watches.load(Ordering::SeqCst)
    }
}

struct FakeStream {
    rx: Receiver<Step>,
    frame: Frame,
}

impl Reader for Fake {
    fn observe(&mut self, _: &str) -> Result<Value, String> {
        match self.refuse.lock().expect("lock").clone() {
            Some(e) => Err(e),
            None => Ok(frame(7, "now")),
        }
    }

    fn watch(&mut self, _: &str) -> Result<Box<dyn Stream>, String> {
        if let Some(e) = self.refuse.lock().expect("lock").clone() {
            return Err(e);
        }
        self.watches.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        self.senders.lock().expect("lock").push(tx);
        Ok(Box::new(FakeStream { rx, frame: Frame::new(&frame(1, "first")).expect("frame") }))
    }
}

impl Stream for FakeStream {
    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(Step::Diff(d, f)) => {
                self.frame = Frame::new(&f)?;
                Ok(Some(Change::Diff(d)))
            }
            Ok(Step::Reset(f)) => {
                self.frame = Frame::new(&f)?;
                Ok(Some(Change::Reset))
            }
            Ok(Step::Fail(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("extract: the fake went away".into()),
        }
    }
}

/// A device name no other test's feed has (feeds are per process).
fn device(tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

fn watch(fake: &mut Fake, device: &str, params: Value) -> Value {
    call(fake, Platform::Android, device, "watch", &params).unwrap_or_else(|e| panic!("watch {params}: {e}"))
}

fn cursor(answer: &Value) -> String {
    answer["cursor"].as_str().expect("a cursor").to_owned()
}

/// Polls with `at` until a frame comes (or 5 s pass): the feed's thread takes a change a moment
/// after the fake sends it.
fn next_frames(fake: &mut Fake, device: &str, at: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let answer = watch(fake, device, json!({"cursor": at, "wait_ms": 1000}));
        if !answer["frames"].as_array().expect("frames").is_empty() || answer.get("ended").is_some() || Instant::now() > deadline {
            return answer;
        }
    }
}

#[test]
fn watch_args_default_cap_and_refuse() {
    assert_eq!(watch_args(&json!({})), Ok(WatchArgs { cursor: None, wait: Duration::ZERO, stop: false }));
    let a = watch_args(&json!({"cursor": "5:2", "wait_ms": 250})).expect("args");
    assert_eq!((a.cursor.as_deref(), a.wait), (Some("5:2"), Duration::from_millis(250)));
    // Over the cap waits the cap, as prefs_watch does.
    assert_eq!(watch_args(&json!({"cursor": "5:2", "wait_ms": 600_000})).expect("args").wait, MAX_WAIT);
    assert_eq!(watch_args(&json!({"cursor": null, "wait_ms": null})).expect("args").cursor, None);
    for (bad, says) in [
        (json!({"wait_ms": -1}), "wait_ms"),
        (json!({"wait_ms": 1.5}), "wait_ms"),
        (json!({"wait_ms": "10"}), "wait_ms"),
        (json!({"cursor": 3}), "cursor"),
        (json!({"cursor": ""}), "empty"),
        (json!({"stop": true}), "`stop` needs the `cursor`"),
        (json!({"cursor": "1:0", "stop": "yes"}), "stop"),
    ] {
        let e = watch_args(&bad).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
    assert!(watch_args(&json!({"cursor": "1:0", "stop": true})).expect("args").stop);
}

#[test]
fn errors_carry_a_code() {
    let busy = "the UI server couldn't start: another UiAutomation client holds the device's accessibility connection (uiautomator): x";
    assert_eq!(reader_error(busy.into()), format!("busy: {busy}"));
    assert!(reader_error("the UI server refused `observe` (busy): held".into()).starts_with("busy: "));
    assert!(reader_error("the UI server needs API 29 or later; this device is API 28".into()).starts_with("unsupported: "));
    assert!(reader_error("the UI server closed the connection".into()).starts_with("extract: "));
    // One code, never two.
    assert_eq!(coded(code::EXTRACT, "not_booted: pixel isn't running"), "not_booted: pixel isn't running");
    assert_eq!(coded(code::EXTRACT, "busyness: x"), "extract: busyness: x");
}

#[test]
fn ios_says_not_yet_with_its_issue() {
    let mut s = Session::default();
    for method in METHODS {
        let e = call(s.reader(Platform::Ios), Platform::Ios, "booted", method, &json!({})).expect_err(method);
        assert!(e.starts_with("unsupported: ") && e.contains("#2118"), "{method}: {e}");
    }
    // `stop` too: it says the platform has no reader, not that a feed ended.
    let e =
        call(s.reader(Platform::Ios), Platform::Ios, "booted", "watch", &json!({"cursor": "1:0", "stop": true})).expect_err("stop on iOS");
    assert!(e.starts_with("unsupported: ") && e.contains("#2118"), "{e}");
}

#[test]
fn a_start_failure_is_not_built_only_when_the_dex_cant_be_built() {
    let unbuildable = || Err("the UI server is compiled on this host and found no javac: install a JDK".to_owned());
    let e = start_error("no javac".into(), false, unbuildable);
    assert!(e.starts_with("not_built: ") && e.contains("found no javac"), "{e}");
    // The host holds the dex, or it builds: the failure was something else, and says so.
    let closed = "the UI server closed the connection";
    assert_eq!(start_error(closed.into(), true, || panic!("a cached dex isn't built")), format!("extract: {closed}"));
    assert_eq!(start_error(closed.into(), false, || Ok("x.dex".into())), format!("extract: {closed}"));
    // A busy or too-old device keeps its code without building anything.
    let busy = "another UiAutomation client holds the device's accessibility connection";
    assert!(start_error(busy.into(), false, || panic!("not built for busy")).starts_with("busy: "));
    let old = "the UI server needs API 29 or later; this device is API 28";
    assert!(start_error(old.into(), false, || panic!("not built for an old device")).starts_with("unsupported: "));
}

#[test]
fn observe_reads_and_passes_the_readers_error_through() {
    let mut fake = Fake::default();
    let dev = device("observe");
    let got = call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect("observe");
    assert_eq!((got["wire"].as_u64(), got["frame"].as_str(), got["seq"].as_u64()), (Some(1), Some("observe"), Some(7)));
    *fake.refuse.lock().expect("lock") = Some("busy: another UiAutomation client holds it".into());
    let e = call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect_err("refused");
    assert!(e.starts_with("busy: "), "{e}");
    // A watch that can't start leaves no feed behind: the next call tries again.
    let e = call(&mut fake, Platform::Android, &dev, "watch", &json!({})).expect_err("refused");
    assert!(e.starts_with("busy: "), "{e}");
    *fake.refuse.lock().expect("lock") = None;
    assert_eq!(watch(&mut fake, &dev, json!({}))["frames"][0]["seq"], 1);
}

#[test]
fn a_cursor_gives_the_diffs_after_it_and_joining_gives_the_frame_now() {
    let mut fake = Fake::default();
    let dev = device("cursor");
    let first = watch(&mut fake, &dev, json!({}));
    assert_eq!(first["frames"].as_array().map(Vec::len), Some(1));
    assert_eq!((first["frames"][0]["frame"].as_str(), first["frames"][0]["seq"].as_u64()), (Some("observe"), Some(1)));
    assert!(first.get("reset").is_none() && first.get("ended").is_none(), "{first}");
    let c0 = cursor(&first);

    // Nothing yet: frames [] at once with no wait, and after the wait with one.
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["frames"], json!([]));
    let started = Instant::now();
    let waited = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 150}));
    assert!(started.elapsed() >= Duration::from_millis(140), "{:?}", started.elapsed());
    assert_eq!((waited["frames"].clone(), cursor(&waited)), (json!([]), c0.clone()));

    fake.send(Step::Diff(diff(2), frame(2, "second")));
    let got = next_frames(&mut fake, &dev, &c0);
    assert_eq!(got["frames"], json!([diff(2)]));
    let c1 = cursor(&got);
    assert_ne!(c1, c0);

    fake.send(Step::Diff(diff(3), frame(3, "third")));
    // The old cursor still reaches: both diffs, oldest first.
    let deadline = Instant::now() + Duration::from_secs(5);
    let both = loop {
        let a = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 100}));
        if a["frames"].as_array().map(Vec::len) == Some(2) || Instant::now() > deadline {
            break a;
        }
    };
    assert_eq!(both["frames"], json!([diff(2), diff(3)]));
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c1}))["frames"], json!([diff(3)]));

    // A second watcher joins the same feed and starts from the frame as of now.
    let joined = watch(&mut fake, &dev, json!({}));
    assert_eq!(fake.watches(), 1, "one reader watch per device");
    assert_eq!(joined["frames"][0]["windows"][0]["root"]["label"], "third");
    assert_eq!(joined["frames"][0]["seq"], 3);
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": cursor(&joined)}))["frames"], json!([]));
}

#[test]
fn a_cursor_the_feed_no_longer_holds_is_reset_with_the_whole_frame() {
    let mut fake = Fake::default();
    let dev = device("reset");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let (feed, _) = parse_cursor(&c0).expect("a cursor");
    for stale in ["garbage".to_owned(), format!("{}:0", feed + 1), format!("{feed}:99")] {
        let a = watch(&mut fake, &dev, json!({"cursor": stale}));
        assert_eq!(a["reset"], true, "{stale}: {a}");
        assert_eq!(a["frames"][0]["frame"], "observe");
        assert_eq!(cursor(&a), c0, "the reset's cursor is the feed's now");
    }
    // The reader resent its frame whole: cursors from before it can't take diffs.
    fake.send(Step::Diff(diff(2), frame(2, "second")));
    let c1 = cursor(&next_frames(&mut fake, &dev, &c0));
    fake.send(Step::Reset(frame(9, "whole")));
    let a = next_frames(&mut fake, &dev, &c1);
    assert_eq!(a["reset"], true, "{a}");
    assert_eq!((a["frames"][0]["seq"].as_u64(), a["frames"][0]["windows"][0]["root"]["label"].as_str()), (Some(9), Some("whole")));
    let c2 = cursor(&a);
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["reset"], true);
    // From the reset on, diffs again.
    fake.send(Step::Diff(diff(10), frame(10, "after")));
    assert_eq!(next_frames(&mut fake, &dev, &c2)["frames"], json!([diff(10)]));
}

#[test]
fn diffs_dropped_past_the_feeds_bytes_reset_a_caller_behind_them() {
    let mut fake = Fake::default();
    let stream = fake.watch("x").expect("a stream");
    let one = serde_json::to_vec(&diff(2)).expect("bytes").len();
    let feed = Feed::start(stream, one * 2, FEED_IDLE).expect("feed");
    let c0 = feed.poll(None, Duration::ZERO)["cursor"].as_str().expect("cursor").to_owned();
    for seq in 2..=4 {
        fake.send(Step::Diff(diff(seq), frame(seq, "n")));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while feed.state().head < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let a = feed.poll(Some(&c0), Duration::ZERO);
    assert_eq!(a["reset"], true, "diff 2 went: {a}");
    assert_eq!(a["frames"][0]["seq"], 4);
    let at_one = format!("{}:1", feed.id);
    assert_eq!(feed.poll(Some(&at_one), Duration::ZERO)["frames"], json!([diff(3), diff(4)]));
    feed.end(None);
}

#[test]
fn a_reader_that_fails_ends_the_feed_with_why_and_the_next_call_starts_anew() {
    let mut fake = Fake::default();
    let dev = device("fail");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    fake.send(Step::Fail("extract: the UI server closed the connection".into()));
    let a = next_frames(&mut fake, &dev, &c0);
    assert_eq!(a["ended"], true, "{a}");
    assert_eq!(a["error"], "extract: the UI server closed the connection");
    assert_eq!(a["frames"], json!([]));
    let again = watch(&mut fake, &dev, json!({}));
    assert!(again.get("ended").is_none(), "{again}");
    assert_eq!(fake.watches(), 2);
    assert_ne!(cursor(&again), c0);
}

#[test]
fn stop_ends_the_feed_now_and_a_stale_cursor_stops_nothing() {
    let mut fake = Fake::default();
    let dev = device("stop");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let (feed, _) = parse_cursor(&c0).expect("cursor");
    for stale in [format!("{}:0", feed + 1), "x".to_owned()] {
        let not_it = watch(&mut fake, &dev, json!({"cursor": stale, "stop": true}));
        assert!(not_it.get("ended").is_none(), "{stale}: {not_it}");
        assert_eq!(not_it["stopped"], false, "{stale}: {not_it}");
        assert!(not_it["note"].as_str().is_some_and(|n| n.contains("names no watch feed")), "{stale}: {not_it}");
    }
    assert!(watch(&mut fake, &dev, json!({"cursor": c0})).get("ended").is_none(), "a stale cursor stopped the feed");
    let stopped = watch(&mut fake, &dev, json!({"cursor": c0, "stop": true}));
    assert_eq!((stopped["ended"].clone(), stopped["stopped"].clone(), stopped["frames"].clone()), (json!(true), json!(true), json!([])));
    // Stopping it again stops nothing, and says the feed had ended.
    let again = watch(&mut fake, &dev, json!({"cursor": c0, "stop": true}));
    assert!(again.get("ended").is_none() && again["stopped"] == false, "{again}");
    assert!(again["note"].as_str().is_some_and(|n| n.contains("already ended")), "{again}");
    // Its cursor reads that it ended, without starting a feed.
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["ended"], true);
    assert_eq!(fake.watches(), 1);
    watch(&mut fake, &dev, json!({}));
    assert_eq!(fake.watches(), 2, "a call without a cursor after a stop starts a new feed");
}

#[test]
fn a_waiting_caller_wakes_when_the_feed_ends() {
    let mut fake = Fake::default();
    let dev = device("wake");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let sender = fake.clone();
    let failing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        sender.send(Step::Fail("extract: gone".into()));
    });
    let started = Instant::now();
    let a = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 10_000}));
    failing.join().expect("the failing thread");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(a["ended"], true, "{a}");
}

#[test]
fn a_feed_nobody_reads_ends_on_its_own() {
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x").expect("stream"), FEED_BYTES, Duration::from_millis(40)).expect("feed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !feed.state().ended && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(feed.state().ended);
    assert!(feed.state().error.is_none(), "idle isn't an error");
}

#[test]
fn a_caller_back_after_its_feed_went_idle_reads_that_it_ended() {
    // The process's feeds, with a 40 ms idle time instead of 5 minutes.
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, Duration::from_millis(40), MAX_FEEDS)));
    let fake = Fake::default();
    let mut reader = fake.clone();
    let dev = device("idle");
    let mut call = |params: Value| {
        call_with(&feeds, &mut reader, Platform::Android, &dev, "watch", &params).unwrap_or_else(|e| panic!("watch {params}: {e}"))
    };
    let c0 = cursor(&call(json!({})));
    // Gone for many idle times: the feed ended on its own.
    std::thread::sleep(Duration::from_millis(400));
    let back = call(json!({"cursor": c0, "wait_ms": 1000}));
    assert_eq!((back["ended"].clone(), back["frames"].clone()), (json!(true), json!([])), "{back}");
    assert!(back.get("reset").is_none() && back.get("error").is_none(), "idle is no error, and no reset: {back}");
    assert_eq!(cursor(&back), c0);
    // Asking again still says so, and starts nothing.
    assert_eq!(call(json!({"cursor": c0}))["ended"], true);
    assert_eq!(fake.watches(), 1, "the ended feed's cursor started no reader watch");
    // Without a cursor, a new feed; the old cursor still reads that its feed ended.
    let fresh = call(json!({}));
    assert!(fresh.get("ended").is_none() && cursor(&fresh) != c0, "{fresh}");
    assert_eq!(fake.watches(), 2);
    assert_eq!(call(json!({"cursor": c0}))["ended"], true);
}

/// A session with one Android AVD, `pixel`, not running.
fn avd_session(tag: &str) -> (methods::Session, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("sim-api-observe-{}", device(tag)));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    (methods::Session::with_android(android), root)
}

#[test]
fn the_api_routes_both_methods_to_the_devices_reader() {
    let (mut s, root) = avd_session("api");
    // The real Android reader: a device that isn't running says so, with its code.
    for method in METHODS {
        let e = methods::call(&mut s, method, &json!({"device": "pixel"})).expect_err(method);
        assert!(e.starts_with("not_booted: ") && e.contains("pixel"), "{method}: {e}");
    }
    let fake = Fake::default();
    s.observe.android = Box::new(fake.clone());
    assert_eq!(methods::call(&mut s, "observe", &json!({"device": "pixel"})).expect("observe")["seq"], 7);
    let first = methods::call(&mut s, "watch", &json!({"device": "pixel"})).expect("watch");
    assert_eq!(first["frames"][0]["frame"], "observe");
    let e = methods::call(&mut s, "watch", &json!({"device": "pixel", "wait_ms": "soon"})).expect_err("bad wait");
    assert!(e.contains("wait_ms"), "{e}");
    let stopped = methods::call(&mut s, "watch", &json!({"device": "pixel", "cursor": cursor(&first), "stop": true})).expect("stop");
    assert_eq!((stopped["ended"].clone(), stopped["stopped"].clone()), (json!(true), json!(true)));
    assert_eq!(fake.watches(), 1);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn both_methods_are_listed_for_both_platforms() {
    for method in METHODS {
        assert_eq!(crate::platforms(method), &Platform::ALL, "{method}");
        assert!(crate::METHODS.iter().any(|(m, ..)| m == method), "{method} is in the method table");
    }
}
