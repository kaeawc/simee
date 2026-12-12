//! iOS goldens (#1100): `golden_ensure`, `golden_list` and `boot_many {clone_from, count}`'s
//! clones. What a golden is, the registry file and every decision are `sim_apple_tooling::ios_golden`;
//! this module asks the simulator service and does the work.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sim_apple_tooling::ios_golden::{self as reg, Ensure, Golden, Validity};
use sim_core::boot_watch::{self, Watchdog};
use sim_core::clone_slots::{Outcome, Slots};
use sim_core::device::{DeviceState, RuntimeInfo};
use sim_coresim::{Context, Device};

use super::{Session, boot_device, boot_plan, shutdown_device};
use crate::params::{err, need_str, opt_bool, str_param};
use crate::settle::round;

/// How long a golden's shutdown may take before the build gives up.
const SHUTDOWN: Duration = Duration::from_secs(120);

/// How long a call waits for the build lock (another golden being built) or a golden's clones.
const LOCK_WAIT: Duration = Duration::from_secs(600);

fn lock_deadline() -> Instant {
    Instant::now() + LOCK_WAIT
}

/// The state directory the registry lives in.
fn state() -> Result<PathBuf, String> {
    crate::state_dir().ok_or_else(|| "no state directory for the golden registry: set HOME or SIMEE_STATE_DIR".into())
}

/// The registry as it is, or empty when there is no state directory or the file can't be read:
/// for labeling a listing only. Never for a decision that protects a golden.
pub(crate) fn registry_or_empty() -> reg::Registry {
    state().ok().and_then(|s| reg::read(&s).ok()).unwrap_or_default()
}

/// `boot_many`'s refusal of a golden among the devices it was given (exact UDIDs and names). A
/// registry that can't be read is an error naming the file: a golden can't be told from another
/// device, and booting one changes what every clone starts from.
pub(crate) fn refuse_goldens(devices: &[(String, String)]) -> Result<(), String> {
    refuse_goldens_in(crate::state_dir().as_deref(), devices)
}

fn refuse_goldens_in(state: Option<&Path>, devices: &[(String, String)]) -> Result<(), String> {
    // No state directory: no registry was ever written, so no golden exists.
    let r = match state {
        Some(dir) => reg::read(dir).map_err(|e| format!("boot_many can't tell whether a device is a golden: {e}"))?,
        None => reg::Registry::default(),
    };
    reg::refuse_goldens(&r, devices.iter().map(|(u, n)| (u.as_str(), n.as_str())))
}

/// The Xcode simee uses, as `27.2.0 (27B52)`, when its `version.plist` can be read.
fn xcode_label() -> Option<String> {
    let dir = sim_apple_tooling::xcode_host::developer_dir().ok()?;
    let app = sim_core::support::xcode_app(&dir)?;
    let plist = std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok()?;
    let (v, build) = sim_core::support::xcode_version(&plist)?;
    let version = format!("{}.{}.{}", v.major, v.minor, v.patch);
    Some(match build {
        Some(b) => format!("{version} ({b})"),
        None => version,
    })
}

/// The usable runtime `query` names: by identifier first, then by name (ignoring case).
fn runtime<'a>(runtimes: &'a [RuntimeInfo], query: &str) -> Result<&'a RuntimeInfo, String> {
    let usable = || runtimes.iter().filter(|r| r.available);
    usable()
        .find(|r| r.identifier.eq_ignore_ascii_case(query))
        .or_else(|| usable().find(|r| r.name.eq_ignore_ascii_case(query)))
        .ok_or_else(|| sim_core::device::runtime_not_installed(runtimes, query))
}

/// How `g` stands on this host: whether its device is in the set and the build installed under
/// its runtime's identifier.
fn judge(ctx: &Context, runtimes: &[RuntimeInfo], g: &Golden) -> Validity {
    let build = runtimes.iter().find(|r| r.available && r.identifier.eq_ignore_ascii_case(&g.runtime)).map(|r| r.build.as_str());
    reg::validity(g, ctx.device(&g.udid).is_ok(), build)
}

fn golden_json(g: &Golden, v: &Validity) -> Value {
    json!({
        "udid": g.udid,
        "name": g.name,
        "device_type": g.device_type,
        "runtime": g.runtime,
        "runtime_build": g.runtime_build,
        "xcode": g.xcode,
        "created_unix": g.created_unix,
        "set": g.set,
        "profile": g.profile,
        "valid": v.is_valid(),
        "stale_reason": v.reason(),
    })
}

/// `golden_list`: the goldens of the call's device set, each judged now.
pub(super) fn list(s: &mut Session) -> Result<Value, String> {
    let set = s.set()?;
    let r = reg::read(&state()?)?;
    let ctx = s.ctx()?;
    let runtimes = ctx.runtimes().map_err(err)?;
    Ok(Value::Array(r.goldens.iter().filter(|g| g.set == set).map(|g| golden_json(g, &judge(ctx, &runtimes, g))).collect()))
}

/// The settle and timeout options of `p` for the golden's one boot, and its recipe's profile
/// (#2736): settle always on, nothing else of a farm boot (no shaper or environment: a clone
/// inherits neither). The profile shapes the golden's data (what its first boot downloads and
/// stores), which every clone inherits; its disables live on the host by UDID, so a clone boots
/// with whatever profile its own boot names.
fn boot_params(p: &Value) -> Value {
    let mut b = json!({"settle": true});
    for (k, v) in p.as_object().into_iter().flatten() {
        if k == "timeout_s" || (k.starts_with("settle_") && k != "settle") || (k == "profile" && !v.is_null()) {
            b[k] = v.clone();
        }
    }
    b
}

/// `golden_ensure`'s recipe: the launchd profile its one boot runs with, if any.
fn recipe(p: &Value) -> Result<Option<&'static str>, String> {
    Ok(super::profile_param(p)?.map(|profile| profile.name))
}

/// What `golden_ensure` reads of `p` besides the device type and runtime, as text: what the
/// schema's defaults are checked against.
#[cfg(test)]
pub(crate) fn options_text(p: &Value) -> Result<String, String> {
    let rebuild = opt_bool(p, "rebuild")?.unwrap_or(false);
    boot_plan(&boot_params(p), 1, true, || Ok(Vec::new())).map(|plan| format!("rebuild {rebuild}, {plan:?}"))
}

/// Boots `d` until it settles, then shuts it down: a golden's one boot. Returns the boot's
/// timings; a boot that didn't settle is an error (its data may still be mid-migration).
fn boot_once(d: &Device, p: &Value) -> Result<Value, String> {
    let plan = boot_plan(&boot_params(p), 1, true, || Ok(Vec::new()))?;
    let timed = boot_device(d, &plan, &crate::progress::launching)?;
    if timed["settled"] != json!(true) {
        let why = timed["settle_error"].as_str().unwrap_or("it didn't settle");
        return Err(format!("the golden booted but didn't settle ({why}); raise settle_timeout_s on a busy host"));
    }
    if crate::progress::call_canceled() {
        return Err("canceled after the boot".into());
    }
    shutdown_device(d)?;
    let deadline = Instant::now() + SHUTDOWN;
    while d.state() != DeviceState::Shutdown {
        if Instant::now() >= deadline {
            return Err(format!("the golden didn't shut down within {} s", SHUTDOWN.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(timed)
}

/// Why a device isn't deleted now: its boot call was abandoned at its deadline and is still
/// blocked in the simulator service (#2380), and a device is never deleted under its own boot.
fn kept_mid_boot(udid: &str, watchdog: &Watchdog) -> Option<String> {
    watchdog.outstanding(&boot_watch::boot_call(udid)).then(|| {
        format!(
            "{KEPT}: {udid}'s boot call is still stuck in the simulator service, so it wasn't deleted under it; delete it with \
             `simee delete {udid}` once the service answers"
        )
    })
}

/// How [`kept_mid_boot`]'s answer starts.
const KEPT: &str = "kept";

/// Deletes a device a build or a farm made and couldn't finish, shutting it down first; never one
/// whose boot call is still outstanding ([`kept_mid_boot`]).
fn discard(ctx: &Context, d: &Device) -> String {
    if let Some(kept) = kept_mid_boot(&d.udid(), &boot_watch::WATCHDOG) {
        return kept;
    }
    if d.state() != DeviceState::Shutdown {
        let _ = shutdown_device(d);
    }
    match ctx.delete(d) {
        Ok(()) => "the device was deleted".into(),
        Err(e) => format!("deleting the device failed too ({e})"),
    }
}

/// `golden_ensure {device_type, runtime, name?, rebuild?, timeout_s?, settle_*?}`: the valid
/// golden of that device type and runtime in the call's set, or a new one: created, booted once
/// until settled, shut down, then recorded. A stale one (its runtime's build changed, its device
/// gone) is deleted and replaced. One build runs at a time on the host (the registry's build
/// lock), and a golden of the same key built meanwhile is returned.
pub(super) fn ensure(s: &mut Session, p: &Value) -> Result<Value, String> {
    let state = state()?;
    let set = s.set()?;
    if let Some(set) = &set {
        std::fs::create_dir_all(set).map_err(|e| format!("the device set {set}: {e}"))?;
    }
    let rebuild = opt_bool(p, "rebuild")?.unwrap_or(false);
    let profile = recipe(p)?;
    let ctx = s.ctx()?;
    let dt_query = need_str(p, "device_type")?;
    let types = ctx.device_types().map_err(err)?;
    let dt = types
        .iter()
        .find(|t| t.identifier.eq_ignore_ascii_case(dt_query))
        .or_else(|| types.iter().find(|t| t.name.eq_ignore_ascii_case(dt_query)))
        .ok_or_else(|| format!("no device type `{dt_query}` (see `device_types`)"))?
        .clone();
    let runtimes = ctx.runtimes().map_err(err)?;
    let rt = runtime(&runtimes, need_str(p, "runtime")?)?.clone();
    let _building = reg::hold_build(&state, lock_deadline(), &crate::progress::call_canceled)?;
    let now = reg::read(&state)?;
    // The golden this one replaces stays, record and device, until the new one has settled and
    // shut down: a failed build leaves the old golden usable.
    let stale = match reg::ensure(&now, set.as_deref(), &dt.identifier, &rt.identifier, profile, rebuild, |g| judge(ctx, &runtimes, g)) {
        Ensure::Use(g) => return Ok(json!({"golden": golden_json(&g, &Validity::Valid), "built": false})),
        Ensure::Build { stale } => stale,
    };
    if let Some((old, _)) = &stale
        && let Ok(d) = ctx.device(&old.udid)
        && d.state() != DeviceState::Shutdown
    {
        return Err(format!("the golden {} ({}) is running; shut it down before it is rebuilt", old.name, old.udid));
    }
    let name = str_param(p, "name").map_or_else(|| reg::default_name(&dt.name, &rt.name), str::to_owned);
    let start = Instant::now();
    let d = ctx.create(&name, &dt.identifier, &rt.identifier).map_err(err)?;
    let udid = d.info().udid;
    let boot = match boot_once(&d, p) {
        Ok(t) => t,
        Err(e) => return Err(format!("building the golden {name} ({udid}) failed: {e}; {}", discard(ctx, &d))),
    };
    let created_unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let g = Golden {
        udid: udid.clone(),
        name,
        device_type: dt.identifier.clone(),
        runtime: rt.identifier.clone(),
        runtime_build: rt.build.clone(),
        xcode: xcode_label(),
        created_unix,
        set: set.clone(),
        profile: profile.map(str::to_owned),
    };
    // No clone of the old golden may be in flight while it is swapped out.
    let held_old = match &stale {
        Some((old, _)) => match reg::hold_exclusive(&state, &old.udid, lock_deadline(), &crate::progress::call_canceled) {
            Ok(f) => Some(f),
            Err(e) => {
                return Err(format!(
                    "built the golden {udid} but couldn't replace the old one: {e}; the old golden is kept; {}",
                    discard(ctx, &d)
                ));
            }
        },
        None => None,
    };
    if let Err(e) = reg::update(&state, |r| r.record(g.clone())) {
        return Err(format!("built the golden {udid} but recording it failed: {e}; the old golden is kept; {}", discard(ctx, &d)));
    }
    let replaced = stale.map(|(old, why)| {
        let mut r = json!({"udid": old.udid, "runtime_build": old.runtime_build, "why": why.reason().unwrap_or_else(|| "rebuild".into())});
        // The record is already the new golden's: a device that can't be deleted is only left over.
        if let Ok(od) = ctx.device(&old.udid)
            && let Err(e) = ctx.delete(&od)
        {
            r["delete_error"] = json!(format!("deleting the old golden's device {} failed ({e}); delete it by hand", old.udid));
        }
        r
    });
    drop(held_old);
    let mut out = json!({"golden": golden_json(&g, &Validity::Valid), "built": true, "build_s": round(start.elapsed().as_secs_f64()),
        "boot": boot});
    if let Some(r) = replaced {
        out["replaced"] = r;
    }
    Ok(out)
}

/// `boot_many`'s `count`: how many clones `clone_from` makes (1 to 100).
fn count(p: &Value) -> Result<usize, String> {
    match p.get("count") {
        None | Some(Value::Null) => Err("`clone_from` needs `count`: how many clones to make and boot".into()),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| "count must be a whole number from 1 to 100".into()),
    }
}

/// `boot_many {clone_from, count}`'s planned clones (#2733): `count` clones of a golden, named
/// and reserved before the boot and each made by the boot worker that boots it, just before its
/// boot ([`ClonePlan::make`]), so the first device boots after one clone, not after all of them.
/// The golden's naming lock and its (shared) clone lock are kept until every name has been tried,
/// then released; whatever is left of them goes when the plan does.
pub(crate) struct ClonePlan {
    golden_udid: String,
    golden_name: String,
    runtime_id: String,
    form_factor: Option<sim_core::form_factor::FormFactor>,
    slots: std::sync::Mutex<Slots>,
    locks: std::sync::Mutex<Option<(std::fs::File, std::fs::File)>>,
}

impl ClonePlan {
    fn slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The reserved names, in boot order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.slots().names().to_vec()
    }

    /// Whether `name` is one of this plan's clones.
    pub(crate) fn planned(&self, name: &str) -> bool {
        self.slots().planned(name)
    }

    /// The golden's form factor, which each clone has.
    pub(crate) fn form_factor(&self) -> Option<sim_core::form_factor::FormFactor> {
        self.form_factor
    }

    /// The golden's runtime, which each clone has.
    pub(crate) fn runtime_id(&self) -> &str {
        &self.runtime_id
    }

    /// Records `name`'s outcome, releasing the golden's locks once every name has been tried.
    fn record(&self, name: &str, outcome: Outcome) {
        if self.slots().record(name, outcome) {
            self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        }
    }

    /// Makes `name`'s clone in `ctx` (a boot worker's own connection): the device to boot, or why
    /// the clone failed.
    pub(crate) fn make(&self, ctx: &Context, name: &str) -> Result<Device, String> {
        let t = Instant::now();
        let made = ctx.device(&self.golden_udid).map_err(err).and_then(|g| super::clone_isolation::clone(ctx, &g, name)).map(|(d, _)| d);
        match made {
            Ok(d) => {
                self.record(name, Outcome::Made { udid: d.info().udid, clone_s: round(t.elapsed().as_secs_f64()) });
                Ok(d)
            }
            Err(e) => {
                let why = format!("cloning {} as {name} failed: {e}", self.golden_name);
                self.record(name, Outcome::Failed(why.clone()));
                Err(why)
            }
        }
    }

    /// `name` won't be cloned: its boot never started (canceled, or refused before its turn).
    pub(crate) fn skip(&self, name: &str) {
        self.record(name, Outcome::Skipped);
    }

    /// `cloned`: each clone made, `{device, name, clone_s}`, in boot order.
    pub(crate) fn cloned(&self) -> Vec<Value> {
        self.slots().made().into_iter().map(|(name, udid, clone_s)| json!({"device": udid, "name": name, "clone_s": clone_s})).collect()
    }
}

/// `boot_many {clone_from, count}`'s plan: `count` clones of the golden `clone_from` names, in
/// the call's set, named `<golden> clone <n>` with the lowest free `n`s, each made in its boot
/// slot. `None` when the call has no `clone_from`. The golden must be recorded, valid and shut
/// down, and the call must not also name `devices`.
pub(crate) fn clones_for_boot(s: &mut Session, p: &Value) -> Result<Option<std::sync::Arc<ClonePlan>>, String> {
    let Some(query) = str_param(p, "clone_from") else { return Ok(None) };
    if p.get("devices").is_some_and(|d| !d.is_null()) {
        return Err("give `devices` or `clone_from`, not both".into());
    }
    let n = count(p)?;
    let state = state()?;
    let r = reg::read(&state)?;
    let ctx = s.ctx()?;
    let (golden_dev, info) = ctx.resolve(query).map_err(err)?;
    let g = r
        .by_udid(&info.udid)
        .ok_or_else(|| format!("{} ({}) isn't a golden: make one with `golden_ensure {{device_type, runtime}}`", info.name, info.udid))?;
    let runtimes = ctx.runtimes().map_err(err)?;
    if let Some(why) = judge(ctx, &runtimes, g).reason() {
        return Err(format!("the golden {} can't be cloned: {why}", g.name));
    }
    if golden_dev.state() != DeviceState::Shutdown {
        return Err(format!("the golden {} must be shut down to clone it", g.name));
    }
    // Names are picked under the naming lock, which is kept until every clone has been made (or
    // tried): shared clone locks overlap, so two calls would otherwise both pick `clone 1`.
    let naming = reg::hold_names(&state, &g.udid, lock_deadline(), &crate::progress::call_canceled)?;
    let held = reg::hold_for_clone(&state, &g.udid)?;
    let taken: Vec<String> = ctx.devices().map_err(err)?.iter().map(|d| d.info().name).collect();
    let names = reg::clone_names(&g.name, n, taken.iter().map(String::as_str));
    Ok(Some(std::sync::Arc::new(ClonePlan {
        golden_udid: g.udid.clone(),
        golden_name: g.name.clone(),
        runtime_id: info.runtime_id,
        form_factor: info.form_factor,
        slots: std::sync::Mutex::new(Slots::new(names)),
        locks: std::sync::Mutex::new(Some((naming, held))),
    })))
}

/// Deletes the clones `plan` made, when the boot that was to use them failed as a whole.
pub(crate) fn discard_clones(s: &mut Session, plan: &ClonePlan) -> String {
    let made = plan.slots().made().into_iter().map(|(_, udid, _)| udid.to_owned()).collect::<Vec<_>>();
    let Ok(ctx) = s.ctx() else { return "the clones it made couldn't be reached to delete them".into() };
    let outcomes: Vec<String> = made.iter().filter_map(|udid| ctx.device(udid).ok()).map(|d| discard(ctx, &d)).collect();
    clones_discarded(&outcomes, made.len())
}

/// What [`discard_clones`] says, from each reachable clone's [`discard`] outcome: how many went,
/// and each one kept because its boot was still outstanding.
fn clones_discarded(outcomes: &[String], made: usize) -> String {
    let gone = outcomes.iter().filter(|o| *o == "the device was deleted").count();
    let mut said = format!("{gone} of the {made} clones it made were deleted");
    for kept in outcomes.iter().filter(|o| o.starts_with(KEPT)) {
        said.push_str("; ");
        said.push_str(kept);
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_whose_boot_call_is_still_outstanding_is_kept_not_deleted() {
        static W: Watchdog = Watchdog::new();
        assert_eq!(kept_mid_boot("C-1", &W), None, "nothing outstanding: deleted as before");
        // A boot of C-1 abandoned at its deadline, still blocked in the service.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let r = W.within("svc", &boot_watch::boot_call("C-1"), boot_watch::IfStuck::Refuse, Duration::from_millis(10), move || {
            blocked.recv().ok();
        });
        assert_eq!(r, Err(boot_watch::Overran::Deadline));
        let kept = kept_mid_boot("C-1", &W).expect("kept while its boot is outstanding");
        assert!(kept.starts_with(KEPT) && kept.contains("simee delete C-1") && kept.contains("still stuck"), "{kept}");
        assert_eq!(kept_mid_boot("C-2", &W), None, "only the clone whose boot is outstanding");
        let said = clones_discarded(&["the device was deleted".into(), kept], 2);
        assert!(said.starts_with("1 of the 2 clones it made were deleted; kept: C-1"), "{said}");
        // Once the service answers, the clone can go.
        release.send(()).expect("release");
        let end = Instant::now() + Duration::from_secs(5);
        while kept_mid_boot("C-1", &W).is_some() {
            assert!(Instant::now() < end, "the boot call never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn boot_many_with_an_unreadable_registry_names_the_file() {
        let dir = sim_core::scratch::Scratch::new("simee-golden-bm");
        std::fs::create_dir_all(&dir).expect("dir");
        let devices = [("A-1".to_owned(), "farm".to_owned())];
        assert!(refuse_goldens_in(Some(&dir), &devices).is_ok(), "no file: no goldens");
        assert!(refuse_goldens_in(None, &devices).is_ok());
        std::fs::write(reg::path(&dir), b"{torn").expect("write");
        let e = refuse_goldens_in(Some(&dir), &devices).expect_err("unreadable");
        assert!(e.contains(reg::FILE), "{e}");
        std::fs::write(reg::path(&dir), br#"{"schema_version": 9, "goldens": []}"#).expect("write");
        assert!(refuse_goldens_in(Some(&dir), &devices).expect_err("newer").contains(reg::FILE));
    }

    #[test]
    fn the_goldens_boot_takes_only_settle_timeout_and_profile_options() {
        let p = json!({"device_type": "iPhone 17", "runtime": "iOS 27.2", "timeout_s": 600, "settle_timeout_s": 900,
            "settle_cpu_pct": 20, "shaped": true, "env": {"A": "1"}, "settle": false});
        assert_eq!(boot_params(&p), json!({"settle": true, "timeout_s": 600, "settle_timeout_s": 900, "settle_cpu_pct": 20}));
        // The recipe (#2736): the one boot runs with the profile asked for.
        let slim = json!({"device_type": "iPhone 17", "runtime": "iOS 27.2", "profile": "slim", "shaped": true});
        assert_eq!(boot_params(&slim), json!({"settle": true, "profile": "slim"}));
        assert_eq!(recipe(&slim), Ok(Some("slim")));
        assert_eq!(recipe(&json!({"profile": null})), Ok(None));
        assert_eq!(recipe(&json!({"profile": "tiny"})), Err("unknown profile `tiny` (slim, automobile)".into()));
        let text = options_text(&slim).expect("options");
        assert!(text.contains("name: \"slim\""), "{text}");
    }

    #[test]
    fn count_is_bounded() {
        assert!(count(&json!({})).expect_err("no count").contains("needs `count`"));
        assert_eq!(count(&json!({"count": 8})), Ok(8));
        for bad in [json!(0), json!(101), json!("4"), json!(-1)] {
            assert!(count(&json!({"count": bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_runtime_is_found_by_identifier_before_name() {
        let rt = |id: &str, name: &str, build: &str, available: bool| RuntimeInfo {
            identifier: id.into(),
            name: name.into(),
            version: "27.2".into(),
            build: build.into(),
            available,
            platform: sim_core::platform::Platform::Ios,
            availability_error: None,
            availability_fix: None,
            supported_device_types: Vec::new(),
        };
        let list = [rt("beta.iOS-27-2", "iOS 27.2", "24B1", true), rt("com.apple.iOS-27-2", "iOS 27.2", "24B8117", true)];
        assert_eq!(runtime(&list, "COM.APPLE.iOS-27-2").map(|r| r.build.as_str()), Ok("24B8117"));
        assert_eq!(runtime(&list, "iOS 27.2").map(|r| r.build.as_str()), Ok("24B1"), "the first by name");
        assert!(runtime(&[rt("x", "iOS 26.0", "1", false)], "x").is_err(), "an unusable runtime isn't one");
    }
}
