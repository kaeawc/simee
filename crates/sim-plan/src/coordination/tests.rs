#![allow(clippy::unwrap_used)]

use serde_json::Value;

use super::*;

const SCHEDULE_FEASIBILITY: &str = include_str!("../../tests/coordination/plan-schedule-feasibility-cases.json");
const COORDINATION_PARAMS: &str = include_str!("../../tests/coordination/plan-coordination-params-cases.json");

/// Run every case of a shared fixture: `valid` cases pass, invalid ones fail with exactly `message`.
/// A plan `Plan::parse` refuses fails the test by name; no case is skipped.
fn run_cases(fixture: &str) {
    let cases: Value = serde_json::from_str(fixture).unwrap();
    let cases = cases["cases"].as_array().unwrap();
    assert!(cases.iter().any(|c| c["expected"]["valid"] == true), "the fixture covers valid plans");
    assert!(cases.iter().any(|c| c["expected"]["valid"] == false), "the fixture covers invalid plans");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        // JSON is YAML.
        let plan = Plan::parse(&case["plan"].to_string()).unwrap_or_else(|e| panic!("{name}: Plan::parse refuses the plan: {e:?}"));
        let got = check(&plan);
        if case["expected"]["valid"] == true {
            assert_eq!(got, Ok(()), "{name}");
        } else {
            assert_eq!(got, Err(case["expected"]["message"].as_str().unwrap().to_string()), "{name}");
        }
    }
}

#[test]
fn schedule_feasibility_cases() {
    run_cases(SCHEDULE_FEASIBILITY);
}

#[test]
fn coordination_params_cases() {
    run_cases(COORDINATION_PARAMS);
}

fn event(lock: &str, step_index: usize) -> CoordinationEvent {
    CoordinationEvent { tool: "barrier".into(), lock: lock.into(), device_count: 2.0, step_index, unmodeled: false }
}

fn track(device: &str, events: Vec<CoordinationEvent>) -> CoordinationTrack {
    CoordinationTrack { device: device.into(), events }
}

fn abba() -> Vec<CoordinationTrack> {
    vec![track("A", vec![event("X", 0), event("Y", 1)]), track("B", vec![event("Y", 2), event("X", 3)])]
}

#[test]
fn budget_exhaustion_accepts() {
    assert!(find_unavoidable_deadlock(&abba(), 1).is_none());
}

#[test]
fn reports_the_stalled_devices() {
    let d = find_unavoidable_deadlock(&abba(), MAX_SCHEDULE_STATES).unwrap();
    let stalled: Vec<(&str, &str)> = d.stalled.iter().map(|s| (s.device.as_str(), s.event.lock.as_str())).collect();
    assert_eq!(stalled, [("A", "X"), ("B", "Y")]);
    assert!(d.finished.is_empty());
}

#[test]
fn components_group_tracks_sharing_a_lock() {
    let mut tracks = abba();
    tracks.push(track("C", vec![event("Z", 4)]));
    tracks.push(track("D", vec![event("Z", 5), event("W", 6)]));
    tracks.push(track("E", vec![event("W", 7)]));
    let names: Vec<Vec<&str>> =
        split_independent_components(&tracks).iter().map(|c| c.iter().map(|t| t.device.as_str()).collect()).collect();
    assert_eq!(names, [vec!["A", "B"], vec!["C", "D", "E"]]);
}

#[test]
fn an_unmodeled_event_skips_only_its_component() {
    let mut tainted = abba();
    tainted[0].events[0].unmodeled = true;
    assert!(find_unavoidable_deadlock(&tainted, MAX_SCHEDULE_STATES).is_none());

    let mut independent = vec![track("C", vec![CoordinationEvent { unmodeled: true, ..event("Z", 4) }]), track("D", vec![event("Z", 5)])];
    independent.extend(abba());
    let d = find_unavoidable_deadlock(&independent, MAX_SCHEDULE_STATES).unwrap();
    assert_eq!(d.stalled.iter().map(|s| s.device.as_str()).collect::<Vec<_>>(), ["A", "B"]);
}

#[test]
fn no_events_is_feasible() {
    assert!(find_unavoidable_deadlock(&[track("A", vec![])], MAX_SCHEDULE_STATES).is_none());
}

/// AutoMobile's seven independent AB-BA pairs: each pair is searched alone within the budget and
/// rejected, while one search over all fourteen tracks would run out of states and accept.
#[test]
fn the_budget_applies_per_component() {
    let cases: Value = serde_json::from_str(SCHEDULE_FEASIBILITY).unwrap();
    let case = cases["cases"].as_array().unwrap().iter().find(|c| c["name"].as_str().unwrap().contains("seven independent")).unwrap();
    let plan = Plan::parse(&case["plan"].to_string()).unwrap();
    assert!(check(&plan).is_err());

    let tracks = collect_tracks(&plan).unwrap();
    assert_eq!(tracks.len(), 14);
    assert!(search_component(&tracks, MAX_SCHEDULE_STATES).is_none(), "unsplit, the search hits the 10,000-state budget");
    let components = split_independent_components(&tracks);
    assert_eq!(components.len(), 7);
    for c in components {
        let owned: Vec<CoordinationTrack> = c.into_iter().cloned().collect();
        assert!(search_component(&owned, MAX_SCHEDULE_STATES).is_some());
    }
}

#[test]
fn numbers_print_like_ecmascript() {
    for (n, want) in [
        (0.0, "0"),
        (-0.0, "0"),
        (2.0, "2"),
        (-1.0, "-1"),
        (1.5, "1.5"),
        (0.0001, "0.0001"),
        (1e-6, "0.000001"),
        (1e-7, "1e-7"),
        (1.5e-7, "1.5e-7"),
        (123456789.0, "123456789"),
        (1e21, "1e+21"),
        (1.5e21, "1.5e+21"),
        (1e20, "100000000000000000000"),
        (2_147_483_647.0, "2147483647"),
    ] {
        assert_eq!(js_number(n), want);
    }
}

fn parse(steps: &str) -> Plan {
    Plan::parse(&format!("name: t\ndevices: [A, B]\nsteps:\n{steps}")).unwrap()
}

#[test]
fn reserved_namespace_comes_before_every_other_check() {
    let plan = parse("  - tool: barrier\n    params: {lock: L, __lockNamespace: x}\n    device: A\n");
    let err = check(&plan).unwrap_err();
    assert!(err.starts_with("step 0 (barrier) sets '__lockNamespace'"), "{err}");
}

#[test]
fn timeouts_are_checked() {
    let step = |t: &str| format!("  - {{tool: barrier, device: A, lock: L, deviceCount: 1, timeout: {t}}}\n");
    assert_eq!(check(&parse(&step("30000"))), Ok(()));
    let err = check(&parse(&step("2147483648"))).unwrap_err();
    assert!(err.starts_with("barrier step 0 declares 'timeout' of 2147483648, which must be"), "{err}");
    let err = check(&parse(&step("\"5\""))).unwrap_err();
    assert!(err.contains("of \"5\","), "{err}");
}

#[test]
fn a_lock_shared_between_the_tools_is_refused() {
    let plan = parse(
        "  - {tool: barrier, device: A, lock: S, deviceCount: 1}\n  - {tool: criticalSection, device: B, lock: S, deviceCount: 1, steps: []}\n",
    );
    let err = check(&plan).unwrap_err();
    assert!(err.starts_with("lock name \"S\" is used by both a criticalSection step and a barrier step."), "{err}");
}

#[test]
fn barrier_count_checks_run_in_order() {
    let step = |d: &str, n: u32| format!("  - {{tool: barrier, device: {d}, lock: L, deviceCount: {n}}}\n");
    // Mixed counts: reported before the distinct-device shortfall.
    let err = check(&parse(&format!("{}{}", step("A", 2), step("B", 3)))).unwrap_err();
    assert!(err.starts_with("barrier lock \"L\" is reused with inconsistent deviceCount values (2, 3)."), "{err}");
    // One device, two arrivals, count 2: not enough distinct devices.
    let err = check(&parse(&format!("{}{}", step("A", 2), step("A", 2)))).unwrap_err();
    assert!(err.starts_with("barrier lock \"L\" declares deviceCount=2 but only 1 distinct device (A)"), "{err}");
    // Three arrivals, count 2: an incomplete generation.
    let err = check(&parse(&format!("{}{}{}", step("A", 2), step("B", 2), step("A", 2)))).unwrap_err();
    assert!(err.contains("has 3 total arrivals across the plan, which is not a multiple of its deviceCount=2"), "{err}");
    // A,A,A,B,B,B... excess: A arrives three times with two generations.
    let steps = format!("{}{}{}{}", step("A", 2), step("A", 2), step("A", 2), step("B", 2));
    let err = check(&parse(&steps)).unwrap_err();
    assert!(err.contains("has 2 generations available (deviceCount=2, 4 total arrivals), but device \"A\" arrives 3 times."), "{err}");
}

#[test]
fn a_plan_without_coordination_passes() {
    assert_eq!(check(&parse("  - {tool: pressButton, device: A, button: home}\n")), Ok(()));
}
