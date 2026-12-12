//! `tooling_stage`, `tooling_apply` and `tooling_rollback` (#862): changing the Android packages
//! simee manages, in the steps `docs/research/tooling-updates.md` "Stage, then apply" describes.
//!
//! - **Stage** downloads, verifies and unpacks the newest revision `tooling_check` found, beside
//!   the SDK (`emu_sdk::stage`), after the `download` class says yes and the disk has room. The
//!   installed package is untouched.
//! - **Apply** moves a stage into place, keeping the copy it replaces as the package's one
//!   rollback copy (until the next good apply or 7 days), after the `apply` class says yes and no
//!   running device uses the target. `when: "idle"` waits for the last such device to stop
//!   instead of refusing. A revision that isn't newer than the installed one is never applied: a
//!   downgrade is only `tooling_rollback`, which restores the rollback copy.
//! - **Rollback** swaps the rollback copy back, through the same policy and in-use checks.
//!
//! Every switch goes through `sim_core::tooling_policy::decide`: a pin or `never` refuses, `ask`
//! needs `confirm: true` (the CLI prompt and the MCP confirmation supply it after a person said
//! yes), and `auto` runs unasked only for what the lock file names. The SDK's own `emulator`
//! package isn't managed: it can't be named. simee's renderer keeps its revisions side by side and
//! has no staged form, so `tooling_apply` of `simee-renderer` fetches and switches in one step
//! (both the `download` and the `apply` class must agree) and `tooling_rollback` repoints
//! `current`.
//!
//! The in-use check reads the inventory right before each switch; a device that boots in the
//! instant between that read and the rename isn't seen (nothing coordinates with a booting
//! emulator: it reads the image's files as they are). Progress goes to the call's hooks
//! (`call_step`), and a cancel stops a download or unpack in flight.

use std::path::Path;
use std::time::{Duration, Instant};

use emu_sdk::stage::Staged;
use emu_sdk::update::{Check, Status};
use emu_sdk::{Revision, Sdk};
use serde_json::{Value, json};
use sim_apple_tooling::tooling_apply::{self, Gate, Use};
use sim_core::tooling_policy::{Action, Class, Context, Decision, Lock, Pins, Policy, decide};

use super::check::Package;
use super::policy::{self, RENDERER_ID};
use crate::params::{opt_bool, str_param};
use crate::progress::{call_canceled, call_progress, call_step};

/// How long `when: "idle"` waits by default, and the most it may be asked to.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(3600);
pub const MAX_WAIT: Duration = Duration::from_secs(24 * 3600);

/// The ids a call may name: what is installed and managed (`policy::installed_from`).
fn check_items(items: &[String], managed: &[String]) -> Result<(), String> {
    for i in items {
        if i == "emulator" {
            return Err("the SDK's own `emulator` package isn't managed: sdkmanager owns it".into());
        }
        if !managed.contains(i) {
            return Err(format!(
                "'{i}' isn't an installed package simee manages ({}): `simee tooling list` shows them",
                if managed.is_empty() { "none installed".to_owned() } else { managed.join(", ") }
            ));
        }
    }
    Ok(())
}

pub(super) fn items_param(p: &Value) -> Result<Option<Vec<String>>, String> {
    match p.get("items") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| "`items` takes package ids (strings)".to_owned()))
            .collect::<Result<_, _>>()
            .map(Some),
        Some(_) => Err("`items` is a list of package ids".into()),
    }
}

fn android_only(p: &Value, method: &str) -> Result<(), String> {
    match str_param(p, "platform") {
        Some("ios") if method == "tooling_rollback" => Err("an iOS runtime has no rollback copy: `tooling_apply {platform: ios}` adds a \
             runtime beside those installed, which stay until `tooling_cleanup {platform: ios}` offers them; a new one goes the same way"
            .into()),
        Some("ios") => Err(format!("{method} with platform ios runs in `apple_change` (#867)")),
        Some(platform) if platform != "android" => Err(format!("{method} changes Android's tools; '{platform}' has none yet (#865)")),
        _ => Ok(()),
    }
}

/// `tooling_stage`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageOptions {
    /// The packages to stage; `None`: every one with an update.
    pub items: Option<Vec<String>>,
    pub channel: &'static str,
    pub confirm: bool,
    /// `accept_android_sdk_license` (#3029).
    pub accept_license: bool,
}

pub fn stage_options(p: &Value) -> Result<StageOptions, String> {
    android_only(p, "tooling_stage")?;
    let channel = match str_param(p, "channel") {
        Some(c) => emu_sdk::update::parse_channel(c).map_err(|e| e.to_string())?,
        None => "stable",
    };
    Ok(StageOptions {
        items: items_param(p)?,
        channel,
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        accept_license: opt_bool(p, "accept_android_sdk_license")?.unwrap_or(false),
    })
}

/// What `when` and `wait_secs` ask of an apply or rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// `when: "idle"`: wait for the devices that use the target to stop, instead of refusing.
    pub idle: bool,
    pub wait: Duration,
}

pub(super) fn timing(p: &Value) -> Result<Timing, String> {
    let idle = match str_param(p, "when") {
        None | Some("now") => false,
        Some("idle") => true,
        Some(other) => return Err(format!("`when` is `now` or `idle`, not '{other}'")),
    };
    let wait = match p.get("wait_secs") {
        None | Some(Value::Null) => DEFAULT_WAIT,
        Some(v) => {
            let n = v.as_u64().ok_or("`wait_secs` is a number of seconds")?;
            Duration::from_secs(n).min(MAX_WAIT)
        }
    };
    Ok(Timing { idle, wait })
}

/// `tooling_apply`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOptions {
    /// The packages to apply; `None`: every package with a stage.
    pub items: Option<Vec<String>>,
    pub timing: Timing,
    pub confirm: bool,
}

pub fn apply_options(p: &Value) -> Result<ApplyOptions, String> {
    android_only(p, "tooling_apply")?;
    Ok(ApplyOptions { items: items_param(p)?, timing: timing(p)?, confirm: opt_bool(p, "confirm")?.unwrap_or(false) })
}

/// `tooling_rollback`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackOptions {
    pub item: String,
    pub timing: Timing,
    pub confirm: bool,
}

pub fn rollback_options(p: &Value) -> Result<RollbackOptions, String> {
    android_only(p, "tooling_rollback")?;
    let item = str_param(p, "item").ok_or("missing `item`: the package to roll back (`simee tooling list` shows them)")?.to_owned();
    Ok(RollbackOptions { item, timing: timing(p)?, confirm: opt_bool(p, "confirm")?.unwrap_or(false) })
}

/// Minutes after local midnight, `None` where the host can't say (no `date`, Windows): a window
/// then never matches, which is the conservative reading.
pub fn local_minute() -> Option<u32> {
    let out = std::process::Command::new("date").arg("+%H %M").output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parts = text.split_whitespace().map(|n| n.parse::<u32>().ok());
    Some(parts.next()?? * 60 + parts.next()??)
}

/// Bytes available to a user on the volume holding `path`, `None` where that isn't known.
pub fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        path.ancestors().find_map(|p| rustix::fs::statvfs(p).ok()).map(|s| s.f_bavail.saturating_mul(s.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The policy, lock and pins in force, read once per call. A state file that doesn't parse leaves
/// everything asking, as `tooling_policy` reports.
pub(super) struct Rules {
    pub(super) policy: Policy,
    pub(super) lock: Option<Lock>,
    pub(super) pins: Pins,
    /// Why the defaults are in force.
    pub(super) problem: Option<String>,
}

impl Rules {
    pub(super) fn read(state: &Path) -> Rules {
        match policy::read_state(state) {
            Err(e) => Rules { policy: Policy::default(), lock: None, pins: Pins::default(), problem: Some(e) },
            Ok(s) => {
                let (lock, problem) = match policy::read_lock(&s.lock_path(state)) {
                    Ok(l) => (l, None),
                    Err(e) => (None, Some(format!("the lock file can't be used ({e}): `auto` asks"))),
                };
                Rules { policy: s.policy, lock, pins: s.pins, problem }
            }
        }
    }

    pub(super) fn decide(&self, minute: Option<u32>, action: &Action) -> Decision {
        decide(&self.policy, self.lock.as_ref(), &self.pins, Context { minute_of_day: minute }, action)
    }
}

/// What a call reads from the host, so tests give it fakes.
pub struct HostView<'a> {
    pub sdk: &'a Sdk,
    /// The AVD home the call computed for: goldens live under it, so a rebuild command names it.
    pub avd_home: &'a Path,
    pub state: &'a Path,
    /// A fresh `tooling_inventory` (no sizes): called before each switch.
    pub inventory: Box<dyn Fn() -> Value + 'a>,
    /// Free bytes on the volume holding a path.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    pub minute: Option<u32>,
    /// How often `when: "idle"` looks again.
    pub poll: Duration,
    /// The license a download is under.
    pub terms: fn(&Sdk, &emu_sdk::Download) -> emu_sdk::license::Terms,
    /// Whether `SIMEE_ACCEPT_ANDROID_SDK_LICENSE` says yes.
    pub env_accepts: bool,
}

/// The ids of the installed managed packages in `inventory`.
pub fn managed_ids(inventory: &Value) -> Vec<String> {
    policy::installed_from(inventory).into_iter().map(|(id, _)| id).collect()
}

pub(super) fn result(id: &str, status: &str, fields: Value) -> Value {
    let mut v = json!({"id": id, "status": status});
    if let (Some(out), Some(extra)) = (v.as_object_mut(), fields.as_object()) {
        out.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    v
}

/// The call's result: the per-item results and what they add up to.
fn report(method: &str, results: Vec<Value>, rules: &Rules) -> Value {
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let mut out = json!({
        "platform": "android",
        "method": method,
        "done": count("staged") + count("applied") + count("rolled_back"),
        "needs_confirmation": count("needs_confirmation") > 0,
        "needs_license": count("needs_license") > 0,
        "results": results,
    });
    if count("needs_license") > 0 {
        out["license_note"] = json!(
            "nothing was downloaded for the items that need a license: read it at the URL each names, then repeat the call with \
             `accept_android_sdk_license: true` (or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 where simee runs)"
        );
    }
    if count("needs_confirmation") > 0 {
        out["note"] =
            json!("nothing was changed for the items that need confirmation: ask a person, then repeat the call with `confirm: true`");
    }
    if let Some(p) = &rules.problem {
        out["policy_note"] = json!(p);
    }
    out["note_emulator"] = json!("the SDK's own `emulator` package isn't managed: sdkmanager owns it");
    out
}

/// A package's use in `inventory`: renderer revisions count together (a running emu doesn't
/// record which one it loaded).
fn use_state(inventory: &Value, id: &str) -> Use {
    let items = inventory["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    let strings =
        |i: &Value| i["in_use_by"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>();
    if id == RENDERER_ID {
        let all: Vec<&Value> = items.iter().filter(|i| i["kind"] == "renderer").collect();
        if let Some(busy) = all.iter().find(|i| i["in_use"] == true) {
            return Use::Busy(strings(busy));
        }
        return if all.iter().any(|i| i["in_use"].is_null()) { Use::Unknown } else { Use::Idle };
    }
    match items.iter().find(|i| i["id"] == id && matches!(i["kind"].as_str(), Some("system_image" | "platform_tools"))) {
        Some(i) => tooling_apply::use_of(i["in_use"].as_bool(), &strings(i)),
        None => Use::Unknown,
    }
}

/// What `kind` (`avd`, `golden`) names the package in `inventory`.
fn referrers_of(inventory: &Value, id: &str, kind: &str) -> Vec<String> {
    let item = inventory["items"].as_array().into_iter().flatten().find(|i| i["id"] == id);
    item.and_then(|i| i["referenced_by"].as_array())
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == kind)
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect()
}

/// AVDs that name the package (they keep their userdata across a switch).
fn avds_of(inventory: &Value, id: &str) -> Vec<String> {
    referrers_of(inventory, id, "avd")
}

/// A throwaway AVD name no other call has: `tooling_apply::REBUILD_AVD`, a dash and random hex
/// (clock nanoseconds when the OS gives no random bytes). Here, not in sim-core, which the
/// website builds for wasm (no OS entropy, no clock).
fn rebuild_name() -> String {
    let tail = sim_core::entropy::hex(4).unwrap_or_else(|_| {
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        format!("{:x}{:x}", d.as_secs(), d.subsec_nanos())
    });
    format!("{}-{tail}", tooling_apply::REBUILD_AVD)
}

/// The golden step of a system image's switch: which goldens are stale and how to rebuild.
/// `installed` is the revision now in place.
fn golden_step(inventory: &Value, id: &str, installed: &str, avd_home: &Path, sdk_root: &Path) -> Value {
    if !id.starts_with("system-images;") {
        return Value::Null;
    }
    let item = inventory["items"].as_array().into_iter().flatten().find(|i| i["id"] == id);
    let goldens: Vec<(String, Option<String>)> = item
        .and_then(|i| i["referenced_by"].as_array())
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "golden")
        .filter_map(|r| Some((r["id"].as_str()?.to_owned(), r["revision"].as_str().map(str::to_owned))))
        .collect();
    match tooling_apply::GoldenPlan::new(id, installed, &goldens, avds_of(inventory, id).len()) {
        Some(p) => {
            json!({"status": if p.current { "current" } else { "stale" }, "stale": p.stale, "rebuild": p.command(&avd_home.to_string_lossy(), &sdk_root.to_string_lossy(), &rebuild_name()), "shape": tooling_apply::SHAPE_NOTE,
            "note": "the rebuild creates a throwaway AVD on the image (the only step that builds a golden; `-require-golden` makes it fail when none is built) and deletes it, under the AVD home and SDK named in the command; apply doesn't run it, since it boots a device. The build removes the stale goldens when it publishes"})
        }
        None => json!({"status": "none", "note": "no golden or AVD uses this image"}),
    }
}

fn consequences(id: &str, avds: &[String]) -> Vec<String> {
    let mut notes = Vec::new();
    if id.starts_with("system-images;") {
        if !avds.is_empty() {
            notes.push(format!(
                "{} keep{} their userdata; the next boot on the new image runs Android's post-upgrade work (dexopt, first-boot steps)",
                avds.join(", "),
                if avds.len() == 1 { "s" } else { "" }
            ));
        }
        notes.push("the image's golden is rebuilt on the next `create`, which costs one first boot (`golden` says how to do it in the maintenance window)".into());
    }
    notes
}

pub(super) fn ask_fields(why: Option<String>, mut extra: Value) -> Value {
    extra["reason"] = json!(why.unwrap_or_else(|| "the policy asks a person first".into()));
    extra
}

/// `tooling_stage`: stages the newest revision of each package with an update.
pub fn stage(h: &HostView, o: &StageOptions, candidates: &[(Package, Check)]) -> Result<Value, String> {
    let rules = Rules::read(h.state);
    let managed: Vec<String> = candidates.iter().map(|(p, _)| p.id.clone()).collect();
    if let Some(items) = &o.items {
        check_items(items, &managed)?;
    }
    let named = o.items.is_some();
    let todo: Vec<&(Package, Check)> = candidates.iter().filter(|(p, _)| o.items.as_ref().is_none_or(|i| i.contains(&p.id))).collect();
    let total = todo.iter().filter(|(_, c)| named || c.status == Status::Update).count() as u64;
    let mut results = Vec::new();
    let mut n = 0u64;
    for (pkg, check) in todo {
        if !named && check.status != Status::Update {
            continue;
        }
        if call_canceled() {
            results.push(result(&pkg.id, "canceled", json!({"reason": "the call was canceled before it started this package"})));
            continue;
        }
        n += 1;
        call_step("staging", n - 1, total, format!("{}: checking", pkg.id));
        results.push(stage_one(h, o, &rules, pkg, check, (n - 1, total)));
    }
    Ok(report("tooling_stage", results, &rules))
}

fn stage_one(h: &HostView, o: &StageOptions, rules: &Rules, pkg: &Package, check: &Check, step: (u64, u64)) -> Value {
    let id = pkg.id.as_str();
    if pkg.id == RENDERER_ID {
        return result(
            id,
            "skipped",
            json!({"reason": "the renderer has no staged form: `tooling_apply` fetches and switches it in one step"}),
        );
    }
    if check.status != Status::Update {
        let why = check.reason.clone().unwrap_or_else(|| format!("{}: nothing to stage", check.status.as_str()));
        return result(id, "skipped", json!({"check": check.status.as_str(), "reason": why}));
    }
    let Some(d) = &check.newest else { return result(id, "skipped", json!({"reason": "no newer revision is known"})) };
    let rev = d.revision.to_string();
    let info = json!({"installed": pkg.revision.map(|r| r.to_string()), "revision": rev, "channel": d.channel, "archive_bytes": d.size});
    let action = Action { class: Class::Download, id, revision: Some(&rev), in_use: None, unreferenced: false };
    match tooling_apply::gate(rules.decide(h.minute, &action), o.confirm) {
        Gate::Refused(why) => return result(id, "refused", json!({"reason": why, "revision": rev})),
        Gate::NeedsPerson(why) => {
            let mut fields = ask_fields(why, info);
            fields["would"] = json!(format!("download {} and unpack it beside the SDK", tooling_apply::size(d.size)));
            return result(id, "needs_confirmation", fields);
        }
        Gate::Go { .. } => {}
    }
    let need = tooling_apply::space_needed(d.size);
    if let Err(why) = tooling_apply::check_space((h.free)(h.sdk.root()), need, &format!("{id} r{rev}")) {
        return result(id, "refused", json!({"reason": why, "revision": rev, "space_needed": need}));
    }
    // The license comes before the first byte (#3029), as in `tooling_install`.
    let terms = (h.terms)(h.sdk, d);
    let accepted = super::install::license_check(h.sdk.root(), &terms, o.accept_license, h.env_accepts, id, &d.path, &rev);
    let via = match accepted {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    call_step("staging", step.0, step.1, format!("{id}: license {} (accepted: {})", terms.line(), via.name()));
    let mut sdk = h.sdk.clone();
    let name = id.to_owned();
    sdk.hooks = emu_sdk::Hooks {
        canceled: Some(std::sync::Arc::new(call_canceled)),
        progress: Some(std::sync::Arc::new(move |m| call_step("staging", step.0, step.1, format!("{name}: {m}")))),
    };
    match sdk.stage(d) {
        Ok(staged) => result(
            id,
            "staged",
            json!({"revision": rev, "installed": pkg.revision.map(|r| r.to_string()), "dir": staged.dir, "bytes": staged.meta.bytes,
                   "next": format!("`tooling_apply` with items [\"{id}\"] switches it in")}),
        ),
        Err(emu_sdk::Error::Canceled) => {
            result(id, "canceled", json!({"reason": "canceled while staging; a partial download is kept to resume", "revision": rev}))
        }
        Err(e) => result(id, "failed", json!({"reason": e.to_string(), "revision": rev})),
    }
}

/// The newest stage of `path`, if any.
fn newest_stage(staged: &[Staged], path: &str) -> Option<Staged> {
    staged.iter().filter(|s| s.meta.package == path).max_by_key(|s| s.meta.revision.parse::<Revision>().ok()).cloned()
}

/// Waits (when `t.idle`) until nothing uses `id`, reading its use with `use_now` every `poll`;
/// returns the final use. Refuses to wait on an unknown use. `Err` is the result to report. The
/// Android switches and the Apple runtimes' apply (`apple_change.rs`) wait the same way.
pub(super) fn settle(id: &str, t: Timing, poll: Duration, use_now: &dyn Fn() -> Use) -> Result<Use, Value> {
    let started = Instant::now();
    loop {
        let u = use_now();
        if tooling_apply::may_switch(&u, t.idle) {
            return Ok(u);
        }
        let why = tooling_apply::blocked(&u, t.idle).unwrap_or_default();
        let by = if let Use::Busy(by) = &u { json!(by) } else { json!([]) };
        let waitable = t.idle && matches!(u, Use::Busy(_));
        if !waitable {
            let status = if matches!(u, Use::Busy(_)) { "busy" } else { "unknown_use" };
            return Err(result(
                id,
                status,
                json!({"reason": why, "in_use_by": by, "hint": "stop those devices, or pass `when: \"idle\"` to wait for them"}),
            ));
        }
        if started.elapsed() >= t.wait {
            return Err(result(
                id,
                "busy",
                json!({"reason": format!("{why}, still after waiting {} s", t.wait.as_secs()), "in_use_by": by}),
            ));
        }
        if call_canceled() {
            return Err(result(id, "canceled", json!({"reason": format!("canceled while waiting: {why}"), "in_use_by": by})));
        }
        call_progress(&format!("{id}: waiting for {} to stop", if let Use::Busy(b) = &u { b.join(", ") } else { String::new() }));
        std::thread::sleep(poll);
    }
}

fn in_use_of(u: &Use) -> Option<bool> {
    match u {
        Use::Idle => Some(false),
        Use::Busy(_) => Some(true),
        Use::Unknown => None,
    }
}

/// The switch both `apply` and `rollback` make once the checks pass.
pub(super) struct Switch<'a> {
    pub(super) id: &'a str,
    /// The revision it leads to.
    pub(super) to: &'a str,
    pub(super) timing: Timing,
    pub(super) confirm: bool,
    pub(super) what: &'a str,
}

/// Policy and in-use checks for a switch; `Ok(who)` when it may go on, `Err(result)` otherwise.
fn clear(h: &HostView, rules: &Rules, s: &Switch) -> Result<&'static str, Value> {
    clear_with(rules, h.minute, h.poll, &|| use_state(&(h.inventory)(), s.id), s)
}

/// [`clear`] over any reading of the target's use: the Apple runtimes' apply shares it.
pub(super) fn clear_with(
    rules: &Rules,
    minute: Option<u32>,
    poll: Duration,
    use_now: &dyn Fn() -> Use,
    s: &Switch,
) -> Result<&'static str, Value> {
    let id = s.id;
    // First as if the target were idle when the caller waits for that, so a person is asked
    // before a long wait, not after it.
    let assumed = if s.timing.idle { Some(false) } else { in_use_of(&use_now()) };
    let ask = |why: Option<String>| result(id, "needs_confirmation", ask_fields(why, json!({"revision": s.to, "would": s.what})));
    let decision = |in_use| rules.decide(minute, &Action { class: Class::Apply, id, revision: Some(s.to), in_use, unreferenced: false });
    match tooling_apply::gate(decision(assumed), s.confirm) {
        Gate::Refused(why) => return Err(result(id, "refused", json!({"reason": why, "revision": s.to}))),
        Gate::NeedsPerson(why) => return Err(ask(why)),
        Gate::Go { .. } => {}
    }
    let u = settle(id, s.timing, poll, use_now)?;
    // Again with what the devices really are now.
    match tooling_apply::gate(decision(in_use_of(&u)), s.confirm) {
        Gate::Refused(why) => Err(result(id, "refused", json!({"reason": why, "revision": s.to}))),
        Gate::NeedsPerson(why) => Err(ask(why)),
        Gate::Go { by_policy } => Ok(if by_policy { "policy" } else { "api" }),
    }
}

/// `tooling_apply`: switches staged packages in. `renderer`: the check of `simee-renderer`, for
/// when it is named.
pub fn apply(h: &HostView, o: &ApplyOptions, renderer: Option<&(Package, Check)>) -> Result<Value, String> {
    let rules = Rules::read(h.state);
    let inventory = (h.inventory)();
    let managed = managed_ids(&inventory);
    if let Some(items) = &o.items {
        check_items(items, &managed)?;
    }
    let staged = h.sdk.staged();
    let mut ids: Vec<String> = match &o.items {
        Some(items) => items.clone(),
        None => {
            let mut ids: Vec<String> = staged.iter().map(|s| s.meta.package.clone()).filter(|p| managed.contains(p)).collect();
            ids.sort();
            ids.dedup();
            ids
        }
    };
    ids.retain(|id| !id.is_empty());
    let total = ids.len() as u64;
    let mut results = Vec::new();
    for (n, id) in ids.iter().enumerate() {
        if call_canceled() {
            results.push(result(id, "canceled", json!({"reason": "the call was canceled before it started this package"})));
            continue;
        }
        call_step("applying", n as u64, total, format!("{id}: checking"));
        if id == RENDERER_ID {
            results.push(apply_renderer(h, &rules, o, renderer));
            continue;
        }
        let Some(stage) = newest_stage(&staged, id) else {
            results.push(result(id, "not_staged", json!({"reason": "nothing is staged for it: `tooling_stage` first"})));
            continue;
        };
        results.push(apply_one(h, &rules, o, &inventory, id, &stage));
    }
    Ok(report("tooling_apply", results, &rules))
}

fn apply_one(h: &HostView, rules: &Rules, o: &ApplyOptions, inventory: &Value, id: &str, stage: &Staged) -> Value {
    let to = stage.meta.revision.as_str();
    let installed: Option<Revision> = inventory["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["id"] == id && matches!(i["kind"].as_str(), Some("system_image" | "platform_tools")))
        .and_then(|i| i["revision"].as_str())
        .and_then(|r| r.parse().ok());
    let staged_rev: Option<Revision> = to.parse().ok();
    // Never a downgrade, and nothing to do for the same revision. An installed revision nobody
    // can read, or a stage whose revision doesn't parse, can't be shown to be newer.
    match (installed, staged_rev) {
        (Some(have), Some(new)) if new <= have => {
            return result(
                id,
                "skipped",
                json!({"reason": format!("the staged revision {new} isn't newer than the installed {have}: apply never downgrades (`tooling_rollback` restores the rollback copy)"),
                       "revision": to}),
            );
        }
        (None, _) | (_, None) => {
            return result(
                id,
                "skipped",
                json!({"reason": "the installed or staged revision can't be read, so the stage can't be shown to be newer: nothing was changed", "revision": to}),
            );
        }
        _ => {}
    }
    let avds = avds_of(inventory, id);
    let what = format!("switch {id} to r{to} (the installed one is kept as the rollback copy)");
    let sw = Switch { id, to, timing: o.timing, confirm: o.confirm, what: &what };
    let who = match clear(h, rules, &sw) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if call_canceled() {
        return result(id, "canceled", json!({"reason": "canceled before the switch"}));
    }
    let mut sdk = h.sdk.clone();
    sdk.history = h.state.join(super::registry::DIR).join("history.jsonl");
    match sdk.apply(stage, who) {
        Ok(a) => result(
            id,
            "applied",
            json!({"from": a.from, "to": a.to, "dir": a.dest, "rollback_copy": a.previous, "by": who, "notes": consequences(id, &avds),
                   "golden": golden_step(inventory, id, to, h.avd_home, h.sdk.root()), "undo": format!("`tooling_rollback` with item \"{id}\"")}),
        ),
        Err(e) => result(id, "failed", json!({"reason": e.to_string(), "revision": to})),
    }
}

/// Fetches and switches simee's renderer to the newest revision `check` found.
fn apply_renderer(h: &HostView, rules: &Rules, o: &ApplyOptions, check: Option<&(Package, Check)>) -> Value {
    let id = RENDERER_ID;
    let Some((pkg, check)) = check else {
        return result(id, "skipped", json!({"reason": "no manifest check of the renderer is available"}));
    };
    let Some(d) = check.newest.as_ref().filter(|_| check.status == Status::Update) else {
        let why = check.reason.clone().unwrap_or_else(|| format!("{}: nothing to apply", check.status.as_str()));
        return result(id, "skipped", json!({"check": check.status.as_str(), "reason": why}));
    };
    let rev = d.revision.to_string();
    let download = Action { class: Class::Download, id, revision: Some(&rev), in_use: None, unreferenced: false };
    match tooling_apply::gate(rules.decide(h.minute, &download), o.confirm) {
        Gate::Refused(why) => return result(id, "refused", json!({"reason": why, "revision": rev})),
        Gate::NeedsPerson(why) => {
            return result(
                id,
                "needs_confirmation",
                ask_fields(
                    why,
                    json!({"revision": rev, "would": format!("download {} and switch the renderer to it", tooling_apply::size(d.size))}),
                ),
            );
        }
        Gate::Go { .. } => {}
    }
    let need = tooling_apply::space_needed(d.size);
    if let Err(why) = tooling_apply::check_space((h.free)(h.sdk.root()), need, &format!("the renderer r{rev}")) {
        return result(id, "refused", json!({"reason": why, "revision": rev, "space_needed": need}));
    }
    let what = format!("switch the renderer to r{rev} (the current one is kept as the rollback copy)");
    let sw = Switch { id, to: &rev, timing: o.timing, confirm: o.confirm, what: &what };
    let who = match clear(h, rules, &sw) {
        Ok(w) => w,
        Err(r) => return r,
    };
    let mut sdk = h.sdk.clone();
    sdk.history = h.state.join(super::registry::DIR).join("history.jsonl");
    let name = id.to_owned();
    sdk.hooks = emu_sdk::Hooks {
        canceled: Some(std::sync::Arc::new(call_canceled)),
        progress: Some(std::sync::Arc::new(move |m| call_progress(&format!("{name}: {m}")))),
    };
    let from = pkg.revision.map(|r| r.to_string());
    match sdk.install_renderer(d) {
        Ok(i) => result(
            id,
            "applied",
            json!({"from": from, "to": rev, "dir": i.dir, "by": who, "undo": "`tooling_rollback` with item \"simee-renderer\""}),
        ),
        Err(emu_sdk::Error::Canceled) => result(id, "canceled", json!({"reason": "canceled while fetching; nothing was switched"})),
        Err(e) => result(id, "failed", json!({"reason": e.to_string(), "revision": rev})),
    }
}

/// `tooling_rollback`: restores a package's rollback copy.
pub fn rollback(h: &HostView, o: &RollbackOptions) -> Result<Value, String> {
    let rules = Rules::read(h.state);
    let inventory = (h.inventory)();
    check_items(std::slice::from_ref(&o.item), &managed_ids(&inventory))?;
    let id = o.item.as_str();
    call_step("rolling back", 0, 1, format!("{id}: checking"));
    let mut sdk = h.sdk.clone();
    sdk.history = h.state.join(super::registry::DIR).join("history.jsonl");
    let renderer = id == RENDERER_ID;
    // (revision, when it was replaced): a copy past its retention is gone for rollback purposes
    // and is pruned, whatever a prune that hasn't run yet would have left.
    let copy: Option<(Option<String>, u64)> = if renderer {
        emu_sdk::renderer::previous(h.sdk.root()).map(|p| (Some(p.revision), p.replaced_at))
    } else {
        h.sdk.previous(id).map(|p| (p.meta.revision, p.meta.replaced_at))
    };
    let now = std::time::SystemTime::now();
    let aged = copy.as_ref().filter(|(_, at)| emu_sdk::stage::past_retention(*at, now)).map(|(rev, _)| rev.clone());
    if let Some(rev) = aged {
        let removed = sdk.prune(now);
        let days = emu_sdk::stage::RETENTION_DAYS;
        let what = rev.map_or_else(|| "the rollback copy".to_owned(), |r| format!("the rollback copy r{r}"));
        let reason = format!(
            "{what} is older than {days} days, the time one is kept after an apply replaces it, so it can't be restored{}",
            if removed.is_empty() { "" } else { " (it was removed)" }
        );
        return Ok(report("tooling_rollback", vec![result(id, "no_rollback_copy", json!({"reason": reason, "aged_out": true}))], &rules));
    }
    let to: Option<String> = copy.and_then(|(rev, _)| rev);
    let Some(to) = to else {
        let kept = format!("one is kept for {} days after an apply replaces it", emu_sdk::stage::RETENTION_DAYS);
        return Ok(report(
            "tooling_rollback",
            vec![result(id, "no_rollback_copy", json!({"reason": format!("no rollback copy ({kept})")}))],
            &rules,
        ));
    };
    let avds = avds_of(&inventory, id);
    let what = format!("restore {id} r{to}; the installed one becomes the rollback copy");
    let sw = Switch { id, to: &to, timing: o.timing, confirm: o.confirm, what: &what };
    let r = match clear(h, &rules, &sw) {
        Err(r) => r,
        Ok(who) if call_canceled() => result(id, "canceled", json!({"reason": "canceled before the switch", "by": who})),
        Ok(who) if renderer => match sdk.rollback_renderer(who) {
            Ok((from, to)) => result(id, "rolled_back", json!({"from": from.map(|r| r.to_string()), "to": to.to_string(), "by": who})),
            Err(e) => result(id, "failed", json!({"reason": e.to_string()})),
        },
        Ok(who) => match sdk.rollback(id, who) {
            Ok(a) => result(
                id,
                "rolled_back",
                json!({"from": a.from, "to": a.to, "dir": a.dest, "rollback_copy": a.previous, "by": who, "notes": consequences(id, &avds)}),
            ),
            Err(e) => result(id, "failed", json!({"reason": e.to_string()})),
        },
    };
    Ok(report("tooling_rollback", vec![r], &rules))
}

#[cfg(test)]
#[path = "change_tests.rs"]
mod tests;
