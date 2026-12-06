//! The iOS watch against a real booted iPhone simulator (#2119). Skipped unless `SIMEE_E2E_UDID`
//! names one:
//!
//! ```text
//! SIMEE_E2E_UDID=<udid> cargo test -p simee-coresim --test axwatch_e2e -- --ignored --nocapture --test-threads 1
//! ```
//!
//! `SIMEE_E2E_IDLE_S` sets how long the static screen is watched (default 60 s). Launches Settings,
//! watches it unchanged, taps a row the way simee's `tap` does (HID, then the dispatcher's poke),
//! taps another over HID with no poke, and presses the home button over HID with no poke (a
//! switch done outside simee).
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sim_core::a11y::A11yNode;
use sim_core::a11y::ios_ax::Observation;
use sim_core::a11y::watch::{Cause, pokes};
use sim_core::geometry::Point;
use sim_core::gesture::Phase;
use sim_core::hid::{Button, Direction};
use simee_coresim::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, Change, Context, Device, Watch};

fn udid() -> Option<String> {
    std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty())
}

/// The helper built for the device's simulator SDK, as a caller builds it.
fn helper(device: &Device) -> PathBuf {
    let sdk = sim_netshape::Sdk::for_runtime(&device.info().runtime_id).expect("an iOS runtime");
    let dir = sim_netshape::cache_dir();
    std::fs::create_dir_all(&dir).expect("cache dir");
    let plist = dir.join("axserver.entitlements");
    std::fs::write(&plist, AXSERVER_ENTITLEMENTS).expect("entitlements");
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    let source = format!("{AXSERVER_SOURCE}\n/* entitlements:\n{AXSERVER_ENTITLEMENTS}*/\n");
    sim_netshape::objc_tool(sdk, "axserver", &source, &["-framework", "Foundation", &section]).expect("builds")
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(all(c));
    }
    out
}

fn apps(o: &Observation) -> Vec<String> {
    let mut out: Vec<String> = o.windows.iter().filter_map(|w| w.bundle_id.clone()).collect();
    out.dedup();
    out
}

fn tap(device: &Device, n: &A11yNode) {
    let ty = device.device_type().expect("device type");
    let b = n.bounds.expect("bounds");
    let (x, y) = b.center();
    let at = Point { x: f64::from(x) / ty.screen_width, y: f64::from(y) / ty.screen_height };
    let hid = device.hid().expect("hid");
    hid.touch(at, Phase::Down).expect("down");
    std::thread::sleep(Duration::from_millis(60));
    hid.touch(at, Phase::Up).expect("up");
}

/// Each node as one line (window, key, role, label, value; bounds when `bounds`), to say what changed.
fn lines(o: &Observation, bounds: bool) -> std::collections::BTreeSet<String> {
    o.windows
        .iter()
        .flat_map(|w| {
            all(&w.root).into_iter().map(move |n| {
                let b = if bounds { format!(" {:?}", n.bounds) } else { String::new() };
                format!(
                    "{}/{} {:?} {:?} {:?}{b}",
                    w.bundle_id.as_deref().unwrap_or("?"),
                    n.native.get("key").map_or("?".into(), |k| k.to_string()),
                    n.role,
                    n.label,
                    n.value
                )
            })
        })
        .collect()
}

/// What differs between two screens, a few lines of it.
fn what_changed(before: &Observation, after: &Observation, structural: bool) -> String {
    let (a, b) = (lines(before, !structural), lines(after, !structural));
    let gone: Vec<&String> = a.difference(&b).take(4).collect();
    let new: Vec<&String> = b.difference(&a).take(4).collect();
    format!("{} gone {gone:?}, {} new {new:?}", a.difference(&b).count(), b.difference(&a).count())
}

fn describe(c: &Change, since: Instant) -> String {
    format!(
        "+{} ms (read {} ms): structural {}, settle {:?} {:?}, apps {:?}, causes {}",
        c.read_ended.duration_since(since).as_millis(),
        c.read_ended.duration_since(c.read_started).as_millis(),
        c.structural,
        c.settle,
        c.settled,
        apps(&c.observation),
        serde_json::to_string(&c.causes).expect("json")
    )
}

/// Changes until `done` holds for one, for up to 15 s: every change seen, the last the one that held.
fn until(watch: &mut Watch, what: &str, done: impl Fn(&Change) -> bool) -> Vec<Change> {
    let since = Instant::now();
    let deadline = since + Duration::from_secs(15);
    let mut seen = Vec::new();
    loop {
        let c = watch.next(deadline).expect("watches").unwrap_or_else(|| panic!("{what}: no change in 15 s"));
        eprintln!("{what}: {}", describe(&c, since));
        let held = done(&c);
        seen.push(c);
        if held {
            return seen;
        }
    }
}

/// Whether any of the changes names `cause`; whether all name only the device's notifications.
fn named(changes: &[Change], cause: &Cause) -> bool {
    changes.iter().any(|c| c.causes.causes.iter().any(|c| &c.cause == cause))
}

fn device_only(changes: &[Change]) -> bool {
    changes.iter().all(|c| c.causes.causes.iter().all(|c| matches!(c.cause, Cause::Accessibility { .. })))
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn a_tap_and_a_home_press_are_changes_and_a_static_screen_is_not() {
    let Some(udid) = udid() else { return };
    let idle = Duration::from_secs(std::env::var("SIMEE_E2E_IDLE_S").ok().and_then(|s| s.parse().ok()).unwrap_or(60));
    let set = std::env::var("SIMEE_IOS_DEVICE_SET").ok().filter(|s| !s.is_empty());
    let device = Context::open(set.as_deref()).expect("service").device(&udid).expect("device");
    eprintln!("{} {}", device.info().name, device.info().runtime_id);
    let program = helper(&device);

    // A static screen: nothing for `idle` from the moment the watch starts (a fresh boot included,
    // when the device was just booted).
    let started = Instant::now();
    let mut watch = Watch::start(&device, &program).expect("starts");
    eprintln!("watching in {} ms, settle {:?}, apps {:?}", started.elapsed().as_millis(), watch.settle_mode(), apps(watch.current()));
    let since = Instant::now();
    let mut changes = 0;
    let mut before = watch.current().clone();
    while let Some(c) = watch.next(since + idle).expect("watches") {
        changes += 1;
        eprintln!("idle: {}\n  {}", describe(&c, since), what_changed(&before, &c.observation, c.structural));
        before = c.observation;
    }
    eprintln!("idle {} s: {changes} changes, {} reads", idle.as_secs(), watch.reads() - 1);

    // Settings, launched by simee (a poke, as the dispatcher sends after `launch`).
    device.launch_with("com.apple.Preferences", &[], &[], true).expect("launch Settings");
    pokes::poke(&udid, Cause::simee("launch"));
    let seen = until(&mut watch, "launch", |c| {
        apps(&c.observation).iter().any(|a| a == "com.apple.Preferences")
            && c.observation.windows.iter().flat_map(|w| all(&w.root)).any(|n| n.label.as_deref() == Some("General"))
    });
    assert!(named(&seen, &Cause::simee("launch")));
    // Let the launch finish changing things, then the static check proper.
    while watch.next(Instant::now() + Duration::from_secs(3)).expect("watches").is_some() {}
    let reads = watch.reads();
    let since = Instant::now();
    let quiet = watch.next(since + idle).expect("watches");
    assert!(quiet.is_none(), "a static Settings screen changed: {}", describe(&quiet.expect("change"), since));
    eprintln!("static Settings {} s: no change, {} reads", idle.as_secs(), watch.reads() - reads);

    // simee's tap on General: HID, then the dispatcher's poke.
    let general = watch
        .current()
        .windows
        .iter()
        .flat_map(|w| all(&w.root))
        .find(|n| n.label.as_deref() == Some("General") && n.bounds.is_some())
        .cloned()
        .expect("General");
    tap(&device, &general);
    pokes::poke(&udid, Cause::simee("tap"));
    let seen =
        until(&mut watch, "tap", |c| c.observation.windows.iter().flat_map(|w| all(&w.root)).any(|n| n.label.as_deref() == Some("About")));
    assert!(named(&seen, &Cause::simee("tap")));

    // A tap outside simee (HID, nothing poked) on About: caught by the device's own notifications.
    while watch.next(Instant::now() + Duration::from_secs(2)).expect("watches").is_some() {}
    let about = watch
        .current()
        .windows
        .iter()
        .flat_map(|w| all(&w.root))
        .find(|n| n.label.as_deref() == Some("About") && n.bounds.is_some())
        .cloned()
        .expect("About");
    tap(&device, &about);
    let seen = until(&mut watch, "outside tap", |c| {
        c.observation.windows.iter().flat_map(|w| all(&w.root)).any(|n| n.label.as_deref() == Some("Model Name"))
    });
    assert!(device_only(&seen), "no simee cause");

    // Home over HID, nothing poked: the switch to SpringBoard is caught by the device's own notifications.
    while watch.next(Instant::now() + Duration::from_secs(2)).expect("watches").is_some() {}
    let hid = device.hid().expect("hid");
    hid.button(Button::Home, Direction::Down).expect("home down");
    std::thread::sleep(Duration::from_millis(80));
    hid.button(Button::Home, Direction::Up).expect("home up");
    let seen = until(&mut watch, "home", |c| !apps(&c.observation).iter().any(|a| a == "com.apple.Preferences"));
    assert!(device_only(&seen), "no simee cause");
}
