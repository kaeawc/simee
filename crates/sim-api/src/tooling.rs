//! `tooling_inventory` (#859, design in docs/research/tooling-updates.md): what the Android tools
//! simee depends on take on this host, what references them and whether a running device uses
//! them. It changes nothing; later `tooling_*` methods (check, stage, apply, cleanup) build on it.
//!
//! Scanned: the SDK's system images, simee's renderer revisions (`<sdk>/simee/renderer/`), the
//! SDK's own `emulator` package (listed, with whether emu loads its `lib64`, but never managed:
//! sdkmanager owns it), `platform-tools`, `<sdk>/.downloads`, and in every known AVD home (the
//! current one and those in the [`registry`]) its AVDs, `.avd` directories no `.ini` points at
//! (orphans), and goldens. Sizes are allocated bytes (`st_blocks`), not file lengths: a sparse
//! image counts what it takes. They are not de-duplicated across APFS clones: a golden and the AVDs
//! cloned from it (`clone_file`) share extents, and each is counted in full, so `bytes` and `totals`
//! overstate what deleting them frees (the apparent sizes of what each item holds).
//!
//! A golden's `in_use` is its build lock only. Nothing marks a clone from it in progress: `apply`
//! holds the target AVD's `simee/instance.lock` (so that AVD reads as in use), not the golden's.

//! A stock `pid_<pid>.ini` counts only while its PID is a qemu for its AVD (`-avd <name>`): a crash
//! leaves the file behind and the PID may be another program's (#985). A stock emulator 36.x
//! writes no `pid_<pid>.ini` (37.x writes one only while its gRPC service
//! runs, #927), so one running from a home no scan covers is
//! invisible here: an image only it uses would read `idle`. When a process named `qemu-system-*` or
//! `emulator` runs (other than one that advertised itself in a `pid_<pid>.ini`, as simee's own emu
//! and stock 37.x with gRPC do), or the host's processes can't be listed, every image that would read `idle` reads `in_use: null` with a note instead.
//! That is a hint, not a proof: **any cleanup built on this inventory (#859's `cleanup`) must
//! re-check for running emulators itself, right before it deletes, and refuse on any it can't
//! account for.** It must never act on an `in_use: false` taken earlier.

pub mod apple;
pub mod apple_change;
pub mod change;
pub mod check;
pub mod cleanup;
pub mod cleanup_ios;
pub mod install;
pub mod policy;
pub mod registry;
pub mod setup;
pub mod xcode;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use emu_avd::{Env, Running};
use serde::Serialize;
use serde_json::{Value, json};

use crate::params::{opt_bool, str_param};

pub const METHODS: &[&str] = &[
    "tooling_inventory",
    "tooling_check",
    "tooling_policy",
    "tooling_pin",
    "tooling_install",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    "tooling_cleanup",
    "tooling_setup_plan",
    "tooling_setup",
    "tooling_xcode",
];

/// The Android item kinds `tooling_inventory` reports, in its order; `kind` takes one of these or
/// of Apple's (`sim_apple_tooling::apple_tooling::KINDS`).
pub const KINDS: &[&str] =
    &["system_image", "renderer", "ffmpeg", "sdk_emulator", "platform_tools", "downloads", "avd", "orphan_avd_dir", "golden"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub fn call(s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "tooling_inventory" => {
            let (kind, sizes, platform) = options(p)?;
            host_inventory(s, kind, sizes.into(), platform)
        }
        "tooling_check" => {
            let opts = check::options(p)?;
            if opts.platform == Some("ios") {
                return apple::check(opts.offline);
            }
            let (scan, _) = scan_now(s, Sizes::None);
            let items = inventory(&scan, None)?;
            let mut out = check::run(scan.sdk_root.as_deref(), &items, &opts, crate::state_dir().as_deref())?;
            if opts.platform.is_none() && cfg!(target_os = "macos") {
                out["apple"] = apple::check(opts.offline).unwrap_or_else(|e| json!({"error": e}));
            }
            Ok(out)
        }
        "tooling_policy" => {
            let args = policy::parse_set(p)?;
            let dir = state_dir()?;
            policy::policy(&dir, &installed_now(s), &args)
        }
        "tooling_pin" => {
            let (item, unpin) = pin_options(p)?;
            let dir = state_dir()?;
            policy::pin(&dir, &installed_now(s), item, unpin)
        }
        "tooling_install" => {
            let o = install::options(p)?;
            let env = s.android.backend().env.clone();
            let state = state_dir()?;
            // The first install creates the SDK root when it writes: there may be none yet.
            let mut sdk = emu_sdk::Sdk::at(env.sdk_or_default());
            sdk.quiet = true;
            sdk.history = state.join(registry::DIR).join("history.jsonl");
            sdk.hooks = emu_sdk::Hooks { canceled: Some(std::sync::Arc::new(crate::progress::call_canceled)), progress: None };
            let view = install::InstallView {
                sdk: &sdk,
                state: &state,
                free: &change::free_bytes,
                minute: change::local_minute(),
                have: &|item, o| install::host_have(&sdk, item, o),
                resolve: &|item, o| install::host_resolve(&sdk, item, o),
                terms: &|d| install::host_terms(&sdk, d),
                env_accepts: emu_sdk::license::env_accepts(),
            };
            install::run(&view, &o)
        }
        "tooling_stage" if apple_change::is_ios(p) => {
            let o = apple_change::stage_options(p)?;
            apple_change::stage(&apple_view(&state_dir()?), &o)
        }
        "tooling_apply" if apple_change::is_ios(p) => {
            let o = apple_change::apply_options(p)?;
            apple_change::apply(&apple_view(&state_dir()?), &o)
        }
        "tooling_stage" => {
            let o = change::stage_options(p)?;
            let (view, sdk, inv) = changing(s)?;
            let Some(sdk) = sdk else { return Ok(no_sdk("tooling_stage")) };
            let gathered = sdk.repository_manifests();
            let candidates = check::compare_all(&gathered, &inv, o.channel);
            change::stage(&view.with(&sdk), &o, &candidates)
        }
        "tooling_apply" => {
            let o = change::apply_options(p)?;
            let (view, sdk, inv) = changing(s)?;
            let Some(sdk) = sdk else { return Ok(no_sdk("tooling_apply")) };
            // The renderer has no staged form: its newest revision comes from the manifests.
            let renderer = o.items.as_ref().is_some_and(|i| i.iter().any(|i| i == policy::RENDERER_ID)).then(|| {
                let gathered = sdk.repository_manifests();
                check::compare_all(&gathered, &inv, "stable").into_iter().find(|(p, _)| p.id == policy::RENDERER_ID)
            });
            change::apply(&view.with(&sdk), &o, renderer.flatten().as_ref())
        }
        "tooling_rollback" => {
            let o = change::rollback_options(p)?;
            let (view, sdk, _) = changing(s)?;
            let Some(sdk) = sdk else { return Ok(no_sdk("tooling_rollback")) };
            change::rollback(&view.with(&sdk), &o)
        }
        "tooling_cleanup" => {
            let o = cleanup::options(p)?;
            if o.ios {
                return cleanup_ios::cleanup(
                    &cleanup_ios::AppleView {
                        state: &state_dir()?,
                        inventory: Box::new(|sizes| apple::inventory(None, sizes.into())),
                        delete_runtime: &apple::delete_runtime,
                        minute: change::local_minute(),
                        now: std::time::SystemTime::now(),
                    },
                    &o,
                );
            }
            let (view, sdk, _) = changing(s)?;
            let Some(sdk) = sdk else { return Ok(no_sdk("tooling_cleanup")) };
            let env = view.env.clone();
            cleanup::cleanup(
                &cleanup::CleanView {
                    host: view.with(&sdk),
                    sized: Box::new(move || inventory(&scan_for(&env, Sizes::All).0, None).unwrap_or_else(|_| json!({"items": []}))),
                    running_dir: emu_avd::running_dir(),
                    args: &emu_avd::process_args,
                    now: std::time::SystemTime::now(),
                },
                &o,
            )
        }
        "tooling_setup_plan" | "tooling_setup" => {
            let o = setup::options(p)?;
            let state = state_dir()?;
            let v = setup::SetupView { state: &state, probe: &apple::setup_probe, exec: &apple::setup_exec };
            // Setup installs and selects Xcodes: look at the host again before and after.
            sim_apple_tooling::xcode_host::invalidate();
            let out = if method == "tooling_setup" { setup::run(&v, &o) } else { setup::plan(&v, &o) };
            sim_apple_tooling::xcode_host::invalidate();
            out
        }
        "tooling_xcode" => {
            let (developer_dir, unpin) = xcode::options(p)?;
            sim_apple_tooling::xcode_host::invalidate();
            let out = xcode::xcode(&state_dir()?, developer_dir, unpin);
            sim_apple_tooling::xcode_host::invalidate();
            out
        }
        _ => Err(format!("unknown tooling method {method}")),
    }
}

/// What a `tooling_stage` or `tooling_apply` with `platform: ios` reads and runs on this host.
fn apple_view(state: &Path) -> apple_change::AppleChangeView<'_> {
    apple_change::AppleChangeView {
        state,
        inventory: Box::new(|sized| {
            apple::inventory(Some("sim_runtime"), if sized { Sizes::Kinds(&["sim_runtime"]) } else { Sizes::None })
        }),
        run: &apple::change_exec,
        free: &change::free_bytes,
        store: Path::new(apple_change::RUNTIME_STORE),
        minute: change::local_minute(),
        poll: std::time::Duration::from_secs(2),
        arm64: cfg!(target_arch = "aarch64"),
    }
}

/// What a `tooling_stage`, `tooling_apply` or `tooling_rollback` call reads from this host.
struct Changing {
    env: Env,
    state: PathBuf,
}

impl Changing {
    fn with<'a>(&'a self, sdk: &'a emu_sdk::Sdk) -> change::HostView<'a> {
        change::HostView {
            sdk,
            avd_home: &self.env.avd_home,
            state: &self.state,
            terms: |sdk, d| sdk.terms_of(d),
            env_accepts: emu_sdk::license::env_accepts(),
            // Fresh each time: the processes are listed again, so a device that started or stopped
            // since the last look is seen.
            inventory: Box::new(|| inventory(&scan_for(&self.env, Sizes::None).0, None).unwrap_or_else(|_| json!({"items": []}))),
            free: &change::free_bytes,
            minute: change::local_minute(),
            poll: std::time::Duration::from_secs(2),
        }
    }
}

/// `tooling_inventory`'s answer, measuring what `sizes` says: also what `storage` reads (#1546).
/// The Apple half (simctl calls, Xcode walks) runs on a thread of its own beside the Android scan.
pub(crate) fn host_inventory(
    s: &mut crate::methods::Session,
    kind: Option<&str>,
    sizes: Sizes,
    platform: Option<&str>,
) -> Result<Value, String> {
    let apple_kind = kind.is_some_and(|k| sim_apple_tooling::apple_tooling::KINDS.contains(&k));
    if platform == Some("ios") {
        return ios_inventory(kind, sizes);
    }
    // Off macOS, an Apple `kind` says why it is empty; with no `kind` the Android half stands alone.
    let with_apple = platform.is_none() && (apple_kind || kind.is_none() && cfg!(target_os = "macos"));
    let env = s.android.backend().env.clone();
    #[cfg(test)]
    let fake_processes = s.fake_processes.clone();
    let (android, apple) = std::thread::scope(|scope| {
        let apple = with_apple.then(|| scope.spawn(|| apple::inventory(kind, sizes)));
        let (scan, reg_note) = scan_for(&env, sizes);
        #[cfg(test)]
        let scan = Scan { processes: fake_processes.unwrap_or(scan.processes), ..scan };
        let android = inventory(&scan, kind).map(|mut out| {
            if let Some(n) = reg_note {
                out["registry_note"] = json!(n);
            }
            out
        });
        (android, apple.map(|h| h.join().unwrap_or_else(|_| Err("the Apple inventory failed (a panic)".to_owned()))))
    });
    let mut out = android?;
    if let Some(a) = apple {
        out["apple"] = a.unwrap_or_else(|e| json!({"error": e}));
    }
    Ok(out)
}

/// The host's view, the SDK handle (`None` when there is no SDK) and the inventory now.
fn changing(s: &mut crate::methods::Session) -> Result<(Changing, Option<emu_sdk::Sdk>, Value), String> {
    let view = Changing { env: s.android.backend().env.clone(), state: state_dir()? };
    let scan = scan_for(&view.env, Sizes::None).0;
    let inv = inventory(&scan, None)?;
    let sdk = match scan.sdk_root.filter(|r| r.is_dir()) {
        Some(root) => {
            let mut sdk = emu_sdk::Sdk::new(root).map_err(|e| e.to_string())?;
            sdk.quiet = true;
            sdk.history = view.state.join(registry::DIR).join("history.jsonl");
            sdk.hooks = emu_sdk::Hooks { canceled: Some(std::sync::Arc::new(crate::progress::call_canceled)), progress: None };
            Some(sdk)
        }
        None => None,
    };
    Ok((view, sdk, inv))
}

fn no_sdk(method: &str) -> Value {
    json!({
        "platform": "android", "method": method, "done": 0, "needs_confirmation": false, "results": [],
        "note": "no Android SDK found (ANDROID_HOME / ANDROID_SDK_ROOT, or the default location): nothing to change",
    })
}

/// How many updates the last `tooling_check` found, as one line for a CLI hint; `None` when none,
/// or no check ran.
pub fn update_hint() -> Option<String> {
    check::hint(&crate::state_dir()?)
}

/// The tooling policy's answer to downloading `id` at `revision` outside the API (`simee
/// desktop`'s fetch, #2082): a pin or `never` refuses, and `auto` goes ahead only with a lock
/// naming that exact revision, as for `tooling_stage`. No state directory asks; a policy or lock
/// file that doesn't read asks with why as the note, so a broken file meant to say `never` warns
/// rather than quietly allowing.
pub fn download_decision(id: &str, revision: &str) -> sim_core::tooling_policy::Decision {
    match state_dir() {
        Ok(state) => download_decision_in(&state, id, revision),
        Err(_) => sim_core::tooling_policy::Decision::Ask(None),
    }
}

fn download_decision_in(state: &Path, id: &str, revision: &str) -> sim_core::tooling_policy::Decision {
    use sim_core::tooling_policy::{Action, Class, Decision};
    let rules = change::Rules::read(state);
    match rules.decide(None, &Action { class: Class::Download, id, revision: Some(revision), in_use: None, unreferenced: false }) {
        Decision::Ask(note) => Decision::Ask(match (rules.problem, note) {
            (Some(p), Some(n)) => Some(format!("{p}; {n}")),
            (p, n) => p.or(n),
        }),
        d => d,
    }
}

/// The state directory the policy and pins live in.
fn state_dir() -> Result<PathBuf, String> {
    crate::state_dir()
        .ok_or_else(|| "no state directory for the tooling policy: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

/// What `tooling_inventory` scans on this host now, and what to say about the registry.
fn scan_now(s: &mut crate::methods::Session, sizes: Sizes) -> (Scan, Option<String>) {
    let env = s.android.backend().env.clone();
    scan_for(&env, sizes)
}

/// [`scan_now`] for an environment already read from the session: the processes are listed again
/// on every call.
fn scan_for(env: &Env, sizes: Sizes) -> (Scan, Option<String>) {
    let state = crate::state_dir();
    let (reg, reg_err) = match &state {
        Some(dir) => match registry::read(dir) {
            Ok(r) => (r, None),
            Err(e) => (registry::Registry::default(), Some(e)),
        },
        None => Default::default(),
    };
    let kept = state.as_deref().map(registry::quarantined).unwrap_or_default();
    let scan = Scan {
        sdk_root: env.sdk_root.clone(),
        homes: known_homes(&env.avd_home, reg),
        running_dir: emu_avd::running_dir(),
        sizes,
        processes: host_processes(),
        args: emu_avd::process_args,
        exe: process_exe,
        ffmpeg: sim_core::ffmpeg::status(),
    };
    (scan, registry_note(reg_err, &kept))
}

/// The packages simee manages that are installed, as `(id, revision)` (no size walk).
fn installed_now(s: &mut crate::methods::Session) -> policy::Installed {
    let (scan, _) = scan_now(s, Sizes::None);
    inventory(&scan, None).map(|v| policy::installed_from(&v)).unwrap_or_default()
}

/// Whether a `tooling_policy` call changes anything (reading it changes nothing).
pub fn policy_sets(p: &Value) -> bool {
    policy::parse_set(p).map_or(true, |a| !a.is_empty())
}

/// Whether a `tooling_policy` call may loosen the policy, so a person must agree to it: anything
/// but pure tightening. Only a class set to `never` and a cleared window tighten for certain;
/// `ask` may lift a `never`, `auto` skips the prompt, and a window, a lock file or a snapshot of
/// one is what lets `auto` run. A value that doesn't parse counts (the call fails anyway).
pub fn policy_loosens(p: &Value) -> bool {
    let set = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
    let classes = ["download", "apply", "delete"].iter().any(|k| set(k) && str_param(p, k) != Some("never"));
    let window = set("window") && !matches!(str_param(p, "window"), Some("" | "none"));
    classes || window || set("lock") || p.get("snapshot_lock").is_some_and(|v| v != &Value::Bool(false) && !v.is_null())
}

/// Whether a `tooling_pin` call loosens: an unpin lets updates and cleanup reach the package.
pub fn pin_loosens(p: &Value) -> bool {
    p.get("unpin").is_some_and(|v| v != &Value::Bool(false) && !v.is_null())
}

/// Whether a `tooling_pin` call changes anything: it names an `item`.
pub fn pin_sets(p: &Value) -> bool {
    str_param(p, "item").is_some()
}

/// Whether a `tooling_xcode` call changes anything: it names a `developer_dir` or unpins.
pub fn xcode_sets(p: &Value) -> bool {
    xcode::options(p).map_or(true, |(dir, unpin)| dir.is_some() || unpin)
}

/// `tooling_pin`'s `item` and `unpin`.
pub(crate) fn pin_options(p: &Value) -> Result<(Option<&str>, bool), String> {
    let unpin = opt_bool(p, "unpin")?.unwrap_or(false);
    let item = str_param(p, "item");
    if unpin && item.is_none() {
        return Err("`unpin` needs the `item` to unpin".into());
    }
    Ok((item, unpin))
}

/// What to tell about the registry: it doesn't read now, and/or earlier ones were set aside
/// (their homes aren't scanned until merged back into `registry.json`).
fn registry_note(err: Option<String>, kept: &[PathBuf]) -> Option<String> {
    let mut parts: Vec<String> = err.into_iter().collect();
    if !kept.is_empty() {
        let names: Vec<String> = kept.iter().map(|p| p.display().to_string()).collect();
        parts.push(format!(
            "kept-aside registries hold homes that aren't scanned; merge their entries back into registry.json: {}",
            names.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// `tooling_inventory`'s `kind` (checked against [`KINDS`] and Apple's), `sizes` (default true)
/// and `platform`.
pub(crate) fn options(p: &Value) -> Result<(Option<&str>, bool, Option<&'static str>), String> {
    let platform = platform_param(p)?;
    let kind = kind_param(p)?;
    let apple = kind.is_some_and(|k| sim_apple_tooling::apple_tooling::KINDS.contains(&k));
    match (platform, kind) {
        // ffmpeg is the host's: it transcodes iOS recordings too.
        (Some("ios"), Some(k)) if !apple && k != "ffmpeg" => return Err(format!("kind '{k}' is Android's, not iOS's")),
        (Some("android"), Some(k)) if apple => return Err(format!("kind '{k}' is Apple's, not Android's")),
        _ => {}
    }
    Ok((kind, opt_bool(p, "sizes")?.unwrap_or(true), platform))
}

/// The iOS inventory: Apple's, plus the host's ffmpeg (which transcodes iOS recordings too).
/// `kind: ffmpeg` is that item alone, so it answers off macOS as well.
fn ios_inventory(kind: Option<&str>, sizes: Sizes) -> Result<Value, String> {
    let ffmpeg = ffmpeg(&sim_core::ffmpeg::status());
    let mut out = if kind == Some("ffmpeg") { json!({"platform": "ios", "items": []}) } else { apple::inventory(kind, sizes)? };
    if let (Some(item), Some(items)) = (ffmpeg, out["items"].as_array_mut()) {
        items.push(json!(item));
    }
    Ok(out)
}

/// `platform`: `android` or `ios` (`None`: both, Apple's only on macOS).
pub(crate) fn platform_param(p: &Value) -> Result<Option<&'static str>, String> {
    match str_param(p, "platform") {
        None => Ok(None),
        Some("android") => Ok(Some("android")),
        Some("ios") => Ok(Some("ios")),
        Some(other) => Err(format!("unknown platform '{other}': android or ios")),
    }
}

fn kind_param(p: &Value) -> Result<Option<&str>, String> {
    let apple = sim_apple_tooling::apple_tooling::KINDS;
    match str_param(p, "kind") {
        Some(k) if !KINDS.contains(&k) && !apple.contains(&k) => {
            Err(format!("unknown kind '{k}': one of {}, {}", KINDS.join(", "), apple.join(", ")))
        }
        k => Ok(k),
    }
}

/// An AVD home to scan and why it is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    pub path: PathBuf,
    /// `env` (this process's `ANDROID_AVD_HOME` or default), `registry`, or both.
    pub sources: Vec<&'static str>,
}

/// The current home first, then the registry's others, each once.
pub fn known_homes(current: &Path, reg: registry::Registry) -> Vec<Home> {
    let current = std::path::absolute(current).unwrap_or_else(|_| current.to_path_buf());
    let mut homes = vec![Home { path: current.clone(), sources: vec!["env"] }];
    for e in reg.avd_homes {
        if e.path == current {
            homes[0].sources.push("registry");
        } else {
            homes.push(Home { path: e.path, sources: vec!["registry"] });
        }
    }
    homes
}

/// What [`inventory`] reads.
#[derive(Clone, Debug)]
pub struct Scan {
    pub sdk_root: Option<PathBuf>,
    pub homes: Vec<Home>,
    /// Where running emulators advertise themselves (`emu_avd::running_dir`).
    pub running_dir: Option<PathBuf>,
    /// Which items to total the allocated bytes of (a walk of every file under them).
    pub sizes: Sizes,
    /// The host's processes (see [`host_processes`]), `None` when they can't be listed. A stock
    /// emulator among them, or not knowing, makes an image nothing else claims read `in_use: null`,
    /// not `false`.
    pub processes: Option<Vec<(i32, String)>>,
    /// A process's command line (`emu_avd::process_args`), `None` once it has gone: a stock
    /// advertisement counts only while its PID is a qemu for its AVD (#985).
    pub args: fn(i32) -> Option<String>,
    /// A process's executable path ([`process_exe`]), `None` once it has gone or the host can't say.
    pub exe: fn(i32) -> Option<String>,
    /// The host's ffmpeg, which recordings are transcoded with ([`sim_core::ffmpeg::status`]).
    pub ffmpeg: sim_core::ffmpeg::Status,
}

/// The path of the executable process `pid` runs: `proc_pidpath` on macOS, `/proc/<pid>/exe` on
/// Linux; `None` elsewhere, when it has gone, or when the host won't say (another user's process).
pub fn process_exe(pid: i32) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        sim_coresim::procs::path(pid)
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// `path` with its symlinks resolved, itself when that fails.
fn real_path(path: &str) -> String {
    std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_owned())
}

/// Whether `comm` (a process name or path) is a stock emulator: `qemu-system-*` or `emulator*`.
fn is_stock_emulator(comm: &str) -> bool {
    let name = comm.trim().rsplit(['/', '\\']).next().unwrap_or("");
    name.starts_with("qemu-system-") || name == "emulator" || name == "emulator.exe"
}

/// The `(pid, comm)` lines of a `ps -axo pid=,comm=` listing. `None` when no line parses, so output
/// this can't read (a BusyBox `ps`, an error message) is "can't tell", not "nothing runs": the
/// listing always holds `ps` itself.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_processes(listing: &str) -> Option<Vec<(i32, String)>> {
    let rows: Vec<(i32, String)> = listing
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, comm) = l.split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, comm.trim().to_owned()))
        })
        .collect();
    (!rows.is_empty()).then_some(rows)
}

/// Whether a stock emulator runs among `processes`: a `qemu-system-*` or `emulator` process whose
/// pid has no advertisement in `known` (simee's own emu, run through `scripts/sdk-shim.sh`, is
/// named `emulator` too, and writes a `pid_<pid>.ini`). `None` when the processes are unknown.
fn stock_emulator_among(processes: Option<&[(i32, String)]>, known: &[Running]) -> Option<bool> {
    let processes = processes?;
    Some(processes.iter().any(|(pid, comm)| is_stock_emulator(comm) && !known.iter().any(|r| r.pid == *pid)))
}

/// The host's processes by `ps`. `None` where there is no `ps` (Windows), it is missing or fails,
/// or its output can't be read: a probe that can't tell says so.
pub fn host_processes() -> Option<Vec<(i32, String)>> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("ps").args(["-axo", "pid=,comm="]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        parse_processes(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// One thing on disk.
#[derive(Clone, Debug, Default, Serialize)]
struct Item {
    kind: &'static str,
    /// The SDK package path (`system-images;android-36;google_apis;arm64-v8a`), the AVD's name, the
    /// golden's directory name; unique within its kind and home.
    id: String,
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used_unix: Option<u64>,
    /// `{kind, id, home?}` of each AVD or golden that names it.
    referenced_by: Vec<Value>,
    /// `null` when simee can't tell.
    in_use: Option<bool>,
    /// What uses it: adb serials of running emulators, or the lock file held.
    in_use_by: Vec<String>,
    /// `simee` or `sdkmanager` (a package), as far as its directory tells (`emu_sdk::local`).
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_by: Option<&'static str>,
    /// The channel simee installed a package from, when it recorded one (`tooling_check` follows it).
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    /// Whether later `tooling_*` methods may update or remove it (the SDK's `emulator` is listed
    /// only).
    managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// Kind-specific fields: an AVD's `home` and `image`, a renderer's `loaded`, a golden's
    /// `image_installed`, an orphan's `empty`.
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

/// An AVD as the inventory sees it.
struct AvdRow {
    item: Item,
    /// The image directory its config resolves to.
    sysdir: Option<PathBuf>,
}

/// A running emulator whose AVD is in no scanned home (a stock emulator under a custom
/// `ANDROID_AVD_HOME`, say): its image is still in use.
struct RunningAvd {
    name: String,
    serial: String,
    /// The directory holding the AVD's directory.
    home: Option<PathBuf>,
    sysdir: PathBuf,
}

/// The running emulators whose advertised directory is none of `known` (canonical), with the image
/// their `config.ini` names. One whose config can't be read is skipped: nothing says what it uses.
fn running_only_images(sdk: Option<&Path>, running: &[Running], known: &[PathBuf]) -> Vec<RunningAvd> {
    running
        .iter()
        .filter_map(|r| {
            let dir = r.avd_dir.as_deref()?;
            if known.contains(&canonical(dir)) {
                return None;
            }
            let home = dir.parent().map(Path::to_path_buf);
            let env = Env { sdk_root: sdk.map(Path::to_path_buf), avd_home: home.clone()? };
            let avd = env.load_in(&r.avd_name, dir.to_path_buf()).ok()?;
            Some(RunningAvd { name: r.avd_name.clone(), serial: r.serial(), home, sysdir: avd.sysdir })
        })
        .collect()
}

/// The inventory of `scan`, only items of `kind` when given.
pub fn inventory(scan: &Scan, kind: Option<&str>) -> Result<Value, String> {
    // A stock advertisement outlives a crashed emulator, and its PID may be another program's now:
    // only one whose PID is still a qemu for its AVD counts as running.
    let running: Vec<Running> = scan
        .running_dir
        .as_deref()
        .map(emu_avd::running_instances_in)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| emu_avd::advertised_live(r, &scan.args))
        .collect();
    let stock_emulators = stock_emulator_among(scan.processes.as_deref(), &running);
    let mut avds: Vec<AvdRow> = Vec::new();
    // Every AVD directory any known home's pointer resolves to, so a `.avd` that another home's
    // `.ini` points at isn't called an orphan.
    let mut all_dirs: Vec<PathBuf> = Vec::new();
    let mut goldens: Vec<(Item, PathBuf)> = Vec::new();
    let mut homes_out = Vec::new();
    for home in &scan.homes {
        homes_out.push(json!({"path": home.path, "sources": home.sources, "exists": home.path.is_dir()}));
        let env = Env { sdk_root: scan.sdk_root.clone(), avd_home: home.path.clone() };
        for name in env.list_avds() {
            let Ok(dir) = env.content_dir(&name) else { continue };
            all_dirs.push(canonical(&dir));
            avds.push(avd_row(&env, &name, &dir, scan.running_dir.as_deref(), &scan.args));
        }
        for g in env.goldens() {
            let mut item = Item {
                kind: "golden",
                id: g.key.name.clone(),
                path: g.dir.clone(),
                last_used_unix: Some(g.built_unix),
                revision: Some(g.key.revision.clone()).filter(|r| !r.is_empty()),
                managed: true,
                in_use: Some(false),
                ..Item::default()
            };
            let lock = env.golden_root().join(format!("{}.lock", g.key.name));
            if lock_held(&lock) {
                item.in_use = Some(true);
                item.in_use_by.push(lock.display().to_string());
            }
            let image = scan.sdk_root.as_deref().map(|r| r.join(&g.key.package)).unwrap_or_else(|| PathBuf::from(&g.key.package));
            item.extra.insert("home".into(), json!(home.path));
            item.extra.insert("image".into(), json!(package_id(Path::new(&g.key.package))));
            item.extra.insert("image_installed".into(), json!(is_image(&image)));
            goldens.push((item, image));
        }
    }

    let busy_check = |name: &str, dir: &Path| emu_avd::running_blocker_now_with(name, dir, scan.running_dir.as_deref(), &scan.args);
    let orphans: Vec<Item> = scan.homes.iter().flat_map(|h| orphan_dirs(&h.path, &all_dirs, &busy_check, stock_emulators)).collect();
    let running_avds = running_only_images(scan.sdk_root.as_deref(), &running, &all_dirs);

    let mut items: Vec<Item> = Vec::new();
    let renderer_lib64 = scan.sdk_root.as_deref().and_then(emu_sdk::renderer::find_lib64);
    if let Some(sdk) = scan.sdk_root.as_deref() {
        items.extend(system_images(sdk, &avds, &running_avds, &goldens, stock_emulators));
        items.extend(renderers(sdk, renderer_lib64.as_deref(), &running));
        items.extend(sdk_emulator(sdk, &running));
        items.extend(platform_tools(sdk, scan));
        items.extend(downloads(sdk));
    }
    items.extend(ffmpeg(&scan.ffmpeg));
    items.extend(avds.into_iter().map(|a| a.item));
    items.extend(orphans);
    items.extend(goldens.into_iter().map(|(g, _)| g));
    items.retain(|i| kind.is_none_or(|k| i.kind == k));
    // Every item but ffmpeg (a program, not a directory) is its path's allocated bytes, measured
    // all at once by the sizer once the list is known.
    let sized: Vec<usize> = (0..items.len()).filter(|&i| items[i].kind != "ffmpeg" && scan.sizes.of(items[i].kind)).collect();
    let paths: Vec<PathBuf> = sized.iter().map(|&i| items[i].path.clone()).collect();
    for (i, bytes) in sized.into_iter().zip(measure(&paths)?) {
        items[i].bytes = Some(bytes);
    }

    let mut totals: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for i in &items {
        let t = totals.entry(i.kind).or_default();
        t.0 += 1;
        t.1 += i.bytes.unwrap_or(0);
    }
    let by_kind: serde_json::Map<String, Value> = totals
        .iter()
        .map(|(k, (count, bytes))| {
            (k.to_string(), if scan.sizes.of(k) { json!({"count": count, "bytes": bytes}) } else { json!({"count": count}) })
        })
        .collect();
    let running_out: Vec<Value> =
        running.iter().map(|r| json!({"serial": r.serial(), "avd": r.avd_name, "pid": r.pid, "emulator": r.emulator()})).collect();
    let mut out = json!({
        "platform": "android",
        "sdk_root": scan.sdk_root,
        "renderer_lib64": renderer_lib64,
        "renderer_override_error": scan.sdk_root.as_deref().and_then(|sdk| renderer_override_error(sdk, emu_sdk::renderer::override_source())),
        "avd_homes": homes_out,
        "running": running_out,
        "items": items,
        "totals": by_kind,
        "stock_emulators_running": stock_emulators,
    });
    if scan.sizes.any() {
        out["bytes"] = json!(items.iter().filter_map(|i| i.bytes).sum::<u64>());
    }
    if scan.sdk_root.is_none() {
        out["note"] = json!("no Android SDK found (ANDROID_HOME / ANDROID_SDK_ROOT, or the default location): only AVD homes were scanned");
    }
    Ok(out)
}

fn avd_row(env: &Env, name: &str, dir: &Path, running_dir: Option<&Path>, args: &dyn Fn(i32) -> Option<String>) -> AvdRow {
    let mut item = Item {
        kind: "avd",
        id: name.to_owned(),
        path: dir.to_path_buf(),
        last_used_unix: last_used(dir),
        managed: false,
        ..Item::default()
    };
    item.note = Some("the user's own device: `delete` removes it; tooling never does without a per-device confirmation".into());
    item.extra.insert("home".into(), json!(env.avd_home));
    let busy = emu_avd::running_blocker_now_with(name, dir, running_dir, args);
    item.in_use = Some(busy.is_some());
    match busy {
        Some(emu_avd::Busy::Advertised(r)) => item.in_use_by.push(r.serial()),
        Some(emu_avd::Busy::Locked(lock)) => item.in_use_by.push(lock.display().to_string()),
        None => {}
    }
    let sysdir = match env.load_in(name, dir.to_path_buf()) {
        Ok(avd) => {
            item.extra.insert("image".into(), json!(image_id(env.sdk_root.as_deref(), &avd.sysdir)));
            // Resolved the way it boots, so an image outside the scanned SDK counts.
            item.extra.insert("image_installed".into(), json!(true));
            Some(avd.sysdir)
        }
        Err(e) => {
            item.extra.insert("image".into(), Value::Null);
            item.extra.insert("image_installed".into(), json!(image_missing(env.sdk_root.as_deref(), dir, &e).then_some(false)));
            item.note = Some(format!("its system image isn't installed: {e}"));
            None
        }
    };
    AvdRow { item, sysdir }
}

/// Whether an AVD whose load failed with `e` certainly has no system image: its config names
/// `image.sysdir.N` paths that are all resolvable and absent. A config that can't be read, names
/// none, needs an SDK root that wasn't found, or puts one on a volume that isn't there (an
/// unmounted disk) can't say: `storage` then never calls the AVD orphaned.
fn image_missing(sdk: Option<&Path>, dir: &Path, e: &emu_avd::Error) -> bool {
    if !matches!(e, emu_avd::Error::MissingImage(_)) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(dir.join("config.ini")) else { return false };
    let config = emu_avd::parse_ini(&text);
    let sysdirs: Vec<&String> = (1..=3).filter_map(|i| config.get(&format!("image.sysdir.{i}"))).collect();
    let sdk = sdk.filter(|r| r.is_dir());
    // Absent for certain: a path in an SDK that is there, or one whose parent directory is.
    let certain = |rel: &String| {
        let p = Path::new(rel.as_str());
        match sdk {
            Some(_) if p.is_relative() => true,
            Some(root) if p.starts_with(root) => true,
            _ if p.is_relative() => false,
            _ => p.parent().is_some_and(Path::is_dir),
        }
    };
    !sysdirs.is_empty() && sysdirs.into_iter().all(certain)
}

/// `.avd` directories in `home` that no AVD's pointer resolves to (`dirs`, canonical): left
/// behind by deletes, invisible to `devices`.
fn orphan_dirs(
    home: &Path,
    dirs: &[PathBuf],
    busy: &dyn Fn(&str, &Path) -> Option<emu_avd::Busy>,
    stock_emulators: Option<bool>,
) -> Vec<Item> {
    let mut out: Vec<Item> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".avd") && e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !dirs.contains(&canonical(&e.path())))
        .map(|e| {
            let path = e.path();
            let empty = std::fs::read_dir(&path).map(|mut d| d.next().is_none()).unwrap_or(false);
            let mut item = Item {
                kind: "orphan_avd_dir",
                id: e.file_name().to_string_lossy().into_owned(),
                last_used_unix: mtime(&path),
                in_use: Some(false),
                managed: true,
                note: Some("no <name>.ini points here, so no tool lists it".into()),
                path,
                ..Item::default()
            };
            // An emulator can run a directory whose pointer is gone (it read the config at boot): an
            // advertisement or a held lock says so, and a stock emulator 36.x leaves neither.
            let stem = item.id.strip_suffix(".avd").unwrap_or(&item.id).to_owned();
            match busy(&stem, &item.path) {
                Some(emu_avd::Busy::Advertised(r)) => {
                    item.in_use = Some(true);
                    item.in_use_by.push(r.serial());
                }
                Some(emu_avd::Busy::Locked(lock)) => {
                    item.in_use = Some(true);
                    item.in_use_by.push(lock.display().to_string());
                }
                None if stock_emulators != Some(false) => {
                    item.in_use = None;
                    item.note = Some(if stock_emulators.is_some() {
                        "no <name>.ini points here, and a stock emulator is running that may use it without advertising it".into()
                    } else {
                        "no <name>.ini points here, and the host's processes can't be listed, so a running emulator can't be ruled out"
                            .into()
                    });
                }
                None => {}
            }
            item.extra.insert("home".into(), json!(home));
            item.extra.insert("empty".into(), json!(empty));
            item
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// `<sdk>/system-images/<api>/<tag>/<abi>` holding a kernel or a system image, as `runtimes`
/// lists them, each with the AVDs and goldens that name it.
fn system_images(
    sdk: &Path,
    avds: &[AvdRow],
    running_avds: &[RunningAvd],
    goldens: &[(Item, PathBuf)],
    stock_emulators: Option<bool>,
) -> Vec<Item> {
    let mut dirs = Vec::new();
    for api in subdirs(&sdk.join("system-images")) {
        for tag in subdirs(&api) {
            dirs.extend(subdirs(&tag).into_iter().filter(|d| is_image(d)));
        }
    }
    dirs.sort();
    dirs.into_iter()
        .map(|dir| {
            let local = emu_sdk::local::package(&dir);
            let real = canonical(&dir);
            let mut item = Item {
                kind: "system_image",
                id: image_id(Some(sdk), &dir),
                revision: local.as_ref().and_then(|l| l.revision).map(|r| r.to_string()),
                installed_by: local.as_ref().map(|l| l.installed_by.as_str()),
                channel: local.and_then(|l| l.channel),
                in_use: Some(false),
                managed: true,
                path: dir,
                ..Item::default()
            };
            for a in avds.iter().filter(|a| a.sysdir.as_deref().is_some_and(|s| canonical(s) == real)) {
                item.referenced_by.push(json!({"kind": "avd", "id": a.item.id, "home": a.item.extra.get("home")}));
                item.last_used_unix = item.last_used_unix.max(a.item.last_used_unix);
                if a.item.in_use == Some(true) {
                    item.in_use = Some(true);
                    item.in_use_by.extend(a.item.in_use_by.iter().cloned());
                }
            }
            for r in running_avds.iter().filter(|r| canonical(&r.sysdir) == real) {
                item.referenced_by.push(json!({"kind": "running_avd", "id": r.name, "home": r.home}));
                item.in_use = Some(true);
                item.in_use_by.push(r.serial.clone());
            }
            for (g, _) in goldens.iter().filter(|(_, image)| canonical(image) == real) {
                item.referenced_by.push(json!({"kind": "golden", "id": g.id, "home": g.extra.get("home"), "revision": g.revision}));
            }
            if item.referenced_by.is_empty() {
                item.note = Some("no AVD or golden in the scanned homes uses it".into());
            }
            if let (None | Some(true), Some(false)) = (stock_emulators, item.in_use) {
                // A stock emulator 36.x leaves no pid file: one in an unscanned home can't be seen.
                item.in_use = None;
                let why = if stock_emulators.is_some() {
                    "a stock emulator (qemu-system-* or emulator) is running and may use it from a home simee doesn't scan"
                } else {
                    "can't list processes on this host, so a stock emulator that may use it from a home simee doesn't scan can't be ruled out"
                };
                item.note = Some(item.note.take().map_or_else(|| why.to_owned(), |n| format!("{n}; {why}")));
            }
            item
        })
        .collect()
}

/// Why the renderer override (`SIMEE_RENDERER` or `-renderer`, as `source`) is invalid, with the fix,
/// or `None` when there is none or it is fine. `renderer_lib64` and the items use the lenient choice
/// (what would load without the override), which would otherwise hide this: emu itself refuses to
/// boot with a bad override (#2373, #2848).
fn renderer_override_error(sdk: &Path, source: Option<(PathBuf, &str)>) -> Option<String> {
    source.as_ref()?;
    emu_sdk::renderer::choose_named(sdk, source)
        .err()
        .map(|e| format!("{e}; unset it, or point it at a directory with a valid renderer (a `lib64` of the emulator's libraries)"))
}

/// Every complete renderer under `<sdk>/simee/renderer/`. A running emu may have any of them
/// mapped (it doesn't yet record which `lib64` it loaded), so all count as in use while one runs.
fn renderers(sdk: &Path, loaded: Option<&Path>, running: &[Running]) -> Vec<Item> {
    let simee: Vec<String> = running.iter().filter(|r| r.simee).map(Running::serial).collect();
    emu_sdk::renderer::installed(sdk)
        .into_iter()
        .map(|r| {
            let is_loaded = loaded == Some(r.lib64().as_path());
            let mut item = Item {
                kind: "renderer",
                id: format!("{};{}", emu_sdk::renderer::PACKAGE, r.marker.revision),
                revision: Some(r.marker.revision.to_string()),
                installed_by: Some("simee"),
                in_use: Some(!simee.is_empty()),
                in_use_by: simee.clone(),
                managed: true,
                path: r.dir.clone(),
                ..Item::default()
            };
            item.extra.insert("loaded".into(), json!(is_loaded));
            if !is_loaded {
                item.note = Some(match emu_sdk::renderer::choose_from_env(sdk) {
                    // An invalid `SIMEE_RENDERER` stops emu at startup: say so here too (#2373).
                    Err(e) => format!("not loaded: {e}"),
                    Ok(Some(c)) if c.source != emu_sdk::renderer::Source::Simee => {
                        format!("not loaded: emu loads {} ({})", c.lib64.display(), c.reason)
                    }
                    Ok(_) => "not loaded: a newer revision is installed".into(),
                });
            }
            item
        })
        .collect()
}

/// The host's ffmpeg: always one item, found or missing. It is the user's own install, so never
/// managed; `found`, `version`, `origin` (`env` or `path`) and the encoders the transcode needs say
/// what it can do, and a missing one or one that lacks an encoder says how to install it.
fn ffmpeg(status: &sim_core::ffmpeg::Status) -> Option<Item> {
    use sim_core::ffmpeg::{AUDIO_ENCODERS, Status, VIDEO_ENCODER};
    let mut item = Item { kind: "ffmpeg", id: "ffmpeg".into(), managed: false, ..Item::default() };
    match status {
        Status::Found(r) => {
            item.path = r.path.clone();
            item.revision = Some(r.version.clone());
            item.extra.insert("found".into(), json!(true));
            item.extra.insert("origin".into(), json!(r.origin.as_str()));
            item.extra.insert("encoders".into(), json!({VIDEO_ENCODER: r.video, "audio": r.audio}));
            item.extra.insert("usable".into(), json!(r.usable()));
            item.extra.insert("experimental_audio".into(), json!(r.experimental_audio()));
            if r.usable() && r.experimental_audio() {
                item.note = Some(
                    "has ffmpeg's own opus encoder, which is experimental (encoded with -strict experimental); libopus is better".into(),
                );
            }
            if !r.usable() && !r.missing().is_empty() {
                let need = format!("{VIDEO_ENCODER} and {}", AUDIO_ENCODERS.join(" or "));
                item.note = Some(format!("lacks {} (the transcode needs {need}); recordings stay H.264", r.missing().join(", ")));
            } else if !r.usable() {
                // An older ffmpeg: the encoders, but not every option the transcode sets (#1617).
                let options = r.missing_options().join(", ");
                item.note = Some(format!("doesn't know the transcode's {options} option(s), so it is too old; recordings stay H.264"));
            }
        }
        Status::Missing { why } => {
            item.extra.insert("found".into(), json!(false));
            item.extra.insert("usable".into(), json!(false));
            item.note = status.require().err().or_else(|| Some(why.clone()));
        }
    }
    Some(item)
}

/// The SDK's own `emulator` package: listed, never managed (sdkmanager owns it). In use while a
/// stock emulator runs (it runs from there), or a simee emu does and it's the `lib64` emu loads.
fn sdk_emulator(sdk: &Path, running: &[Running]) -> Option<Item> {
    let dir = sdk.join("emulator");
    let local = emu_sdk::local::package(&dir)?;
    let loaded = emu_sdk::renderer::choose_lenient(sdk).is_some_and(|c| c.source == emu_sdk::renderer::Source::SdkPackage);
    let users: Vec<String> = running.iter().filter(|r| !r.simee || loaded).map(Running::serial).collect();
    let mut item = Item {
        kind: "sdk_emulator",
        id: emu_sdk::renderer::PACKAGE.into(),
        revision: local.revision.map(|r| r.to_string()),
        installed_by: Some(local.installed_by.as_str()),
        in_use: Some(!users.is_empty()),
        in_use_by: users,
        managed: false,
        note: Some("sdkmanager's package: simee lists it but never updates or removes it".into()),
        path: dir,
        ..Item::default()
    };
    item.extra.insert("loaded".into(), json!(loaded));
    Some(item)
}

/// `<sdk>/platform-tools` (adb). In use while an adb runs from it (a server or a client, found by
/// the process table: [`sim_core::adb_server`]); `null` with a note when the host's processes can't
/// be listed or an adb among them has no path to compare.
fn platform_tools(sdk: &Path, scan: &Scan) -> Option<Item> {
    let dir = sdk.join("platform-tools");
    let local = emu_sdk::local::package(&dir)?;
    let dir_text = dir.to_string_lossy();
    let in_use = sim_core::adb_server::running_from(scan.processes.as_deref(), scan.exe, &dir_text, &real_path);
    let pids: Vec<String> = match in_use {
        Some(true) => scan
            .processes
            .iter()
            .flatten()
            .filter(|(_, c)| sim_core::adb_server::is_adb(c))
            .filter(|(pid, c)| {
                sim_core::adb_server::source(c, || (scan.exe)(*pid), &dir_text, &real_path) == sim_core::adb_server::Source::Here
            })
            .map(|(pid, _)| format!("adb pid {pid}"))
            .collect(),
        _ => Vec::new(),
    };
    Some(Item {
        kind: "platform_tools",
        id: "platform-tools".into(),
        revision: local.revision.map(|r| r.to_string()),
        installed_by: Some(local.installed_by.as_str()),
        channel: local.channel,
        in_use,
        in_use_by: pids,
        managed: true,
        note: in_use
            .is_none()
            .then(|| "can't tell whether an adb runs from it: the host's processes can't be listed, or an adb's path can't be read".into()),
        path: dir,
        ..Item::default()
    })
}

/// `<sdk>/.downloads`: cached manifests and partial archives (`*.part`).
fn downloads(sdk: &Path) -> Option<Item> {
    let dir = sdk.join(".downloads");
    let names: Vec<String> = std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let mut partial: Vec<&String> = names.iter().filter(|n| n.ends_with(".part")).collect();
    partial.sort();
    let mut item = Item {
        kind: "downloads",
        id: ".downloads".into(),
        last_used_unix: mtime(&dir),
        in_use: Some(false),
        managed: true,
        path: dir,
        ..Item::default()
    };
    item.extra.insert("entries".into(), json!(names.len()));
    item.extra.insert("partial".into(), json!(partial));
    // Packages staged and waiting for `tooling_apply`, as `<package>@<revision>`.
    let staged: Vec<String> = emu_sdk::Sdk::new(sdk.to_path_buf())
        .map(|s| s.staged().into_iter().map(|st| format!("{}@{}", st.meta.package, st.meta.revision)).collect())
        .unwrap_or_default();
    item.extra.insert("staged".into(), json!(staged));
    Some(item)
}

/// Whether `dir` holds a system image: a kernel or a system partition.
fn is_image(dir: &Path) -> bool {
    dir.join("kernel-ranchu").is_file() || dir.join("system.img").is_file()
}

/// The SDK package path of an image directory: its path under `sdk` with `;` between components
/// (`system-images;android-36;google_apis;arm64-v8a`); the full path when it isn't under `sdk`.
fn image_id(sdk: Option<&Path>, dir: &Path) -> String {
    if let Some(sdk) = sdk {
        if let Ok(rel) = dir.strip_prefix(sdk) {
            return package_id(rel);
        }
        if let Ok(rel) = canonical(dir).strip_prefix(canonical(sdk)) {
            return package_id(rel);
        }
    }
    dir.display().to_string()
}

/// `a/b/c` as `a;b;c`.
fn package_id(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| if let Component::Normal(s) = c { Some(s.to_string_lossy()) } else { None })
        .collect::<Vec<_>>()
        .join(";")
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

fn mtime(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// When an AVD last ran: its emu log's modification time, else its directory's.
fn last_used(dir: &Path) -> Option<u64> {
    mtime(&emu_avd::state_dir(dir).join("emu.log")).or_else(|| mtime(dir))
}

/// Whether another process holds `path` locked (`flock`); a missing file isn't held.
fn lock_held(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else { return false };
    match f.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => true,
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(_) => false,
    }
}

/// Which items an inventory measures: none (`sizes: false`), all (the default), or only some kinds
/// (`storage` lists devices, images, goldens and caches, never an Xcode or the SDK's own packages).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sizes {
    None,
    All,
    Kinds(&'static [&'static str]),
}

impl Sizes {
    /// Whether items of `kind` get `bytes`.
    pub fn of(self, kind: &str) -> bool {
        match self {
            Sizes::None => false,
            Sizes::All => true,
            Sizes::Kinds(k) => k.contains(&kind),
        }
    }

    /// Whether anything is measured (the reply then carries `bytes`).
    pub fn any(self) -> bool {
        self != Sizes::None
    }
}

impl From<bool> for Sizes {
    fn from(sizes: bool) -> Sizes {
        if sizes { Sizes::All } else { Sizes::None }
    }
}

/// The allocated bytes under each of `paths` ([`allocated`]'s count), walked in parallel by
/// [`crate::sizer`]; the caller of the call on this thread hears each one finish (`sizing`, done of
/// total) and may cancel it, which is an error.
pub(crate) fn measure(paths: &[PathBuf]) -> Result<Vec<u64>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    crate::progress::call_progress(&format!("measuring the disk use of {} items", paths.len()));
    let mut told = |done: usize, total: usize, path: &Path| {
        crate::progress::call_step("sizing", done as u64, total as u64, format!("measured {}", path.display()));
    };
    crate::sizer::sizes(paths, crate::sizer::workers(), &mut told, &crate::progress::call_canceled)
        .ok_or_else(|| "canceled while measuring disk use".to_owned())
}

/// Allocated bytes under `path` (blocks, so a sparse file counts what it takes), symlinks counted
/// as themselves and never followed. Hard links count once per name. One path, walked on this
/// thread; [`measure`] walks many at once.
pub(crate) fn allocated(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    let own = sim_core::hostfs::allocated_bytes(&meta);
    if !meta.is_dir() {
        return own;
    }
    own + std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| allocated(&e.path())).sum::<u64>()
}

/// What deleting each of `paths` frees by itself, where the host can tell (APFS: [`private_allocated`]);
/// `None` elsewhere, where the item's allocated bytes are the answer. One walk per path, a few at once.
pub(crate) fn measure_private(paths: &[PathBuf]) -> Vec<Option<u64>> {
    if !cfg!(target_os = "macos") {
        return vec![None; paths.len()];
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: Vec<std::sync::OnceLock<u64>> = paths.iter().map(|_| std::sync::OnceLock::new()).collect();
    std::thread::scope(|scope| {
        for _ in 0..crate::sizer::workers().min(paths.len()) {
            scope.spawn(|| {
                loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(path) = paths.get(n) else { break };
                    let _ = out[n].set(private_allocated(path));
                }
            });
        }
    });
    out.into_iter().map(|c| c.into_inner()).collect()
}

/// [`allocated`], but each regular file counts only its private bytes ([`emu_sparse::private_bytes`])
/// where the filesystem says, so APFS clones count what they own. Files it can't tell count allocated.
pub(crate) fn private_allocated(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    let own = emu_sparse::private_bytes(path, &meta).unwrap_or_else(|| sim_core::hostfs::allocated_bytes(&meta));
    if !meta.is_dir() {
        return own;
    }
    own + std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| private_allocated(&e.path())).sum::<u64>()
}

#[cfg(test)]
mod tests;
