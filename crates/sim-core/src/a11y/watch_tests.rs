use std::sync::mpsc;

use super::*;
use crate::a11y::Role;
use crate::a11y::ios_ax::{Window, WindowKind};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn tap() -> Cause {
    Cause::simee("tap")
}

fn touches() -> Cause {
    Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(42))
}

#[test]
fn nothing_is_due_without_a_trigger() {
    let d = Debounce::default();
    assert!(!d.pending());
    assert_eq!(d.due(Settle::Quiet), None);
    assert_eq!(d.due(Settle::Actions), None);
}

#[test]
fn a_quiet_read_waits_until_triggers_stop() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(300)));
    // Each trigger pushes the read back to 300 ms after it...
    d.trigger(t0 + ms(200), touches());
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(500)));
    // ...but never past 2 s after the first.
    for i in 1..=20 {
        d.trigger(t0 + ms(200 * i), touches());
    }
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(2000)));
}

#[test]
fn settled_by_actions_reads_without_the_quiet_wait() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    d.trigger(t0 + ms(1), touches());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(5)));
}

#[test]
fn reads_start_at_most_every_interval() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 1);
    d.trigger(t0 + ms(10), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(250)));
    // A trigger long after the last read waits only the quick delay.
    let mut d = Debounce::default();
    d.base(t0, 1, 1);
    d.trigger(t0 + ms(1000), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1005)));
}

#[test]
fn an_unchanged_structure_opens_the_animation_window() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 10);
    d.trigger(t0 + ms(300), tap());
    d.begin_read(t0 + ms(305));
    // Boxes moved, nothing else did: a change, not a structural one, and an animation.
    let (outcome, causes) = d.end_read(t0 + ms(320), 1, 11);
    assert_eq!(outcome, Outcome::Changed { structural: false });
    assert_eq!(causes.causes, vec![CauseCount { cause: tap(), count: 1 }]);
    d.trigger(t0 + ms(330), touches());
    // The interval says 555 ms; the window ends at 420 ms; a later window wins over the interval.
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(555)));
    d.begin_read(t0 + ms(555));
    assert_eq!(d.end_read(t0 + ms(600), 1, 11).0, Outcome::Same);
    d.trigger(t0 + ms(601), touches());
    d.begin_read(t0 + ms(900));
    // The animation window outlasts the interval here.
    let (outcome, _) = d.end_read(t0 + ms(1200), 1, 11);
    assert_eq!(outcome, Outcome::Same);
    d.trigger(t0 + ms(1201), touches());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1300)));
}

#[test]
fn a_structural_change_closes_the_window_and_says_so() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 10);
    d.trigger(t0 + ms(400), tap());
    d.begin_read(t0 + ms(405));
    assert_eq!(d.end_read(t0 + ms(420), 1, 10).0, Outcome::Same);
    d.trigger(t0 + ms(430), touches());
    d.begin_read(t0 + ms(655));
    let (outcome, causes) = d.end_read(t0 + ms(670), 2, 20);
    assert_eq!(outcome, Outcome::Changed { structural: true });
    // Only the causes of the read that found it: the tap's read found nothing.
    assert_eq!(causes.causes, vec![CauseCount { cause: touches(), count: 1 }]);
    d.trigger(t0 + ms(1000), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1005)));
}

#[test]
fn triggers_during_a_read_wait_for_the_next() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    d.begin_read(t0 + ms(300));
    assert!(!d.pending());
    d.trigger(t0 + ms(310), touches());
    let (_, causes) = d.end_read(t0 + ms(330), 2, 2);
    assert_eq!(causes.causes.len(), 1);
    assert!(d.pending());
    d.begin_read(t0 + ms(640));
    let (_, causes) = d.end_read(t0 + ms(650), 3, 3);
    assert_eq!(causes.causes, vec![CauseCount { cause: touches(), count: 1 }]);
}

#[test]
fn causes_merge_by_value_in_first_seen_order_and_cap() {
    let mut c = Causes::default();
    c.add(touches());
    c.add(tap());
    c.add(touches());
    c.add(Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(43)));
    assert_eq!(c.causes.iter().map(|c| c.count).collect::<Vec<_>>(), vec![2, 1, 1]);
    assert_eq!(c.causes[1].cause, tap());
    for i in 0..30 {
        c.add(Cause::accessibility(1001, None, Some(i)));
    }
    assert_eq!(c.causes.len(), Causes::MAX);
    assert_eq!(c.dropped, 30 - (Causes::MAX as u32 - 3));
    let mut other = Causes::default();
    other.add(tap());
    other.add(tap());
    c.merge(other);
    assert_eq!(c.causes[1].count, 3);
}

#[test]
fn causes_serialize_with_their_source_and_count() {
    let mut c = Causes::default();
    c.add(tap());
    c.add(touches());
    c.add(Cause::accessibility(1021, None, None));
    assert_eq!(
        serde_json::to_value(&c).expect("json"),
        json!({"causes": [
            {"source": "simee", "method": "tap", "count": 1},
            {"source": "accessibility", "notification": 4002, "name": "event", "event": "TouchEventsCompleted", "pid": 42, "count": 1},
            {"source": "accessibility", "notification": 1021, "name": "app_switched", "count": 1},
        ]})
    );
}

#[test]
fn every_watched_notification_has_a_name_and_1025_isnt_watched() {
    for n in IOS_NOTIFICATIONS {
        assert_ne!(notification_name(n), "other", "{n}");
    }
    assert!(!IOS_NOTIFICATIONS.contains(&1025));
}

fn window(label: &str, bounds: crate::a11y::Bounds, ax: &str) -> Window {
    let mut root = A11yNode::new(Role::Group);
    let mut b = A11yNode::new(Role::Button);
    b.label = Some(label.into());
    b.bounds = Some(bounds);
    b.native.insert("ax_id".into(), json!(ax));
    b.native.insert("key".into(), json!("k"));
    root.children.push(b);
    Window {
        pid: 9,
        bundle_id: Some("a.b".into()),
        kind: WindowKind::Application,
        class: Some("UIWindow".into()),
        bounds: None,
        focused: true,
        root,
    }
}

fn obs(w: Window) -> Observation {
    Observation { windows: vec![w], focus: None, errors: vec![], enabled_app_accessibility: false, helper_ms: 1.0 }
}

#[test]
fn hashes_tell_moves_from_changes_and_ignore_ax_identity() {
    let b = crate::a11y::Bounds { x: 0, y: 0, width: 10, height: 10 };
    let moved = crate::a11y::Bounds { x: 5, ..b };
    let (s, f) = observation_hashes(&obs(window("OK", b, "{pid=9} {uid=1}")));
    // A rebuilt element (new AX identity) and a slower read hash the same.
    let mut again = obs(window("OK", b, "{pid=9} {uid=2}"));
    again.helper_ms = 50.0;
    assert_eq!(observation_hashes(&again), (s, f));
    let (s2, f2) = observation_hashes(&obs(window("OK", moved, "{pid=9} {uid=1}")));
    assert_eq!(s2, s, "a move keeps the structure");
    assert_ne!(f2, f);
    let (s3, f3) = observation_hashes(&obs(window("Cancel", b, "{pid=9} {uid=1}")));
    assert_ne!(s3, s);
    assert_ne!(f3, f);
}

#[test]
fn the_helpers_watch_frames_parse() {
    assert_eq!(
        parse_ios_watch(br#"{"t":"watching","automation":false,"enabled_app_accessibility":true}"#),
        Ok(IosWatchMessage::Watching { automation: false, enabled_app_accessibility: true })
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"trigger","n":4002,"pid":42,"event":"TouchEventsCompleted","ms":12.5}"#),
        Ok(IosWatchMessage::Trigger(touches()))
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"trigger","n":1021,"pid":0}"#),
        Ok(IosWatchMessage::Trigger(Cause::accessibility(1021, None, None)))
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"settle","automation":true,"apps":1,"idle":1,"animations_done":1,"ms":2.6}"#),
        Ok(IosWatchMessage::Settled(Settled { automation: true, apps: 1, idle: 1, animations_done: 1, ms: 3 }))
    );
    assert!(
        parse_ios_watch(br#"{"t":"error","code":"unavailable","message":"AXObserverCreate"}"#)
            .expect_err("refused")
            .contains("AXObserverCreate")
    );
    assert!(parse_ios_watch(br#"{"t":"trigger"}"#).is_err());
    assert!(parse_ios_watch(br#"{"t":"later"}"#).is_err());
    assert!(parse_ios_watch(b"x").is_err());
    let req: Value = serde_json::from_slice(&ios_settle_request(Some(7), 900)).expect("json");
    assert_eq!(req, json!({"op": "settle", "springboard": 7, "wait_ms": 900}));
    let req: Value = serde_json::from_slice(&ios_watch_request()).expect("json");
    assert_eq!(req, json!({"op": "watch"}));
}

#[test]
fn pokes_reach_only_the_devices_watchers_while_subscribed() {
    // Device names unique to this test: the registry is the process's.
    let (tx, rx) = mpsc::channel();
    let (other_tx, other_rx) = mpsc::channel();
    let sub = pokes::subscribe("watch-test-A", tx);
    let other = pokes::subscribe("watch-test-B", other_tx);
    assert!(pokes::any());
    pokes::poke("watch-test-A", tap());
    assert_eq!(rx.try_recv(), Ok(pokes::Event::Trigger(tap())));
    assert!(other_rx.try_recv().is_err());
    drop(sub);
    pokes::poke("watch-test-A", tap());
    assert!(rx.try_recv().is_err());
    drop(other);
}
