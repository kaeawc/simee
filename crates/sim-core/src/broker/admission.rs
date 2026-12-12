//! The session broker's admission decision (#3329, docs/design/session-broker.md "Admission and
//! the host verdict"). Pure: a [`Snapshot`] of the broker (sessions, pool members, caps, the
//! host's defaults and catalog, timing samples), a [`Request`], the host [`Verdict`] and `now` go
//! in, and a [`Decision`] comes out. Nothing here sleeps, reserves or reads a clock.
//!
//! [`decide`] follows the design's order:
//!
//! 1. Normalize and resolve the requirement; an unsatisfiable one is refused (not retryable)
//!    before any cap is checked.
//! 2. `session_cap` reached: `wait` queues the request, `refuse` fails retryable `session_cap`.
//! 3. An idle member that matches is **reused** under every verdict, `backoff` included: it adds
//!    no host load. The newest idle one is taken (ties by id); a parked one is unparked.
//! 4. A matching member is resetting and the profile's reset p90 is below its create p50 plus
//!    boot p50 (samples from the last 24 h): **wait** for it, at most that estimate and
//!    `timeout_s`. Off until all three phases have samples.
//! 5. **Create**: at `device_cap`, the oldest idle member of any pool is evicted first (with none,
//!    wait or refuse `device_cap`); then the verdict: `admit` creates, `hold` waits or refuses
//!    `host_hold`, `backoff` waits or refuses `host_backoff`.
//!
//! A decision is advice, not a reservation (as AutoMobile's `selectAdmission`): the broker
//! carries it out under its store's transaction. [`Outcome::Evict`] only asks for that idle member
//! to be deleted; once it is gone the broker takes a fresh snapshot and decides again, which then
//! creates. An eviction is only advised when the verdict would let the create go ahead, so a warm
//! device is never destroyed for a create `hold` or `backoff` would stop.
//!
//! A `device_cap` of 0 admits nothing (AutoMobile #14462): no reuse and no reset wait, since the
//! device could not be handed out; idle members are evicted instead. Every check the decision
//! made is in [`Decision::checks`], which the receipt records ([`Decision::reasons`]).

use serde::Serialize;
use serde_json::{Value, json};

use super::pool::{Liveness, Member, MemberState};
use super::receipt::{self, Admission};
use super::requirement::{self, Catalog, Defaults, DeviceProfile, Match, Normalized, Requirement, Resolved};
use super::verdict::Verdict;

/// The window reset, create and boot samples are read from.
pub const SAMPLE_WINDOW_MS: u64 = 86_400_000;
/// `retry_after_ms` of a `session_cap` refusal.
pub const SESSION_CAP_RETRY_AFTER_MS: u64 = 5_000;
/// `retry_after_ms` of a `device_cap` refusal.
pub const DEVICE_CAP_RETRY_AFTER_MS: u64 = 5_000;
/// `retry_after_ms` of a `host_hold` refusal.
pub const HOST_HOLD_RETRY_AFTER_MS: u64 = 10_000;
/// `retry_after_ms` of a `host_backoff` refusal: a backoff takes longer to clear than a hold.
pub const HOST_BACKOFF_RETRY_AFTER_MS: u64 = 30_000;

/// What the request does when it can't be admitted now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Queue until admitted or `timeout_s` (the API's default; `sim-mcp` defaults to `refuse`).
    #[default]
    Wait,
    Refuse,
}

/// The part of `session_open` admission reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub requirement: Requirement,
    /// Only members of this pool match; `None` is any pool.
    pub pool: Option<String>,
    pub admission: Mode,
    pub timeout_s: u64,
}

/// `broker_config`'s limits. `None` is unbounded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub session_cap: Option<u32>,
    pub device_cap: Option<u32>,
}

/// A pool member as admission sees it: the pool's view, its pool and what the device reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub member: Member,
    pub pool: String,
    pub profile: DeviceProfile,
}

/// One measured phase duration and when it was measured (milliseconds since the Unix epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub at_ms: u64,
    pub ms: u64,
}

/// The requested profile's phase durations from its receipts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Samples {
    pub create_ms: Vec<Sample>,
    pub boot_ms: Vec<Sample>,
    pub reset_ms: Vec<Sample>,
}

/// The broker's state as one transaction read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub defaults: Defaults,
    pub catalog: Catalog,
    pub limits: Limits,
    /// Sessions active or acquiring.
    pub sessions: u32,
    /// Every pool's members.
    pub members: Vec<Candidate>,
    pub samples: Samples,
}

/// A refusal code: the requirement's, or a retryable capacity one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidRequirement,
    UnsupportedHardware,
    MissingRuntime,
    RuntimeIncompatible,
    SessionCap,
    DeviceCap,
    HostHold,
    HostBackoff,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::InvalidRequirement => "invalid_requirement",
            Code::UnsupportedHardware => "unsupported_hardware",
            Code::MissingRuntime => "missing_runtime",
            Code::RuntimeIncompatible => "runtime_incompatible",
            Code::SessionCap => "session_cap",
            Code::DeviceCap => "device_cap",
            Code::HostHold => "host_hold",
            Code::HostBackoff => "host_backoff",
        }
    }

    /// The capacity codes can clear on their own; a requirement's can't.
    pub fn retryable(self) -> bool {
        self.retry_after_ms().is_some()
    }

    pub fn retry_after_ms(self) -> Option<u64> {
        match self {
            Code::SessionCap => Some(SESSION_CAP_RETRY_AFTER_MS),
            Code::DeviceCap => Some(DEVICE_CAP_RETRY_AFTER_MS),
            Code::HostHold => Some(HOST_HOLD_RETRY_AFTER_MS),
            Code::HostBackoff => Some(HOST_BACKOFF_RETRY_AFTER_MS),
            _ => None,
        }
    }
}

impl From<requirement::Code> for Code {
    fn from(code: requirement::Code) -> Code {
        match code {
            requirement::Code::InvalidRequirement => Code::InvalidRequirement,
            requirement::Code::UnsupportedHardware => Code::UnsupportedHardware,
            requirement::Code::MissingRuntime => Code::MissingRuntime,
            requirement::Code::RuntimeIncompatible => Code::RuntimeIncompatible,
        }
    }
}

/// A refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
    /// The request field a requirement refusal is about.
    pub field: Option<String>,
}

impl Refusal {
    fn capacity(code: Code, message: String) -> Refusal {
        Refusal { code, message, field: None }
    }

    pub fn retryable(&self) -> bool {
        self.code.retryable()
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        self.code.retry_after_ms()
    }

    /// The error body: `{code, message, retryable, retry_after_ms?, field?}`.
    pub fn to_json(&self) -> Value {
        let mut v = json!({"code": self.code.as_str(), "message": self.message, "retryable": self.retryable()});
        if let Some(ms) = self.retry_after_ms() {
            v["retry_after_ms"] = json!(ms);
        }
        if let Some(field) = &self.field {
            v["field"] = json!(field);
        }
        v
    }
}

impl From<requirement::Refusal> for Refusal {
    fn from(r: requirement::Refusal) -> Refusal {
        Refusal { code: r.code.into(), message: r.message, field: r.field }
    }
}

/// What a waiting request waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "for")]
pub enum WaitFor {
    /// A session slot; the request holds no device while queued.
    SessionCap,
    /// This member's reset.
    Reset { member: String },
    /// A device slot: every device under `device_cap` is busy.
    DeviceCap,
    /// The host verdict to become `admit` (in the farm queue).
    Host { verdict: Verdict },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Lease this idle member; `unpark` when it is parked.
    Reuse {
        member: String,
        unpark: bool,
    },
    /// Wait at most `max_ms`, then decide again.
    Wait {
        wait: WaitFor,
        max_ms: u64,
    },
    /// Delete this idle member, then decide again on a fresh snapshot.
    Evict {
        member: String,
    },
    /// Make a new device from the resolved requirement.
    Create,
    Refuse(Refusal),
}

/// A step of [`decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Requirement,
    SessionCap,
    Reuse,
    ResetWait,
    DeviceCap,
    Verdict,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Requirement => "requirement",
            Step::SessionCap => "session_cap",
            Step::Reuse => "reuse",
            Step::ResetWait => "reset_wait",
            Step::DeviceCap => "device_cap",
            Step::Verdict => "verdict",
        }
    }
}

/// One check and what it found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub step: Step,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub outcome: Outcome,
    /// Present once step 1 passed.
    pub normalized: Option<Normalized>,
    pub resolved: Option<Resolved>,
    pub verdict: Verdict,
    /// Every check made, in order.
    pub checks: Vec<Check>,
}

impl Decision {
    /// The checks as the receipt's `reasons`: `step: note`.
    pub fn reasons(&self) -> Vec<String> {
        self.checks.iter().map(|c| format!("{}: {}", c.step.as_str(), c.note)).collect()
    }

    /// How the session gets its device, for the receipt; `None` for a refusal.
    pub fn admission(&self) -> Option<Admission> {
        match &self.outcome {
            Outcome::Reuse { .. } => Some(Admission::Reuse),
            Outcome::Wait { .. } => Some(Admission::Wait),
            Outcome::Evict { .. } => Some(Admission::EvictThenCreate),
            Outcome::Create => Some(Admission::Create),
            Outcome::Refuse(_) => None,
        }
    }
}

/// p50 or p90 of the samples taken in `[now - window, now]`; `None` with none.
fn percentile(samples: &[Sample], p: f64, now_ms: u64) -> Option<f64> {
    let since = now_ms.saturating_sub(SAMPLE_WINDOW_MS);
    let mut v: Vec<f64> = samples.iter().filter(|s| s.at_ms >= since && s.at_ms <= now_ms).map(|s| s.ms as f64).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(receipt::percentile(&v, p))
}

/// The reset wait's bound: create p50 plus boot p50 when the profile's reset p90 is below it.
/// `Err` says why the wait is off.
fn reset_wait_bound(samples: &Samples, now_ms: u64) -> Result<u64, String> {
    let (Some(reset), Some(create), Some(boot)) = (
        percentile(&samples.reset_ms, 90.0, now_ms),
        percentile(&samples.create_ms, 50.0, now_ms),
        percentile(&samples.boot_ms, 50.0, now_ms),
    ) else {
        return Err("off: no reset, create and boot samples in the last 24 h".into());
    };
    let new_device = create + boot;
    if reset > 0.0 && reset < new_device {
        Ok(new_device.ceil() as u64)
    } else {
        Err(format!("off: reset p90 {reset:.0} ms is not below create p50 + boot p50 {new_device:.0} ms"))
    }
}

/// Holds a device toward `device_cap`: everything not lost, a member being destroyed included
/// until it is gone.
fn counts(c: &Candidate) -> bool {
    !c.member.lost
}

fn idle(c: &Candidate) -> bool {
    c.member.state == MemberState::Idle && !c.member.lost && c.member.liveness != Liveness::Stale
}

fn check(d: &mut Decision, step: Step, note: String) {
    d.checks.push(Check { step, note });
}

/// Decides one request. `now_ms` is milliseconds since the Unix epoch, the clock samples use.
pub fn decide(snapshot: &Snapshot, request: &Request, verdict: Verdict, now_ms: u64) -> Decision {
    let mut d = Decision { outcome: Outcome::Create, normalized: None, resolved: None, verdict, checks: Vec::new() };

    // 1. The requirement.
    let resolved = requirement::normalize(&request.requirement, &snapshot.defaults, &snapshot.catalog).and_then(|n| {
        let r = requirement::resolve(&n, &snapshot.defaults, &snapshot.catalog)?;
        Ok((n, r))
    });
    let normalized = match resolved {
        Ok((n, r)) => {
            check(&mut d, Step::Requirement, format!("resolved to {} on {} {}", r.hardware, r.runtime, r.os_version));
            d.resolved = Some(r);
            d.normalized = Some(n.clone());
            n
        }
        Err(e) => {
            let refusal = Refusal::from(e);
            check(&mut d, Step::Requirement, format!("refused: {}: {}", refusal.code.as_str(), refusal.message));
            d.outcome = Outcome::Refuse(refusal);
            return d;
        }
    };
    let timeout_ms = request.timeout_s.saturating_mul(1000);
    let wait_or_refuse = |wait: WaitFor, max_ms: u64, code: Code, message: String| match request.admission {
        Mode::Wait => Outcome::Wait { wait, max_ms },
        Mode::Refuse => Outcome::Refuse(Refusal::capacity(code, message)),
    };

    // 2. session_cap.
    let sessions = snapshot.sessions;
    match snapshot.limits.session_cap {
        Some(cap) if sessions >= cap => {
            let message = format!("{sessions} sessions open of session_cap {cap}");
            check(&mut d, Step::SessionCap, format!("reached: {message}"));
            d.outcome = wait_or_refuse(WaitFor::SessionCap, timeout_ms, Code::SessionCap, message);
            return d;
        }
        Some(cap) => check(&mut d, Step::SessionCap, format!("{sessions} of {cap}")),
        None => check(&mut d, Step::SessionCap, format!("{sessions}, no cap")),
    }

    let device_cap = snapshot.limits.device_cap;
    let matching = |c: &&Candidate| request.pool.as_ref().is_none_or(|p| *p == c.pool) && normalized.matches(&c.profile) == Match::Match;

    // 3. Reuse.
    if device_cap == Some(0) {
        check(&mut d, Step::Reuse, "off: device_cap is 0".into());
    } else {
        let newest = snapshot
            .members
            .iter()
            .filter(|c| idle(c))
            .filter(matching)
            .max_by(|a, b| a.member.idle_since_s.cmp(&b.member.idle_since_s).then_with(|| b.member.id.cmp(&a.member.id)));
        if let Some(c) = newest {
            check(&mut d, Step::Reuse, format!("idle member {} of pool {} matches", c.member.id, c.pool));
            d.outcome = Outcome::Reuse { member: c.member.id.clone(), unpark: c.member.parked };
            return d;
        }
        check(&mut d, Step::Reuse, "no idle member matches".into());
    }

    // 4. Wait for a reset.
    if device_cap == Some(0) {
        check(&mut d, Step::ResetWait, "off: device_cap is 0".into());
    } else {
        let resetting = snapshot
            .members
            .iter()
            .filter(|c| c.member.state == MemberState::Resetting && counts(c))
            .filter(matching)
            .min_by(|a, b| a.member.id.cmp(&b.member.id));
        match (resetting, reset_wait_bound(&snapshot.samples, now_ms)) {
            (None, _) => check(&mut d, Step::ResetWait, "no matching member is resetting".into()),
            (Some(_), Err(why)) => check(&mut d, Step::ResetWait, why),
            (Some(c), Ok(bound)) => {
                let max_ms = bound.min(timeout_ms);
                check(&mut d, Step::ResetWait, format!("wait up to {max_ms} ms for member {} to reset", c.member.id));
                d.outcome = Outcome::Wait { wait: WaitFor::Reset { member: c.member.id.clone() }, max_ms };
                return d;
            }
        }
    }

    // 5. Create: device_cap, then the verdict.
    let devices = snapshot.members.iter().filter(|c| counts(c)).count();
    let mut evict = None;
    match device_cap {
        Some(cap) if devices >= cap as usize => {
            let oldest = snapshot
                .members
                .iter()
                .filter(|c| idle(c))
                .min_by(|a, b| a.member.idle_since_s.cmp(&b.member.idle_since_s).then_with(|| a.member.id.cmp(&b.member.id)));
            let message = format!("{devices} devices of device_cap {cap}");
            match oldest {
                Some(c) => {
                    check(&mut d, Step::DeviceCap, format!("reached: {message}; the oldest idle member is {}", c.member.id));
                    evict = Some(c.member.id.clone());
                }
                None => {
                    check(&mut d, Step::DeviceCap, format!("reached: {message}, none idle"));
                    d.outcome = wait_or_refuse(WaitFor::DeviceCap, timeout_ms, Code::DeviceCap, message);
                    return d;
                }
            }
        }
        Some(cap) => check(&mut d, Step::DeviceCap, format!("{devices} of {cap}")),
        None => check(&mut d, Step::DeviceCap, format!("{devices}, no cap")),
    }
    d.outcome = match verdict {
        Verdict::Admit => {
            check(&mut d, Step::Verdict, "admit".into());
            match evict {
                Some(member) => Outcome::Evict { member },
                None => Outcome::Create,
            }
        }
        Verdict::Hold => {
            check(&mut d, Step::Verdict, "hold: the host is busy".into());
            wait_or_refuse(WaitFor::Host { verdict }, timeout_ms, Code::HostHold, "the host is busy; a new device must wait".into())
        }
        Verdict::Backoff => {
            check(&mut d, Step::Verdict, "backoff: the host is shedding work".into());
            wait_or_refuse(WaitFor::Host { verdict }, timeout_ms, Code::HostBackoff, "the host is shedding work; no new device now".into())
        }
    };
    d
}

#[cfg(test)]
mod tests;
