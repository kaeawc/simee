#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::broker::pool::{self, Member, MemberState as S};
use crate::broker::requirement::{AvdProfile, OsDefault, OsSpec, PlatformDefaults, Precision, SystemImage};
use crate::form_factor::FormFactor as F;
use crate::platform::{AndroidOs, Platform, SubPlatform};

const NOW: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

fn platform_defaults(hardware: &str) -> PlatformDefaults {
    PlatformDefaults {
        form_factor: F::Phone,
        hardware: BTreeMap::from([(F::Phone, hardware.to_owned())]),
        os: OsDefault { selector: OsSpec::Exact("15".into()), preferred: "15".into() },
        os_by_form_factor: BTreeMap::new(),
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        defaults: Defaults {
            policy_version: "defaults-1".into(),
            ios: platform_defaults("com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"),
            android: platform_defaults("pixel_phone"),
        },
        catalog: Catalog {
            revision: "catalog-1".into(),
            profiles: vec![AvdProfile { id: "pixel_phone".into(), form_factor: Some(F::Phone), current: true }],
            system_images: vec![SystemImage {
                package: "system-images;android-35;google_apis;arm64-v8a".into(),
                sub_platform: SubPlatform::Android(AndroidOs::Mobile),
                os_version: Some("15".into()),
                precision: Precision::Major,
                api_level: 35,
                abi: "arm64-v8a".into(),
                flavor: "google_apis".into(),
                installed: true,
                current: true,
            }],
            host_abis: vec!["arm64-v8a".into()],
            ..Catalog::default()
        },
        limits: Limits::default(),
        sessions: 0,
        members: Vec::new(),
        samples: Samples::default(),
    }
}

fn request(mode: Mode) -> Request {
    Request { requirement: Requirement::new(Platform::Android), pool: None, admission: mode, timeout_s: 600 }
}

/// A member that matches the default request when `compatible`, else a tablet that doesn't.
fn member(id: &str, state: S, idle_since_s: u64, compatible: bool) -> Candidate {
    let mut m = Member::new(id, state, pool::Platform::Android);
    m.idle_since_s = idle_since_s;
    let mut profile = DeviceProfile::new(Platform::Android);
    profile.form_factor = Some(if compatible { F::Phone } else { F::Tablet });
    profile.hardware = Some("pixel_phone".into());
    profile.os_version = Some("15".into());
    profile.precision = Some(Precision::Major);
    Candidate { member: m, pool: "default".into(), profile }
}

fn with(members: Vec<Candidate>, session_cap: Option<u32>, device_cap: Option<u32>) -> Snapshot {
    let mut s = snapshot();
    s.members = members;
    s.limits = Limits { session_cap, device_cap };
    s
}

fn samples(ms: u64) -> Vec<Sample> {
    vec![Sample { at_ms: NOW - HOUR, ms }]
}

/// Create p50 300 + boot p50 200 = 500 ms; reset p90 as given.
fn timed(mut s: Snapshot, reset_ms: u64) -> Snapshot {
    s.samples = Samples { create_ms: samples(300), boot_ms: samples(200), reset_ms: samples(reset_ms) };
    s
}

fn outcome(s: &Snapshot, mode: Mode, verdict: Verdict) -> Outcome {
    decide(s, &request(mode), verdict, NOW).outcome
}

fn admit(s: &Snapshot) -> Outcome {
    outcome(s, Mode::Refuse, Verdict::Admit)
}

fn reuse(id: &str) -> Outcome {
    Outcome::Reuse { member: id.into(), unpark: false }
}

fn evict(id: &str) -> Outcome {
    Outcome::Evict { member: id.into() }
}

fn refused(o: Outcome) -> Code {
    match o {
        Outcome::Refuse(r) => r.code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// One test per step.

#[test]
fn step_1_an_unsatisfiable_requirement_is_refused_and_not_retryable() {
    let mut r = request(Mode::Wait);
    r.requirement.os = Some(OsSpec::Exact("99".into()));
    let d = decide(&snapshot(), &r, Verdict::Admit, NOW);
    let Outcome::Refuse(refusal) = &d.outcome else { panic!("{:?}", d.outcome) };
    assert_eq!((refusal.code, refusal.retryable(), refusal.retry_after_ms()), (Code::MissingRuntime, false, None));
    assert_eq!(refusal.to_json()["code"], "missing_runtime");
    assert!(refusal.to_json().get("retry_after_ms").is_none());
    assert_eq!((d.normalized, d.resolved), (None, None));
    assert_eq!(d.checks.len(), 1);
}

#[test]
fn step_1_an_invalid_requirement_is_refused_before_any_cap() {
    let s = with(vec![member("idle", S::Idle, 1, true)], Some(0), Some(0));
    let mut r = request(Mode::Wait);
    r.requirement.state = Some(String::new());
    let d = decide(&s, &r, Verdict::Backoff, NOW);
    assert_eq!(refused(d.outcome.clone()), Code::InvalidRequirement);
    assert_eq!(d.checks.iter().map(|c| c.step).collect::<Vec<_>>(), [Step::Requirement]);
    let Outcome::Refuse(refusal) = d.outcome else { unreachable!() };
    assert_eq!(refusal.to_json()["field"], "state");
}

#[test]
fn step_1_a_resolved_requirement_is_kept_on_the_decision() {
    let d = decide(&snapshot(), &request(Mode::Wait), Verdict::Admit, NOW);
    assert_eq!(d.outcome, Outcome::Create);
    assert_eq!(d.resolved.unwrap().hardware, "pixel_phone");
    assert_eq!(d.normalized.unwrap().form_factor, F::Phone);
}

#[test]
fn step_2_session_cap_waits_or_refuses_retryable() {
    let mut s = with(vec![member("idle", S::Idle, 1, true)], Some(2), None);
    s.sessions = 2;
    assert_eq!(outcome(&s, Mode::Wait, Verdict::Admit), Outcome::Wait { wait: WaitFor::SessionCap, max_ms: 600_000 });
    let Outcome::Refuse(r) = outcome(&s, Mode::Refuse, Verdict::Admit) else { panic!() };
    assert_eq!((r.code, r.retryable(), r.retry_after_ms()), (Code::SessionCap, true, Some(SESSION_CAP_RETRY_AFTER_MS)));
    assert_eq!(r.to_json()["retry_after_ms"], json!(SESSION_CAP_RETRY_AFTER_MS));
    s.sessions = 1;
    assert_eq!(admit(&s), reuse("idle"), "below the cap");
}

#[test]
fn step_3_reuses_an_idle_matching_member_and_unparks_it() {
    let mut m = member("warm", S::Idle, 1, true);
    m.member.parked = true;
    let s = with(vec![m], None, None);
    let d = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW);
    assert_eq!(d.outcome, Outcome::Reuse { member: "warm".into(), unpark: true });
    assert_eq!(d.admission(), Some(Admission::Reuse));
}

#[test]
fn step_3_reuse_is_admitted_under_every_verdict() {
    let s = with(vec![member("warm", S::Idle, 1, true)], None, None);
    for verdict in [Verdict::Admit, Verdict::Hold, Verdict::Backoff] {
        for mode in [Mode::Wait, Mode::Refuse] {
            assert_eq!(outcome(&s, mode, verdict), reuse("warm"), "{verdict:?} {mode:?}");
        }
    }
}

#[test]
fn step_3_never_reuses_a_lost_stale_quarantined_or_other_pool_member() {
    let mut lost = member("lost", S::Idle, 1, true);
    lost.member.lost = true;
    let mut stale = member("stale", S::Idle, 2, true);
    stale.member.liveness = Liveness::Stale;
    let quarantined = member("quarantined", S::Quarantined, 3, true);
    let s = with(vec![lost, stale, quarantined], None, None);
    assert_eq!(admit(&s), Outcome::Create);

    let s = with(vec![member("warm", S::Idle, 1, true)], None, None);
    let mut r = request(Mode::Refuse);
    r.pool = Some("other".into());
    assert_eq!(decide(&s, &r, Verdict::Admit, NOW).outcome, Outcome::Create, "pinned to another pool");
    r.pool = Some("default".into());
    assert_eq!(decide(&s, &r, Verdict::Admit, NOW).outcome, reuse("warm"));
}

#[test]
fn step_4_waits_for_a_reset_faster_than_a_new_device() {
    let s = timed(with(vec![member("reset", S::Resetting, 0, true)], None, Some(4)), 400);
    let d = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW);
    assert_eq!(d.outcome, Outcome::Wait { wait: WaitFor::Reset { member: "reset".into() }, max_ms: 500 });
    assert_eq!(d.admission(), Some(Admission::Wait));
    let mut r = request(Mode::Wait);
    r.timeout_s = 0;
    let Outcome::Wait { max_ms, .. } = decide(&s, &r, Verdict::Admit, NOW).outcome else { panic!() };
    assert_eq!(max_ms, 0, "bounded by timeout_s too");
}

#[test]
fn step_4_does_not_wait_for_a_slow_reset_or_an_unsuitable_member() {
    for reset in [500, 800] {
        let s = timed(with(vec![member("reset", S::Resetting, 0, true)], None, None), reset);
        assert_eq!(admit(&s), Outcome::Create, "reset p90 {reset} is not below 500");
    }
    let s = timed(with(vec![member("reset", S::Resetting, 0, false)], None, None), 100);
    assert_eq!(admit(&s), Outcome::Create, "not matching");
    let s = timed(with(vec![member("reset", S::Resetting, 0, true)], None, None), 0);
    assert_eq!(admit(&s), Outcome::Create, "a zero estimate");
}

#[test]
fn step_4_the_reset_wait_is_off_with_no_samples() {
    let s = with(vec![member("reset", S::Resetting, 0, true)], None, None);
    let d = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW);
    assert_eq!(d.outcome, Outcome::Create);
    assert!(d.reasons().iter().any(|r| r.starts_with("reset_wait: off: no reset")), "{:?}", d.reasons());

    // Samples older than 24 h don't count.
    let mut s = timed(s, 100);
    for v in [&mut s.samples.create_ms, &mut s.samples.boot_ms, &mut s.samples.reset_ms] {
        v[0].at_ms = NOW - SAMPLE_WINDOW_MS - 1;
    }
    assert_eq!(admit(&s), Outcome::Create);
    // One phase missing turns it off too.
    let mut s = timed(with(vec![member("reset", S::Resetting, 0, true)], None, None), 100);
    s.samples.boot_ms.clear();
    assert_eq!(admit(&s), Outcome::Create);
}

#[test]
fn step_5_creates_under_admit() {
    let s = with(vec![member("busy", S::Assigned, 0, true), member("tablet", S::Idle, 1, false)], None, Some(3));
    let d = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW);
    assert_eq!((d.outcome.clone(), d.admission()), (Outcome::Create, Some(Admission::Create)));
    assert_eq!(
        d.checks.iter().map(|c| c.step).collect::<Vec<_>>(),
        [Step::Requirement, Step::SessionCap, Step::Reuse, Step::ResetWait, Step::DeviceCap, Step::Verdict],
        "every step is recorded"
    );
}

#[test]
fn step_5_at_device_cap_evicts_the_oldest_idle_member_of_any_pool() {
    let mut other = member("a-oldest", S::Idle, 1, false);
    other.pool = "other-pool".into();
    let s = with(vec![member("z-oldest", S::Idle, 1, false), other, member("newer", S::Idle, 2, false)], None, Some(3));
    let d = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW);
    assert_eq!(d.outcome, evict("a-oldest"));
    assert_eq!(d.admission(), Some(Admission::EvictThenCreate));
}

#[test]
fn step_5_at_device_cap_with_none_idle_waits_or_refuses() {
    let s = with(vec![member("busy", S::Assigned, 0, true), member("creating", S::Creating, 0, false)], None, Some(2));
    assert_eq!(outcome(&s, Mode::Wait, Verdict::Admit), Outcome::Wait { wait: WaitFor::DeviceCap, max_ms: 600_000 });
    let Outcome::Refuse(r) = outcome(&s, Mode::Refuse, Verdict::Admit) else { panic!() };
    assert_eq!((r.code, r.retryable(), r.retry_after_ms()), (Code::DeviceCap, true, Some(DEVICE_CAP_RETRY_AFTER_MS)));
}

#[test]
fn step_5_refuse_maps_each_verdict_to_its_retryable_code() {
    let s = snapshot();
    assert_eq!(admit(&s), Outcome::Create);
    for (verdict, code, after) in
        [(Verdict::Hold, Code::HostHold, HOST_HOLD_RETRY_AFTER_MS), (Verdict::Backoff, Code::HostBackoff, HOST_BACKOFF_RETRY_AFTER_MS)]
    {
        let Outcome::Refuse(r) = outcome(&s, Mode::Refuse, verdict) else { panic!() };
        assert_eq!((r.code, r.retryable(), r.retry_after_ms()), (code, true, Some(after)));
        assert_eq!(r.to_json()["code"], code.as_str());
        assert_eq!(outcome(&s, Mode::Wait, verdict), Outcome::Wait { wait: WaitFor::Host { verdict }, max_ms: 600_000 });
    }
}

#[test]
fn step_5_never_evicts_for_a_create_the_verdict_stops() {
    let s = with(vec![member("old", S::Idle, 1, false)], None, Some(1));
    assert_eq!(admit(&s), evict("old"));
    assert_eq!(refused(outcome(&s, Mode::Refuse, Verdict::Hold)), Code::HostHold);
    assert_eq!(
        outcome(&s, Mode::Wait, Verdict::Backoff),
        Outcome::Wait { wait: WaitFor::Host { verdict: Verdict::Backoff }, max_ms: 600_000 }
    );
}

#[test]
fn the_receipt_reasons_name_each_check() {
    let s = with(vec![member("old", S::Idle, 1, false)], Some(4), Some(1));
    let reasons = decide(&s, &request(Mode::Refuse), Verdict::Admit, NOW).reasons();
    assert_eq!(reasons[1], "session_cap: 0 of 4");
    assert_eq!(reasons[2], "reuse: no idle member matches");
    assert_eq!(reasons[4], "device_cap: reached: 1 devices of device_cap 1; the oldest idle member is old");
    assert_eq!(reasons[5], "verdict: admit");
}

// AutoMobile's admission.test.ts, where it applies.

#[test]
fn am_idle_reuse_and_session_caps_take_precedence_over_reset_wait() {
    let mut s = timed(with(vec![member("idle", S::Idle, 1, true), member("reset", S::Resetting, 0, true)], None, None), 100);
    s.sessions = 1;
    assert_eq!(admit(&s), reuse("idle"));
    s.limits.session_cap = Some(1);
    assert_eq!(refused(admit(&s)), Code::SessionCap);
}

#[test]
fn am_omitted_limits_are_unbounded() {
    let mut s = snapshot();
    s.sessions = 500;
    assert_eq!(admit(&s), Outcome::Create);
}

#[test]
fn am_checks_the_session_cap_before_reuse_creation_or_convergence() {
    let mut s = with(vec![member("idle", S::Idle, 1, true)], Some(2), Some(0));
    s.sessions = 2;
    assert_eq!(refused(admit(&s)), Code::SessionCap);
}

#[test]
fn am_reuses_the_newest_compatible_idle_with_a_stable_id_tie_break() {
    let s = with(
        vec![
            member("older", S::Idle, 1, true),
            member("z-tie", S::Idle, 5, true),
            member("a-tie", S::Idle, 5, true),
            member("new-incompatible", S::Idle, 10, false),
        ],
        None,
        Some(4),
    );
    assert_eq!(admit(&s), reuse("a-tie"));
}

#[test]
fn am_full_pools_with_no_safe_idle_refuse_promptly() {
    let states = [S::Creating, S::Warming, S::Assigned, S::Resetting, S::Quarantined, S::Destroying];
    let members = states.iter().enumerate().map(|(i, st)| member(&format!("m{i}"), *st, i as u64, true)).collect();
    let s = with(members, None, Some(states.len() as u32));
    assert_eq!(refused(admit(&s)), Code::DeviceCap);
}

#[test]
fn am_an_over_cap_pool_reuses_before_evicting() {
    let s = with(
        vec![member("compatible", S::Idle, 9, true), member("oldest", S::Idle, 1, false), member("busy", S::Warming, 0, false)],
        None,
        Some(2),
    );
    assert_eq!(admit(&s), reuse("compatible"));
    let s = with(vec![member("warm", S::Idle, 1, true), member("wrong", S::Idle, 2, false)], None, Some(1));
    assert_eq!(admit(&s), reuse("warm"), "the only compatible idle, even when oldest");
    let s = with(vec![member("old", S::Idle, 1, true), member("new", S::Idle, 2, true)], None, Some(1));
    assert_eq!(admit(&s), reuse("new"));
}

#[test]
fn am_over_cap_without_reusable_devices_evicts_the_oldest_idle_or_refuses() {
    let s = with(
        vec![
            member("compatible-busy", S::Assigned, 0, true),
            member("new-wrong", S::Idle, 3, false),
            member("z-old-wrong", S::Idle, 1, false),
            member("a-old-wrong", S::Idle, 1, false),
        ],
        None,
        Some(2),
    );
    assert_eq!(admit(&s), evict("a-old-wrong"));
    let s = with(vec![member("busy", S::Assigned, 0, false), member("partial", S::Creating, 0, false)], None, Some(1));
    assert_eq!(refused(admit(&s)), Code::DeviceCap);
}

#[test]
fn am_zero_caps_admit_nothing() {
    assert_eq!(refused(admit(&with(vec![], Some(0), None))), Code::SessionCap);
    assert_eq!(refused(admit(&with(vec![], None, Some(0)))), Code::DeviceCap);
    assert_eq!(refused(admit(&with(vec![member("deleting", S::Destroying, 0, false)], None, Some(0)))), Code::DeviceCap);
    // A compatible idle member is evicted, never reused, under a zero cap.
    assert_eq!(admit(&with(vec![member("idle", S::Idle, 1, true)], None, Some(0))), evict("idle"));
    // Nor is a reset waited for.
    let s = timed(with(vec![member("reset", S::Resetting, 0, true)], None, Some(0)), 100);
    assert_eq!(refused(admit(&s)), Code::DeviceCap);
}

#[test]
fn am_successive_snapshots_reserve_nothing() {
    let mut s = with(vec![member("active", S::Assigned, 0, false)], Some(2), Some(2));
    s.sessions = 1;
    assert_eq!(admit(&s), Outcome::Create);
    assert_eq!(admit(&s), Outcome::Create, "the same view gives the same advice");
    s.sessions = 2;
    s.members.push(member("acquiring", S::Creating, 0, false));
    assert_eq!(refused(admit(&s)), Code::SessionCap);
}

#[test]
fn am_eviction_must_become_absence_before_creation() {
    assert_eq!(admit(&with(vec![member("old", S::Idle, 1, false)], None, Some(1))), evict("old"));
    assert_eq!(refused(admit(&with(vec![member("old", S::Destroying, 1, false)], None, Some(1)))), Code::DeviceCap);
    let mut gone = member("old", S::Destroying, 1, false);
    gone.member.lost = true;
    assert_eq!(admit(&with(vec![gone], None, Some(1))), Outcome::Create, "a lost device holds no slot");
    assert_eq!(admit(&with(vec![], None, Some(1))), Outcome::Create);
}

#[test]
fn am_a_reused_member_is_unavailable_to_the_next_admission() {
    let s = with(vec![member("warm", S::Idle, 1, true)], Some(1), Some(1));
    assert_eq!(admit(&s), reuse("warm"));
    let mut s = with(vec![member("warm", S::Assigned, 1, true)], Some(1), Some(1));
    s.sessions = 1;
    assert_eq!(refused(admit(&s)), Code::SessionCap);
}

#[test]
fn am_never_creates_at_or_beyond_the_device_cap() {
    // A bounded sweep in place of AutoMobile's property test: every member state, compatible or
    // not, idle orders, and caps 0 to 4.
    let states = [S::Creating, S::Warming, S::Idle, S::Assigned, S::Resetting, S::Quarantined, S::Destroying];
    for n in 0..=4usize {
        for seed in 0..64u64 {
            let members: Vec<Candidate> = (0..n)
                .map(|i| {
                    let k = seed.wrapping_mul(31).wrapping_add(i as u64 * 7);
                    member(&format!("m{i}"), states[(k % states.len() as u64) as usize], k % 5, k % 3 == 0)
                })
                .collect();
            for cap in 0..=4u32 {
                let s = with(members.clone(), None, Some(cap));
                match admit(&s) {
                    Outcome::Create => assert!(n < cap as usize, "created at {n} of {cap}"),
                    Outcome::Reuse { member, .. } => {
                        let c = s.members.iter().find(|c| c.member.id == member).unwrap();
                        assert!(c.member.state == S::Idle && c.profile.form_factor == Some(F::Phone));
                    }
                    Outcome::Evict { member } => {
                        assert!(n >= cap as usize);
                        assert_eq!(s.members.iter().find(|c| c.member.id == member).unwrap().member.state, S::Idle);
                    }
                    Outcome::Refuse(r) => assert_eq!(r.code, Code::DeviceCap),
                    Outcome::Wait { wait, .. } => assert!(matches!(wait, WaitFor::Reset { .. })),
                }
            }
        }
    }
}
