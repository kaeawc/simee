//! Coordination checks for multi-device plans: AutoMobile's `barrier` and `criticalSection`
//! validation, in its order and with its messages word for word (its `PlanValidator.ts` and
//! `CoordinationScheduleFeasibility.ts`, commit `70ee1eb20e`). The cases are `tests/coordination/`.
//!
//! Values in a message print the way ECMAScript prints them (`undefined`, `"2"`, `1.5`, `1e-7`),
//! because AutoMobile's messages are the contract.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::plan::{Plan, Step};

/// The largest delay `setTimeout` honors (2^31 - 1 ms); a larger `timeout` runs out at once there.
const MAX_SETTIMEOUT_DELAY_MS: f64 = 2_147_483_647.0;

/// How many states the feasibility search visits per independent component before it gives up
/// and accepts the plan.
pub const MAX_SCHEDULE_STATES: usize = 10_000;

/// Check a plan's `barrier` and `criticalSection` steps. The first failing check's message is the
/// error; a check that finds several problems joins them with newlines.
pub fn check(plan: &Plan) -> Result<(), String> {
    check_no_authored_lock_namespace(plan)?;
    check_critical_section_locks(plan)?;
    check_barrier_params(plan)?;
    check_timeouts(plan)?;
    check_no_cross_tool_lock_sharing(plan)?;
    check_barrier_consistent_device_count(plan)?;
    check_barrier_distinct_device_counts(plan)?;
    check_barrier_generation_completeness(plan)?;
    check_barrier_excess_device_arrivals(plan)?;
    check_schedule_feasibility(plan)
}

fn is_coordination_tool(tool: &str) -> bool {
    tool == "barrier" || tool == "criticalSection"
}

fn join(errors: Vec<String>) -> Result<(), String> {
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

// ---- ECMAScript's text for values ----

/// `String(number)`: the shortest digits that round-trip, plain between 1e-7 and 1e21.
fn js_number(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if !n.is_finite() {
        return if n.is_nan() {
            "NaN"
        } else if n > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }
        .into();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // `{:e}` is the shortest round-trip digits: `d.ddde<exp>`.
    let sci = format!("{:e}", n.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    // The decimal point sits after `point` digits.
    let point = exp.parse::<i32>().unwrap_or(0) + 1;
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let e = point - 1;
        let e = format!("{}{}", if e < 0 { "-" } else { "+" }, e.abs());
        if k == 1 { format!("{digits}e{e}") } else { format!("{}.{}e{e}", &digits[..1], &digits[1..]) }
    };
    format!("{sign}{body}")
}

fn js_number_value(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// `JSON.stringify(value)` for a value that may be absent (`undefined`).
fn js_stringify(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(v) => stringify(v),
    }
}

fn stringify(v: &Value) -> String {
    match v {
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), js_number),
        Value::Array(a) => format!("[{}]", a.iter().map(stringify).collect::<Vec<_>>().join(",")),
        Value::Object(o) => {
            let members: Vec<String> =
                o.iter().map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), stringify(v))).collect();
            format!("{{{}}}", members.join(","))
        }
        other => other.to_string(),
    }
}

/// `String(value)` for a value that may be absent.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.as_f64().map_or_else(|| n.to_string(), js_number),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(a)) => {
            a.iter().map(|e| if e.is_null() { String::new() } else { js_string(Some(e)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

// ---- a step's coordination fields ----

/// A step's parameter (its top-level keys merged under `params`, which wins).
fn field<'a>(step: &'a Step, name: &str) -> Option<&'a Value> {
    step.params.get(name)
}

fn non_empty_string(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A number with no fraction that is at least 1.
fn positive_integer(v: Option<&Value>) -> Option<f64> {
    v.and_then(js_number_value).filter(|n| n.fract() == 0.0 && *n >= 1.0)
}

/// An insertion-ordered map: ECMAScript's `Map` iterates in the order keys first appear.
struct Ordered<V> {
    keys: Vec<String>,
    values: HashMap<String, V>,
}

impl<V> Ordered<V> {
    fn new() -> Self {
        Ordered { keys: Vec::new(), values: HashMap::new() }
    }

    fn entry(&mut self, key: &str, make: impl FnOnce() -> V) -> &mut V {
        if !self.values.contains_key(key) {
            self.keys.push(key.to_string());
            self.values.insert(key.to_string(), make());
        }
        self.values.get_mut(key).expect("just inserted")
    }

    fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.keys.iter().map(|k| (k, &self.values[k]))
    }
}

// ---- the checks, in AutoMobile's order ----

fn check_no_authored_lock_namespace(plan: &Plan) -> Result<(), String> {
    let errors = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| field(s, "__lockNamespace").is_some())
        .map(|(i, s)| {
            format!(
                "step {i} ({}) sets '__lockNamespace', which is a reserved field injected internally by the plan executor. Authored plans must not set it.",
                s.tool
            )
        })
        .collect();
    join(errors)
}

struct CriticalSectionOccurrence<'a> {
    step_index: usize,
    device: Option<&'a str>,
    device_count: Option<&'a Value>,
}

fn check_critical_section_locks(plan: &Plan) -> Result<(), String> {
    let mut usage: Ordered<Vec<CriticalSectionOccurrence>> = Ordered::new();
    for (i, step) in plan.steps.iter().enumerate() {
        if step.tool != "criticalSection" {
            continue;
        }
        let Some(lock) = non_empty_string(field(step, "lock")) else { continue };
        usage.entry(lock, Vec::new).push(CriticalSectionOccurrence {
            step_index: i,
            device: step.device.as_deref().filter(|d| !d.is_empty()),
            device_count: field(step, "deviceCount"),
        });
    }
    let mut errors = Vec::new();
    for (lock, occurrences) in usage.iter() {
        check_critical_section_lock(lock, occurrences, &mut errors);
    }
    join(errors)
}

fn check_critical_section_lock(lock: &str, occurrences: &[CriticalSectionOccurrence], errors: &mut Vec<String>) {
    let mut counts: Vec<f64> = Vec::new();
    for n in occurrences.iter().filter_map(|o| o.device_count.and_then(js_number_value)) {
        if !counts.contains(&n) {
            counts.push(n);
        }
    }
    if counts.len() > 1 {
        let detail = occurrences
            .iter()
            .map(|o| format!("step {} deviceCount={}", o.step_index, js_string(o.device_count)))
            .collect::<Vec<_>>()
            .join(", ");
        errors.push(format!(
            "criticalSection lock \"{lock}\" has inconsistent deviceCount values: {detail}. All steps sharing a lock must declare the same deviceCount."
        ));
        return;
    }
    if let Some(declared) = counts.first() {
        let n = occurrences.len();
        if n as f64 != *declared {
            errors.push(format!(
                "criticalSection lock \"{lock}\" declares deviceCount={} but {n} step{} reference{} it. Every participating device needs its own criticalSection step with this lock.",
                js_number(*declared),
                plural(n, "", "s"),
                plural(n, "s", ""),
            ));
        }
    }
    let mut seen: Ordered<Vec<usize>> = Ordered::new();
    for o in occurrences {
        if let Some(device) = o.device {
            seen.entry(device, Vec::new).push(o.step_index);
        }
    }
    for (device, indices) in seen.iter() {
        if indices.len() > 1 {
            let steps = indices.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
            errors.push(format!(
                "criticalSection lock \"{lock}\" is entered twice by device \"{device}\" (steps {steps}). Each device can participate in a given lock at most once."
            ));
        }
    }
}

fn check_barrier_params(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (i, step) in plan.steps.iter().enumerate().filter(|(_, s)| s.tool == "barrier") {
        if non_empty_string(field(step, "lock")).is_none() {
            errors.push(format!("barrier step {i} is missing a non-empty 'lock' parameter."));
        }
        let count = field(step, "deviceCount");
        if positive_integer(count).is_none() {
            errors.push(format!("barrier step {i} must declare a positive integer 'deviceCount', got {}.", js_stringify(count)));
        }
    }
    join(errors)
}

fn check_timeouts(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (i, step) in plan.steps.iter().enumerate().filter(|(_, s)| is_coordination_tool(&s.tool)) {
        let Some(timeout) = field(step, "timeout") else { continue };
        let ok = js_number_value(timeout).is_some_and(|n| n.fract() == 0.0 && (1.0..=MAX_SETTIMEOUT_DELAY_MS).contains(&n));
        if !ok {
            errors.push(format!(
                "{} step {i} declares 'timeout' of {}, which must be a positive integer no greater than setTimeout's usable range ({}ms, ~24.8 days) -- Node/Bun clamp larger delays to 1ms instead of honoring them.",
                step.tool,
                js_stringify(Some(timeout)),
                js_number(MAX_SETTIMEOUT_DELAY_MS),
            ));
        }
    }
    join(errors)
}

fn check_no_cross_tool_lock_sharing(plan: &Plan) -> Result<(), String> {
    let mut critical_section: Vec<&str> = Vec::new();
    let mut barrier: Vec<&str> = Vec::new();
    for step in plan.steps.iter().filter(|s| is_coordination_tool(&s.tool)) {
        let Some(lock) = non_empty_string(field(step, "lock")) else { continue };
        let set = if step.tool == "criticalSection" { &mut critical_section } else { &mut barrier };
        if !set.contains(&lock) {
            set.push(lock);
        }
    }
    let shared: Vec<&str> = critical_section.into_iter().filter(|l| barrier.contains(l)).collect();
    if shared.is_empty() {
        return Ok(());
    }
    let n = shared.len();
    Err(format!(
        "lock name{} {} {} used by both a criticalSection step and a barrier step. Both tools share the runtime coordinator's lock namespace and expected-count state, so mixing tool types on the same lock name is racy and can pair mismatched participants or overwrite the expected count. Use a distinct lock name per tool type.",
        plural(n, "", "s"),
        shared.iter().map(|l| format!("\"{l}\"")).collect::<Vec<_>>().join(", "),
        plural(n, "is", "are"),
    ))
}

/// What a plan's barrier steps say about one lock name.
struct BarrierLockUsage {
    devices: Vec<String>,
    device_counts: Vec<f64>,
    arrivals: usize,
    device_occurrences: Ordered<usize>,
}

fn collect_barrier_lock_usage(plan: &Plan) -> Ordered<BarrierLockUsage> {
    let mut usage: Ordered<BarrierLockUsage> = Ordered::new();
    for step in plan.steps.iter().filter(|s| s.tool == "barrier") {
        let Some(lock) = non_empty_string(field(step, "lock")) else { continue };
        let u = usage.entry(lock, || BarrierLockUsage {
            devices: Vec::new(),
            device_counts: Vec::new(),
            arrivals: 0,
            device_occurrences: Ordered::new(),
        });
        u.arrivals += 1;
        if let Some(device) = step.device.as_deref().filter(|d| !d.is_empty()) {
            if !u.devices.iter().any(|d| d == device) {
                u.devices.push(device.to_string());
            }
            *u.device_occurrences.entry(device, || 0) += 1;
        }
        if let Some(n) = positive_integer(field(step, "deviceCount"))
            && !u.device_counts.contains(&n)
        {
            u.device_counts.push(n);
        }
    }
    usage
}

fn check_barrier_consistent_device_count(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (lock, usage) in collect_barrier_lock_usage(plan).iter() {
        if usage.device_counts.len() <= 1 {
            continue;
        }
        let mut counts = usage.device_counts.clone();
        counts.sort_by(f64::total_cmp);
        let counts = counts.into_iter().map(js_number).collect::<Vec<_>>().join(", ");
        errors.push(format!(
            "barrier lock \"{lock}\" is reused with inconsistent deviceCount values ({counts}). The runtime coordinator keeps a single shared expected count per lock name, so mixed-count reuse is racy and can deadlock depending on arrival order. Use a distinct lock name for each deviceCount instead."
        ));
    }
    join(errors)
}

fn check_barrier_distinct_device_counts(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (lock, usage) in collect_barrier_lock_usage(plan).iter() {
        for count in &usage.device_counts {
            let distinct = usage.devices.len();
            if (distinct as f64) < *count {
                let devices = if usage.devices.is_empty() { "none".to_string() } else { usage.devices.join(", ") };
                errors.push(format!(
                    "barrier lock \"{lock}\" declares deviceCount={} but only {distinct} distinct device{} ({devices}) ever target it in this plan. No round can ever complete.",
                    js_number(*count),
                    plural(distinct, "", "s"),
                ));
            }
        }
    }
    join(errors)
}

fn check_barrier_generation_completeness(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (lock, usage) in collect_barrier_lock_usage(plan).iter() {
        let [count] = usage.device_counts[..] else { continue };
        if count < 1.0 || (usage.arrivals as f64 % count) == 0.0 {
            continue;
        }
        errors.push(format!(
            "barrier lock \"{lock}\" has {} total arrival{} across the plan, which is not a multiple of its deviceCount={}. At least one generation is necessarily incomplete and would deadlock waiting for a device that never arrives.",
            usage.arrivals,
            plural(usage.arrivals, "", "s"),
            js_number(count),
        ));
    }
    join(errors)
}

fn check_barrier_excess_device_arrivals(plan: &Plan) -> Result<(), String> {
    let mut errors = Vec::new();
    for (lock, usage) in collect_barrier_lock_usage(plan).iter() {
        let [count] = usage.device_counts[..] else { continue };
        if count < 1.0 || (usage.arrivals as f64 % count) != 0.0 {
            continue;
        }
        let generations = usage.arrivals as f64 / count;
        for (device, occurrences) in usage.device_occurrences.iter() {
            if (*occurrences as f64) <= generations {
                continue;
            }
            errors.push(format!(
                "barrier lock \"{lock}\" has {} generation{} available (deviceCount={}, {} total arrivals), but device \"{device}\" arrives {occurrences} times. A device can participate in a lock at most once per generation, since each device's track executes sequentially, so this device would deadlock waiting for a generation that never admits it again.",
                js_number(generations),
                if generations == 1.0 { "" } else { "s" },
                js_number(count),
                usage.arrivals,
            ));
        }
    }
    join(errors)
}

// ---- schedule feasibility ----

/// One arrival at a coordination step: a `barrier`, or the rendezvous at a `criticalSection`'s start.
#[derive(Debug, Clone, PartialEq)]
struct CoordinationEvent {
    tool: String,
    lock: String,
    device_count: f64,
    step_index: usize,
    /// The runtime may not follow the model for this arrival (an `optional` step can time out and
    /// go on; a `criticalSection` with nested coordination waits again under its mutex), so the
    /// component containing it is skipped.
    unmodeled: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct CoordinationTrack {
    device: String,
    events: Vec<CoordinationEvent>,
}

#[derive(Debug)]
struct StalledDevice {
    device: String,
    event: CoordinationEvent,
    /// Devices (including this one) already waiting at the same lock.
    waiting_with: Vec<String>,
}

#[derive(Debug)]
struct CoordinationDeadlock {
    stalled: Vec<StalledDevice>,
    /// Devices that finished every coordination step before the stall.
    finished: Vec<String>,
    /// Generations released before the stall, in order, e.g. `"X" {A, B}`.
    released_generations: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ScheduleState {
    positions: Vec<usize>,
    arrived: Vec<bool>,
}

struct Visit {
    parent: Option<ScheduleState>,
    release: Option<String>,
}

fn check_schedule_feasibility(plan: &Plan) -> Result<(), String> {
    let Some(tracks) = collect_tracks(plan) else { return Ok(()) };
    if tracks.len() < 2 {
        return Ok(());
    }
    match find_unavoidable_deadlock(&tracks, MAX_SCHEDULE_STATES) {
        Some(deadlock) => Err(format_deadlock(&deadlock)),
        None => Ok(()),
    }
}

/// Per-device tracks of coordination arrivals in plan order, or `None` when a coordination step
/// lacks a usable device, lock or deviceCount (an earlier check reports those).
fn collect_tracks(plan: &Plan) -> Option<Vec<CoordinationTrack>> {
    let mut tracks: Vec<CoordinationTrack> = Vec::new();
    for (i, step) in plan.steps.iter().enumerate().filter(|(_, s)| is_coordination_tool(&s.tool)) {
        let device = step.device.as_deref().filter(|d| !d.is_empty())?;
        let lock = non_empty_string(field(step, "lock"))?;
        let device_count = positive_integer(field(step, "deviceCount"))?;
        let event = CoordinationEvent {
            tool: step.tool.clone(),
            lock: lock.to_string(),
            device_count,
            step_index: i,
            unmodeled: step.optional || has_nested_coordination(&step.params),
        };
        match tracks.iter_mut().find(|t| t.device == device) {
            Some(track) => track.events.push(event),
            None => tracks.push(CoordinationTrack { device: device.to_string(), events: vec![event] }),
        }
    }
    Some(tracks)
}

fn has_nested_coordination(params: &Map<String, Value>) -> bool {
    let Some(Value::Array(sub_steps)) = params.get("steps") else { return false };
    sub_steps.iter().any(|sub| sub.as_object().and_then(|o| o.get("tool")).is_some_and(|t| is_coordination_tool(&js_string(Some(t)))))
}

fn current_event<'a>(tracks: &'a [CoordinationTrack], state: &ScheduleState, i: usize) -> Option<&'a CoordinationEvent> {
    tracks[i].events.get(state.positions[i])
}

fn waiters_at(tracks: &[CoordinationTrack], state: &ScheduleState, lock: &str) -> Vec<usize> {
    (0..tracks.len()).filter(|&j| state.arrived[j] && current_event(tracks, state, j).is_some_and(|e| e.lock == lock)).collect()
}

/// Device `index` arrives at its current event: it waits, or completes the lock's generation and
/// releases everyone waiting there.
fn arrive(tracks: &[CoordinationTrack], state: &ScheduleState, index: usize) -> (ScheduleState, Option<String>) {
    let event = current_event(tracks, state, index).expect("arrives only at an event");
    let mut next = state.clone();
    let mut generation = waiters_at(tracks, state, &event.lock);
    generation.push(index);
    if (generation.len() as f64) < event.device_count {
        next.arrived[index] = true;
        return (next, None);
    }
    for &member in &generation {
        next.positions[member] += 1;
        next.arrived[member] = false;
    }
    let mut members: Vec<&str> = generation.iter().map(|&m| tracks[m].device.as_str()).collect();
    // ECMAScript sorts by UTF-16 code unit.
    members.sort_by_key(|m| m.encode_utf16().collect::<Vec<_>>());
    (next, Some(format!("\"{}\" {{{}}}", event.lock, members.join(", "))))
}

fn released_generations_to(visited: &HashMap<ScheduleState, Visit>, state: &ScheduleState) -> Vec<String> {
    let mut releases = Vec::new();
    let mut cursor = Some(state);
    while let Some(key) = cursor {
        let visit = visited.get(key);
        if let Some(release) = visit.and_then(|v| v.release.clone()) {
            releases.push(release);
        }
        cursor = visit.and_then(|v| v.parent.as_ref());
    }
    releases.reverse();
    releases
}

fn describe_stall(tracks: &[CoordinationTrack], visited: &HashMap<ScheduleState, Visit>, state: &ScheduleState) -> CoordinationDeadlock {
    let mut stalled = Vec::new();
    let mut finished = Vec::new();
    for (i, track) in tracks.iter().enumerate() {
        match current_event(tracks, state, i) {
            None => finished.push(track.device.clone()),
            Some(event) => {
                let waiting_with = waiters_at(tracks, state, &event.lock).into_iter().map(|j| tracks[j].device.clone()).collect();
                stalled.push(StalledDevice { device: track.device.clone(), event: event.clone(), waiting_with });
            }
        }
    }
    CoordinationDeadlock { stalled, finished, released_generations: released_generations_to(visited, state) }
}

fn find_root(parents: &[usize], mut node: usize) -> usize {
    while parents[node] != node {
        node = parents[node];
    }
    node
}

/// Split tracks into independent components: two tracks are in one when they (transitively)
/// share a lock. Components can't block each other, so the plan completes when each one can.
fn split_independent_components(tracks: &[CoordinationTrack]) -> Vec<Vec<&CoordinationTrack>> {
    let mut parents: Vec<usize> = Vec::new();
    // Nodes are keyed by (is a lock, name).
    let mut owned: HashMap<(bool, String), usize> = HashMap::new();
    let mut node = |is_lock: bool, name: &str, parents: &mut Vec<usize>| -> usize {
        *owned.entry((is_lock, name.to_string())).or_insert_with(|| {
            parents.push(parents.len());
            parents.len() - 1
        })
    };
    for track in tracks {
        let device = node(false, &track.device, &mut parents);
        for event in &track.events {
            let lock = node(true, &event.lock, &mut parents);
            let (lock_root, device_root) = (find_root(&parents, lock), find_root(&parents, device));
            parents[lock_root] = device_root;
        }
    }
    let mut roots: Vec<usize> = Vec::new();
    let mut components: Vec<Vec<&CoordinationTrack>> = Vec::new();
    for track in tracks {
        let device = node(false, &track.device, &mut parents);
        let root = find_root(&parents, device);
        match roots.iter().position(|r| *r == root) {
            Some(i) => components[i].push(track),
            None => {
                roots.push(root);
                components.push(vec![track]);
            }
        }
    }
    components
}

/// A representative deadlock when, in some independent component, no arrival order lets every
/// track finish; `None` when each component can complete, is unmodeled, or exhausts `max_states`.
fn find_unavoidable_deadlock(tracks: &[CoordinationTrack], max_states: usize) -> Option<CoordinationDeadlock> {
    for component in split_independent_components(tracks) {
        if component.iter().any(|t| t.events.iter().any(|e| e.unmodeled)) {
            continue;
        }
        let component: Vec<CoordinationTrack> = component.into_iter().cloned().collect();
        if let Some(deadlock) = search_component(&component, max_states) {
            return Some(deadlock);
        }
    }
    None
}

/// A depth-first search over arrival orders (state: each track's position and whether it already
/// waits at its current lock). `None` when some order completes or the bound is reached.
fn search_component(tracks: &[CoordinationTrack], max_states: usize) -> Option<CoordinationDeadlock> {
    let initial = ScheduleState { positions: vec![0; tracks.len()], arrived: vec![false; tracks.len()] };
    let mut visited: HashMap<ScheduleState, Visit> = HashMap::new();
    visited.insert(initial.clone(), Visit { parent: None, release: None });
    let mut stack = vec![initial];
    // The stalled state furthest along (the first such one on a tie) and its progress.
    let mut deepest: Option<(ScheduleState, usize)> = None;

    while let Some(state) = stack.pop() {
        if tracks.iter().enumerate().all(|(i, t)| state.positions[i] >= t.events.len()) {
            return None;
        }
        let successors: Vec<(ScheduleState, Option<String>)> = (0..tracks.len())
            .filter(|&i| !state.arrived[i] && current_event(tracks, &state, i).is_some())
            .map(|i| arrive(tracks, &state, i))
            .collect();
        if successors.is_empty() {
            let progress: usize = state.positions.iter().sum();
            if deepest.as_ref().is_none_or(|(_, best)| progress > *best) {
                deepest = Some((state, progress));
            }
            continue;
        }
        for (next, release) in successors {
            if visited.contains_key(&next) {
                continue;
            }
            if visited.len() >= max_states {
                // Bound reached: feasibility is unknown, so never reject.
                return None;
            }
            visited.insert(next.clone(), Visit { parent: Some(state.clone()), release });
            stack.push(next);
        }
    }
    deepest.map(|(state, _)| describe_stall(tracks, &visited, &state))
}

fn describe_stalled_device(s: &StalledDevice) -> String {
    format!(
        "device \"{}\" waits at {} lock \"{}\" (step {}; {}/{} arrived: {})",
        s.device,
        s.event.tool,
        s.event.lock,
        s.event.step_index,
        s.waiting_with.len(),
        js_number(s.event.device_count),
        s.waiting_with.join(", "),
    )
}

fn format_deadlock(d: &CoordinationDeadlock) -> String {
    let mut locks: Vec<String> = Vec::new();
    for s in &d.stalled {
        let lock = format!("\"{}\"", s.event.lock);
        if !locks.contains(&lock) {
            locks.push(lock);
        }
    }
    let released = if d.released_generations.is_empty() { "none".to_string() } else { d.released_generations.join(" -> ") };
    let finished = if d.finished.is_empty() {
        String::new()
    } else {
        format!(" Tracks already finished (cannot arrive again): {}.", d.finished.join(", "))
    };
    format!(
        "barrier/criticalSection coordination can never complete: under every possible arrival order at least one device track deadlocks. \
         One reachable stall: {}. \
         Locks involved: {}. Generations released before the stall: {released}.{finished} \
         Each device's track runs sequentially, so a device blocked at one lock never reaches the later lock its peers are waiting at. \
         Reorder the coordination steps so devices visit shared locks in a consistent order, or add the arrivals the stalled locks are missing.",
        d.stalled.iter().map(describe_stalled_device).collect::<Vec<_>>().join("; "),
        locks.join(", "),
    )
}

#[cfg(test)]
#[path = "coordination/tests.rs"]
mod tests;
