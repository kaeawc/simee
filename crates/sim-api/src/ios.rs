//! The iOS backend: every device method, served through the host's simulator service.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::boot_watch::{self, Budget, Seen, Stage};
use sim_core::debug;
use sim_core::device::DeviceState;
use sim_core::device_stuck::BootStart;
use sim_core::duo;
use sim_core::form_factor::FormFactor;
use sim_core::frame::encode_png;
use sim_core::geometry::{Point, Size};
use sim_core::gesture::{Sample, ScreenEdge, pace, pace_samples};
use sim_core::hid::{Button, KeyEvent};
use sim_core::indigo::PointerButton;
use sim_core::pointer::{self, Held, HeldPointer, Mover, PointerAction, Press};
use sim_core::reuse::{BootKey, Reuse};
use sim_core::rotation::{Epoch, Rotation};
use sim_core::scroll::WheelStopped;
use sim_core::shot::{Lookup, ShotCache};
use sim_core::vision::{self, VisionCommand, VisionState};
use sim_core::worker::Workers;
use sim_coresim::{Appearance, Context, Device, Direction, Display, Hid, Orientation, StateWatch, StatusBar, WatchGesture};

use crate::ios_logs::{LogPipe, LogSource, LogStreams};
use crate::params::{
    PointerRequest, button, crown_delta, display, err, need_bool, need_f64, need_str, opt_bool, opt_edge, opt_form_factor, opt_orientation,
    opt_u64, pairs, pencil_samples, png_result, pointer_request, remote_swipe_samples, screenshot_result, scroll_params, shot_shape,
    str_param, strings, swipe_samples, tap_samples, touch_sample,
};
use crate::pointer_mark::{self, PointerMark};
// The settle rule, its options and a result's load figures: shared with Android's `settle`.
pub(crate) use crate::settle::options as settle_options;
use crate::settle::{Settled, not_settled, put_load, round, rule as settle_rule};

mod act;
mod app_state;
mod clone_isolation;
mod ctrlproxy;
mod golden;
mod park;
mod paste;
mod privacy;
mod prototype;
mod ready;
mod shake;
mod siri;
mod stock_tools;
mod text;
mod trust_store;
pub(crate) use act::{act_node, global as global_action};
#[cfg(test)]
pub(crate) use golden::options_text as golden_options_text;
pub(crate) use golden::{ClonePlan, clones_for_boot, discard_clones, registry_or_empty as golden_registry};
pub(crate) use park::{ensure_unparked, parked_states, sweep as sweep_parked};
#[cfg(test)]
pub(crate) use park::{park_options, unpark_options};
use stock_tools::Via;
pub(crate) use text::act_text;

// Shaping proxies, one per device, owned by this (long-running) process: shared with Android's
// inspection proxies.
use crate::inspect::with_proxies;

/// A local port nothing listens on.
fn closed_port() -> Result<u16, String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(err)?;
    l.local_addr().map(|a| a.port()).map_err(err)
}

/// The simulator SDK the device's shaper and proxy tool are built for (its runtime's platform).
fn shaper_sdk(device: &Device) -> Result<sim_netshape::Sdk, String> {
    sim_netshape::Sdk::for_runtime(&device.info().runtime_id)
}

/// The launch environment that injects the device's shaper (built on first use).
fn shaper_env(device: &Device) -> Result<Vec<(String, String)>, String> {
    Ok(sim_netshape::launch_env(&device.info().udid, &sim_netshape::dylib(shaper_sdk(device)?)?))
}

/// The simulator SDKs a set of devices' runtimes need a shaper for, each once, in first-seen
/// order (`boot_many` may mix iPhones and Apple TVs: each needs its own build).
fn shaper_sdks<'a>(runtime_ids: impl IntoIterator<Item = &'a str>) -> Result<Vec<sim_netshape::Sdk>, String> {
    let mut sdks = Vec::new();
    for id in runtime_ids {
        let sdk = sim_netshape::Sdk::for_runtime(id)?;
        if !sdks.contains(&sdk) {
            sdks.push(sdk);
        }
    }
    Ok(sdks)
}

/// Shapers built for a boot plan, one per simulator SDK.
type Shapers = Vec<(sim_netshape::Sdk, std::path::PathBuf)>;

/// Builds (or reuses) one shaper per SDK the runtimes need.
fn build_shapers(runtime_ids: &[String]) -> Result<Shapers, String> {
    shaper_sdks(runtime_ids.iter().map(String::as_str))?.into_iter().map(|sdk| Ok((sdk, sim_netshape::dylib(sdk)?))).collect()
}

/// The shaper among `shapers` for a device on `runtime_id`.
fn shaper_for<'a>(shapers: &'a [(sim_netshape::Sdk, std::path::PathBuf)], runtime_id: &str) -> Result<&'a Path, String> {
    let sdk = sim_netshape::Sdk::for_runtime(runtime_id)?;
    shapers
        .iter()
        .find(|(s, _)| *s == sdk)
        .map(|(_, dylib)| dylib.as_path())
        .ok_or_else(|| format!("no network shaper was built for `{runtime_id}`"))
}

/// Runs the in-device proxy tool; succeeds only if it reports success.
fn device_proxy(device: &Device, args: &[&str]) -> Result<(), String> {
    let tool = sim_netshape::scproxy_tool(shaper_sdk(device)?)?;
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let out = device.exec(&tool.display().to_string(), &args, &[]).map_err(err)?;
    if out.stdout.contains(" ok ") || out.stdout.starts_with("set ok") || out.stdout.starts_with("clear ok") {
        Ok(())
    } else {
        Err(format!("device proxy {}: {}", args.join(" "), out.stdout.lines().next().unwrap_or(out.stderr.trim())))
    }
}

/// The device's trust store, where trustd keeps the roots a user (or `simctl keychain
/// add-root-cert`) added: one row per certificate, keyed by its SHA-256.
fn trust_store(device: &Device) -> std::path::PathBuf {
    Path::new(&device.data_path()).join("private/var/protected/trustd/private/TrustStore.sqlite3")
}

/// `network_inspect {on: true}` on iOS: the device's shaping proxy (started and set in its
/// `configd_sim` when shaping hasn't already) gets an inspector, and the device trusts the simee
/// CA as a root (`simctl keychain add-root-cert`, given the certificate this process signs with).
/// The device's record is written before each change; anything that fails undoes what came
/// before.
fn inspect_on(d: &Device, p: &Value) -> Result<Value, String> {
    let limit = crate::inspect::body_limit(p)?;
    #[cfg(not(feature = "inspect"))]
    {
        let _ = (d, limit);
        Err(crate::inspect::unavailable())
    }
    #[cfg(feature = "inspect")]
    {
        if d.state() != DeviceState::Booted {
            return Err("boot the device first: inspection changes its trust store and proxy live".into());
        }
        let udid = d.info().udid;
        let ca = crate::inspect::ca()?;
        let path = match sim_netshape::profile_path(&udid) {
            p if p.is_file() => p,
            _ => sim_netshape::write_profile(&udid, &sim_netshape::Profile::default())?,
        };
        // The certificate the device is given, from the CA this process signs with, and its
        // SHA-256 read from that very file.
        let (cert, sha) = crate::inspect::stage_cert(&udid, ca.pem())?;
        let staged = Staged(&cert);
        let (port, started) = with_proxies(|m| -> Result<(u16, bool), String> {
            if let Some(px) = m.get(&udid) {
                return Ok((px.port, false));
            }
            let px = sim_netshape::proxy::Proxy::start(path).map_err(err)?;
            px.set_observer(Some(crate::record::network::tap(&udid)));
            let port = px.port;
            m.insert(udid.clone(), px);
            Ok((port, true))
        })?;
        // What an earlier process left recorded stays recorded if this fails.
        let prior = crate::inspect::read_record(&udid);
        let mut rec = crate::inspect::Record::begin(&udid, "ios", &udid);
        rec.proxy_port = Some(port);
        rec.device_proxy |= started;
        let undo = |also_trust: bool| {
            crate::inspect::stop(&udid);
            if also_trust {
                let _ = keychain_distrust(d, &sha, Via::Native);
            }
            if started {
                let _ = device_proxy(d, &["clear"]);
                with_proxies(|m| m.remove(&udid));
                crate::inspect::set_owned(&udid, false);
            }
            crate::inspect::restore_record(&udid, prior.as_ref());
        };
        if started {
            crate::inspect::set_owned(&udid, true);
            if let Err(e) = crate::inspect::write_record(&udid, &rec) {
                undo(false);
                return Err(e);
            }
            let target = if sim_netshape::read_profile(&udid).offline { closed_port()? } else { port };
            if let Err(e) = device_proxy(d, &["set", "127.0.0.1", &target.to_string()]) {
                undo(false);
                return Err(e);
            }
        }
        if let Err(e) = crate::inspect::start(&udid, ca.clone(), limit) {
            undo(false);
            return Err(e);
        }
        // Written before the device trusts it, so a crash from here on leaves a record to undo.
        rec.add_sha(&sha);
        if let Err(e) = crate::inspect::write_record(&udid, &rec).and_then(|()| keychain_trust(d, &cert)) {
            undo(true);
            return Err(e);
        }
        drop(staged);
        Ok(json!({"inspecting": true, "proxy_port": port, "ca": crate::inspect::ca_info(&ca), "trust": "keychain", "body_limit": limit}))
    }
}

/// A file removed when this drops: the certificate staged for `simctl`.
#[cfg(feature = "inspect")]
struct Staged<'a>(&'a Path);

#[cfg(feature = "inspect")]
impl Drop for Staged<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

/// `network_inspect {on: false}` on iOS: the proxy stops decrypting (its live connections close),
/// every simee CA the device's record lists (and the one this host has now) leaves the device's
/// trust store, and a proxy only inspection started stops, the device's proxy setting cleared.
/// The record makes this work from any process: after one that inspected exited, the device
/// still trusted its CA and pointed at its proxy. Every step runs; the first failure is reported
/// after, and the record stays until all of it is undone.
fn inspect_off(d: &Device) -> Result<Value, String> {
    let udid = d.info().udid;
    let was = crate::inspect::stop(&udid);
    let rec = crate::inspect::read_record(&udid);
    let mut failures: Vec<String> = Vec::new();
    let mut removed = false;
    let mut left: Vec<String> = Vec::new();
    for sha in crate::inspect::known_shas(rec.as_ref()) {
        match keychain_distrust(d, &sha, Via::Native) {
            Ok(r) => removed |= r,
            Err(e) => {
                failures.push(e);
                left.push(sha);
            }
        }
    }
    let ours = with_proxies(|m| m.contains_key(&udid));
    // The device's proxy setting: this process's own inspection proxy, or one a process that
    // exited set for inspection (nothing serves it now).
    let mut cleared = false;
    if crate::inspect::owned(&udid) || (!ours && rec.as_ref().is_some_and(|r| r.device_proxy)) {
        match device_proxy(d, &["clear"]) {
            Ok(()) => cleared = true,
            Err(e) => failures.push(e),
        }
        if crate::inspect::owned(&udid) {
            with_proxies(|m| m.remove(&udid));
        }
        crate::inspect::set_owned(&udid, false);
    }
    match (&rec, left.is_empty() && failures.is_empty()) {
        (_, true) => crate::inspect::remove_record(&udid),
        (Some(r), false) => {
            let _ = crate::inspect::write_record(&udid, &crate::inspect::Record { ca_sha256: left, ..r.clone() });
        }
        (None, false) => {}
    }
    if !failures.is_empty() {
        return Err(format!("network_inspect off: {}", failures.join("; ")));
    }
    Ok(json!({"inspecting": false, "was_inspecting": was, "ca_removed": removed, "proxy_cleared": cleared,
        "recovered": rec.is_some() && !was}))
}

/// Adds the CA at `cert` to the device's trusted roots, through `simctl` (in the device's own set).
fn keychain_trust(d: &Device, cert: &Path) -> Result<(), String> {
    let mut cmd = simctl_for(d);
    let out = cmd.args(["keychain", &d.info().udid, "add-root-cert"]).arg(cert).output().map_err(|e| format!("xcrun simctl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("simctl keychain add-root-cert: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// A SHA-256 as the trust store's SQL compares it, or why it isn't one.
fn sha_hex(sha256: &str) -> Result<String, String> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("not a SHA-256".into());
    }
    Ok(sha256.to_ascii_uppercase())
}

/// Removes the root with SHA-256 `sha256` (hex) from the device's trust store, and restarts trustd
/// so it forgets it when a row went; whether one did. `simctl keychain` can add a root but not
/// remove one.
fn keychain_distrust(d: &Device, sha256: &str, via: Via) -> Result<bool, String> {
    let hex = sha_hex(sha256)?;
    let db = trust_store(d);
    if !db.is_file() {
        return Ok(false);
    }
    let changed = stock_tools::remove(via, &db, &hex).map_err(|e| format!("removing the root with SHA-256 {sha256}: {e}"))? > 0;
    // trustd caches the store: a restart reads it again.
    if changed && d.state() == DeviceState::Booted {
        let _ = d.exec("launchctl", &["kickstart".to_owned(), "-k".to_owned(), "system/com.apple.trustd".to_owned()], &[]);
    }
    Ok(changed)
}

/// Whether the device's trust store has the root with SHA-256 `sha256` now.
fn keychain_trusts(d: &Device, sha256: &str) -> bool {
    let (Ok(hex), db) = (sha_hex(sha256), trust_store(d)) else { return false };
    db.is_file() && trust_store::count(&db, &hex).is_ok_and(|n| n > 0)
}

/// The roots added to the device's trust store (`simctl keychain add-root-cert`, a profile, simee's
/// inspection CA): each row's certificate (its `data` blob, DER).
fn added_roots(d: &Device, via: Via) -> Result<Vec<sim_core::cert::Cert>, String> {
    let db = trust_store(d);
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let ders = stock_tools::roots(via, &db).map_err(|e| format!("reading {e}"))?;
    Ok(ders.iter().filter_map(|der| sim_core::cert::Cert::from_der(der).ok()).collect())
}

/// The runtime's own roots: the certificates in its `Certificates.bundle/certsTable.data`, which
/// trustd serves as the system trust store. The file's framing isn't documented, so the
/// certificates are found by scanning it (`sim_core::cert::scan`).
fn system_roots(d: &Device) -> Result<Vec<sim_core::cert::Cert>, String> {
    let root = d.runtime_root().map_err(err)?;
    let path = Path::new(&root).join("System/Library/Security/Certificates.bundle/certsTable.data");
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(sim_core::cert::scan(&bytes))
}

/// `certs` on iOS: the roots in the device's trust store (removable), then its runtime's. A
/// trust-store row's trust settings (`tset`) aren't read: each is listed as there, not as trusted.
fn certs_list(d: &Device, via: Via) -> Result<Value, String> {
    use sim_core::cert::Store;
    let simee = crate::certs::simee_shas(&d.info().udid);
    let now = crate::certs::now();
    let mut certs: Vec<Value> = added_roots(d, via)?.iter().map(|c| crate::certs::entry(c, Store::User, true, &simee, now)).collect();
    let mut notes = Vec::new();
    match system_roots(d) {
        Ok(roots) if !roots.is_empty() => certs.extend(roots.iter().map(|c| crate::certs::entry(c, Store::System, false, &simee, now))),
        Ok(_) => notes.push("no system roots were found in the runtime's certsTable.data".to_owned()),
        Err(e) => notes.push(format!("the runtime's system roots weren't read: {e}")),
    }
    notes.push(
        "iOS: a root added to the device's trust store carries trust settings simee doesn't read, so the listing says each is \
         there (and inspection_ca.present), not that TLS trusts it (inspection_ca.trusted is null)"
            .to_owned(),
    );
    Ok(crate::certs::listing("ios", certs, &simee, notes, false))
}

/// `cert_install` on iOS: the CA as a root in the device's trust store, through `simctl`.
fn cert_install(d: &Device, p: &Value) -> Result<Value, String> {
    use sim_core::cert::Store;
    let cert = crate::certs::given(p)?;
    if crate::certs::scope(p, Store::User)? == Store::System {
        return Err(
            "an iOS runtime's system roots come with it: an added root goes in the device's trust store (scope user, iOS's default)".into(),
        );
    }
    if d.state() != DeviceState::Booted {
        return Err("boot the device first: simctl adds a root to a booted device's trust store".into());
    }
    let already = keychain_trusts(d, &cert.sha256);
    if !already {
        let file = std::env::temp_dir().join(format!("simee-cert-{}-{}.pem", std::process::id(), &cert.sha256[..16]));
        std::fs::write(&file, cert.pem()).map_err(|e| format!("{}: {e}", file.display()))?;
        let added = keychain_trust(d, &file);
        let _ = std::fs::remove_file(&file);
        added?;
    }
    Ok(json!({"installed": true, "already": already, "sha256": cert.sha256, "label": cert.label(), "subject": cert.subject,
        "store": "user", "note": "a root in the device's trust store: apps trust it for TLS from their next connection"}))
}

/// `cert_remove` on iOS: the root's row leaves the device's trust store, and trustd restarts.
fn cert_remove(d: &Device, p: &Value, via: Via) -> Result<Value, String> {
    let given = sim_core::cert::fingerprint(crate::params::need_str(p, "fingerprint")?)?;
    let added = added_roots(d, via)?;
    let system = system_roots(d).unwrap_or_default();
    let all = added.iter().chain(&system).map(|c| c.sha256.as_str());
    let Some(sha) = sim_core::cert::resolve(&given, all)? else {
        return Err(format!("no CA with SHA-256 {given} on this device: `certs` lists them"));
    };
    let Some(cert) = added.into_iter().find(|c| c.sha256.eq_ignore_ascii_case(&sha)) else {
        return Err("that is one of the runtime's own roots: simee removes only roots added to the device".into());
    };
    if !keychain_distrust(d, &sha, via)? {
        return Err(format!("the trust store has `{}` but no row matched its SHA-256", cert.label()));
    }
    let mut out = json!({"removed": [{"store": "user"}], "sha256": sha, "label": cert.label(), "subject": cert.subject});
    if let Some(note) = crate::certs::inspection_note(&d.info().udid, &sha) {
        out["note"] = json!(note);
    }
    Ok(out)
}

/// `network_state`'s inspection fields on iOS: what [`crate::inspect::state_json`] says, and for
/// a leftover, whether the device's trust store still has one of its CAs (`stale.trusted`).
fn inspect_state(d: &Device, udid: &str) -> Value {
    let mut v = crate::inspect::state_json(udid);
    if v.get("stale").is_some() {
        let shas = crate::inspect::read_record(udid).map(|r| r.ca_sha256).unwrap_or_default();
        v["stale"]["trusted"] = shas.iter().any(|s| keychain_trusts(d, s)).into();
    }
    v
}

/// Whether the device was booted with the current shaper build in its environment: its
/// SpringBoard (Apple TV: PineBoard) was started with that exact dylib in
/// `DYLD_INSERT_LIBRARIES` (dyld stops a process whose inserted library doesn't load, so a running
/// SpringBoard has it mapped). An older build counts as not injected (so it gets rebooted).
fn boot_injected(device: &Device) -> bool {
    let Ok(dylib) = shaper_sdk(device).and_then(sim_netshape::dylib) else { return false };
    device_tree(&device.info().udid).is_ok_and(|tree| springboard_inserts(&tree, &dylib.display().to_string()))
}

/// Whether the SpringBoard (or PineBoard) among `tree` was started with `dylib` inserted, read
/// from its `KERN_PROCARGS2` environment.
fn springboard_inserts(tree: &[i32], dylib: &str) -> bool {
    let springboard =
        tree.iter().copied().find(|&pid| sim_coresim::procs::proc(pid).is_some_and(|p| matches!(p.name(), "SpringBoard" | "PineBoard")));
    springboard
        .and_then(sim_coresim::procs::procargs)
        .and_then(|buf| sim_debug::process::ProcArgs::parse(&buf))
        .is_some_and(|args| args.inserts(dylib))
}

/// The pid of the device's `launchd_sim` (the root of its process tree).
fn launchd_sim(udid: &str) -> Result<i32, String> {
    sim_coresim::procs::launchd_sim(udid).ok_or_else(|| format!("no launchd_sim for {udid}; is the device booted?"))
}

/// The device's process tree: its `launchd_sim`, then every descendant (read through libproc).
fn device_tree(udid: &str) -> Result<Vec<i32>, String> {
    Ok(sim_coresim::procs::tree(launchd_sim(udid)?))
}

/// `processes`: each process of `tree` as `ps` showed it (read through libproc; a process that
/// exits meanwhile is left out, and so is a zombie, which has no task left to read, where `ps`
/// listed it).
fn processes_in(tree: &[i32]) -> Vec<sim_debug::process::Process> {
    let samples: Vec<sim_debug::process::Sample> = tree.iter().filter_map(|&pid| sample(pid)).collect();
    let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    sim_debug::process::tree(&samples, now_s)
}

fn sample(pid: i32) -> Option<sim_debug::process::Sample> {
    let task = sim_coresim::procs::task(pid)?;
    Some(sim_debug::process::Sample {
        pid,
        ppid: task.ppid,
        cpu_usage: task.cpu_usage,
        resident_bytes: task.resident_bytes,
        start_s: task.start_s,
        path: sim_coresim::procs::path(pid).unwrap_or(task.name),
    })
}

/// `connections`: the internet sockets of the processes of `tree`, as `lsof -i` showed them. With
/// `bytes`, each connected socket also gets the bytes `nettop` lists for its flow: one process
/// spawn, only when a socket has a remote end, which is why it is asked for (a `nettop` that fails
/// leaves the rows without bytes). Without it nothing is spawned.
fn connections_in(tree: &[i32], bytes: bool) -> Vec<sim_debug::net::Connection> {
    let mut sockets = Vec::new();
    for &pid in tree {
        let found = sim_coresim::procs::sockets(pid);
        if found.is_empty() {
            continue;
        }
        let process = sim_coresim::procs::name(pid).unwrap_or_default();
        sockets.extend(found.into_iter().map(|s| sim_debug::net::Socket {
            pid,
            process: process.clone(),
            fd: s.fd,
            protocol: s.protocol,
            local: s.local,
            remote: s.remote,
            tcp_state: s.tcp_state,
            bytes_in: None,
            bytes_out: None,
            opened: None,
        }));
    }
    let pids: Vec<i32> = sockets.iter().map(|s| s.pid).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if bytes
        && sockets.iter().any(|s| !s.remote.ip().is_unspecified())
        && let Ok(flows) = sim_debug::net::flows(&pids)
    {
        sim_debug::net::attach_flows(&mut sockets, &flows);
    }
    if bytes && sockets.iter().any(|s| s.protocol == IPPROTO_TCP) {
        attach_opened(&mut sockets, &pids);
    }
    sim_debug::net::connections(&sockets)
}

const IPPROTO_TCP: i32 = 6;

/// How long `connections {bytes}` waits for the kernel's flow statistics (they answer in a few
/// milliseconds); past it the rows have no `opened`.
const NSTAT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Gives each TCP socket of `pids` the time the kernel created its flow (#649), from the network
/// statistics `nettop` reads; a host where they can't be read leaves the rows without it.
fn attach_opened(sockets: &mut [sim_debug::net::Socket], pids: &[i32]) {
    let Ok((sources, clock)) = sim_coresim::nstat::tcp_sources(pids, NSTAT_TIMEOUT) else { return };
    let starts: Vec<sim_debug::net::FlowStart> = sources
        .into_iter()
        .map(|s| sim_debug::net::FlowStart { pid: s.pid, protocol: IPPROTO_TCP, local: s.local, remote: s.remote, start: s.start })
        .collect();
    let clock = sim_debug::net::HostClock { epoch_ns: clock.epoch_ns, numer: clock.numer, denom: clock.denom };
    sim_debug::net::attach_opened(sockets, &starts, &clock);
}

/// `kill`: sends `signal` to `pid` if it is one of `tree`'s processes.
fn kill_in(tree: &[i32], pid: i64, signal: i64) -> Result<Value, String> {
    let Some(pid32) = i32::try_from(pid).ok().filter(|p| tree.contains(p)) else {
        return Err(format!("pid {pid} is not a process of this device"));
    };
    let signal = i32::try_from(signal).map_err(|_| format!("kill {pid} failed: bad signal {signal}"))?;
    sim_coresim::procs::signal(pid32, signal).map(|()| Value::Null).map_err(|e| format!("kill {pid} failed: {e}"))
}

/// The pid `p` names among `tree`'s processes: `pid` itself (it must be one of the device's), or
/// the running app whose launchd label (`XPC_SERVICE_NAME`, read through `KERN_PROCARGS2`) is
/// `bundle_id`'s.
fn app_pid(tree: &[i32], p: &Value) -> Result<i32, String> {
    let pid = match p.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or("pid must be an integer")?),
    };
    match (str_param(p, "bundle_id"), pid) {
        (Some(_), Some(_)) => Err("give `bundle_id` or `pid`, not both".into()),
        (None, Some(pid)) => {
            i32::try_from(pid).ok().filter(|p| tree.contains(p)).ok_or_else(|| format!("pid {pid} is not a process of this device"))
        }
        (Some(bundle_id), None) => tree
            .iter()
            .copied()
            .find(|&pid| {
                sim_coresim::procs::procargs(pid)
                    .and_then(|buf| sim_debug::process::ProcArgs::parse(&buf))
                    .is_some_and(|a| a.var("XPC_SERVICE_NAME").is_some_and(|l| crate::memtools::is_app_label(l, bundle_id)))
            })
            .ok_or_else(|| format!("`{bundle_id}` isn't running on this device; launch it first")),
        (None, None) => Err("give `bundle_id` or `pid`".into()),
    }
}

/// The library `launch {ui_trace: true}` inserts into an app so `ui_updates` can have SwiftUI
/// trace its updates (built on first use for the device's simulator SDK).
fn ui_tracer(device: &Device) -> Result<std::path::PathBuf, String> {
    sim_netshape::c_dylib(shaper_sdk(device)?, crate::ui_trace::HELPER_NAME, crate::ui_trace::HELPER_SOURCE, &[])
        .map_err(|e| format!("the SwiftUI tracer can't be built for this device: {e}"))
}

/// simee's in-app shim for the device's runtime (`crate::app_shim`), built on first use.
fn app_shim(device: &Device) -> Result<std::path::PathBuf, String> {
    use crate::app_shim::{BUILD_FLAGS, BUILD_NAME, SOURCE};
    sim_netshape::c_dylib(shaper_sdk(device)?, BUILD_NAME, SOURCE, BUILD_FLAGS)
        .map_err(|e| format!("simee's in-app shim can't be built for this device: {e}"))
}

/// Adds simee's in-app shim to a launch's `env` when one of its modules applies to the app
/// (`shim_env` isn't empty: a mic source, #2948), built by `build` only then: `launch` and
/// `prototype_launch` both insert it, the shim before the prototype agent.
fn add_app_shim(
    env: &mut LaunchEnv,
    shim_env: LaunchEnv,
    build: impl FnOnce() -> Result<std::path::PathBuf, String>,
) -> Result<(), String> {
    if !shim_env.is_empty() {
        insert_library(env, &build()?)?;
        env.extend(shim_env);
    }
    Ok(())
}

/// Adds `library` to a launch environment's `DYLD_INSERT_LIBRARIES`, after whatever is already
/// inserted (the shaper).
fn insert_library(env: &mut Vec<(String, String)>, library: &std::path::Path) -> Result<(), String> {
    let path = library
        .to_str()
        .filter(|p| !p.contains(':'))
        .ok_or_else(|| format!("{} can't be inserted: dyld splits the list at `:`", library.display()))?;
    match env.iter_mut().find(|(k, _)| k == "DYLD_INSERT_LIBRARIES") {
        Some((_, list)) if list.is_empty() => *list = path.to_owned(),
        Some((_, list)) => {
            list.push(':');
            list.push_str(path);
        }
        None => env.push(("DYLD_INSERT_LIBRARIES".into(), path.to_owned())),
    }
    Ok(())
}

/// Refuses at once a launch of an app SpringBoard last refused as being updated. `launch` and
/// `ui_updates`' relaunch ask before building the shaper or the tracer (and the relaunch before
/// terminating the app); [`launch_app`] asks again.
fn refuse_being_updated(d: &Device, bundle: &str) -> Result<(), String> {
    let udid = d.udid();
    let boot = || sim_coresim::procs::launchd_sim(&udid);
    with_being_updated(|b| b.refusal(&udid, bundle, Instant::now(), boot)).map_or(Ok(()), Err)
}

/// Launches `bundle` with `args` and `env` (`restart` terminates a running instance first),
/// refusing at once an app SpringBoard last refused as being updated: `launch`, and `ui_updates`'
/// relaunch.
fn launch_app(d: &Device, bundle: &str, args: &[String], env: &[(String, String)], restart: bool) -> Result<i32, String> {
    refuse_being_updated(d, bundle)?;
    let udid = d.udid();
    let boot = || sim_coresim::procs::launchd_sim(&udid);
    d.launch_with(bundle, args, env, restart)
        .inspect_err(|e| with_being_updated(|b| b.note(&udid, bundle, e, Instant::now(), boot)))
        .map_err(err)
}

/// `ui_updates {relaunch: true}`'s device half: terminate the app, then launch it with the
/// arguments it ran with and the libraries it had inserted (the shaper) plus the tracer.
struct DeviceRelaunch<'a> {
    device: &'a Device,
    app: &'a str,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl crate::ui_trace::Relauncher for DeviceRelaunch<'_> {
    fn terminate(&mut self) -> Result<(), String> {
        self.device.terminate(self.app).map_err(err)
    }

    fn launch(&mut self) -> Result<i32, String> {
        launch_app(self.device, self.app, &self.args, &self.env, true)
    }

    fn running(&mut self) -> Option<i32> {
        app_pid(&device_tree(&self.device.udid()).ok()?, &json!({"bundle_id": self.app})).ok()
    }
}

/// The device half when `relaunch` isn't asked for: never called.
struct NoRelaunch;

impl crate::ui_trace::Relauncher for NoRelaunch {
    fn terminate(&mut self) -> Result<(), String> {
        Err("not asked to relaunch".into())
    }

    fn launch(&mut self) -> Result<i32, String> {
        Err("not asked to relaunch".into())
    }

    fn running(&mut self) -> Option<i32> {
        None
    }
}

/// A launch's environment, as `launch_with` takes it.
type LaunchEnv = Vec<(String, String)>;

/// The launch a relaunch makes from the running app's `KERN_PROCARGS2`: its arguments after
/// argv\[0\], the libraries it had inserted followed by `tracer`, and the shaper's profile path
/// (`SIMEE_NETSHAPE`, which `launch {shaped: true}` sets beside the shaper's library), so a shaped
/// app stays shaped, and the in-app shim's settings (`crate::app_shim::carried_env`), so an app with
/// a mic source keeps it. The rest of its environment is the launch's own (launchd's and the device's),
/// so it isn't carried.
fn relaunch_launch(running: &sim_debug::process::ProcArgs, tracer: &std::path::Path) -> Result<(Vec<String>, LaunchEnv), String> {
    let args = running.argv.iter().skip(1).cloned().collect();
    let mut env = Vec::new();
    if let Some(inserted) = running.var("DYLD_INSERT_LIBRARIES") {
        let kept: Vec<&str> = inserted.split(':').filter(|l| !l.is_empty() && !l.contains(crate::ui_trace::HELPER_NAME)).collect();
        if !kept.is_empty() {
            env.push(("DYLD_INSERT_LIBRARIES".to_owned(), kept.join(":")));
        }
    }
    if let Some(profile) = running.var(sim_netshape::PROFILE_ENV) {
        env.push((sim_netshape::PROFILE_ENV.to_owned(), profile.to_owned()));
    }
    env.extend(crate::app_shim::carried_env(|k| running.var(k)));
    insert_library(&mut env, tracer)?;
    Ok((args, env))
}

/// `ui_updates`: SwiftUI view body evaluations of one running app over a window. Source `trace`
/// (the default) has the app's AttributeGraph trace itself (`ui_trace.rs`); `instruments` records
/// Instruments' SwiftUI template with `xctrace` (`xctrace.rs`).
fn ui_updates(s: &mut Session, p: &Value) -> Result<Value, String> {
    use crate::ui_trace;
    use sim_core::perf::store::wall_ms;
    let app = need_str(p, "app").or_else(|_| need_str(p, "bundle_id"))?.to_owned();
    let window = ui_trace::window(p)?;
    let top = ui_trace::top(p)?;
    let source = str_param(p, "source").unwrap_or("trace");
    let keep_trace = crate::perf::keep_trace(p)?;
    let level = ui_trace::level(p)?;
    let relaunch = ui_trace::relaunch(p)?;
    let default_set = s.set()?.is_none();
    let device = s.device(p)?;
    let info = device.info();
    let pid = app_pid(&device_tree(&info.udid)?, &json!({"bundle_id": app}))?;
    match source {
        "trace" => {
            let running = sim_coresim::procs::procargs(pid)
                .and_then(|buf| sim_debug::process::ProcArgs::parse(&buf))
                .filter(|a| a.var("TMPDIR").is_some())
                .ok_or_else(|| format!("`{app}` (pid {pid}) has no TMPDIR to read: it exited, or it isn't a process of yours"))?;
            let control = ui_trace::Control::new(ui_trace::dir(running.var("TMPDIR").unwrap_or_default()), pid);
            // The tracer is built before the app is terminated, so a build that fails leaves it running.
            let (control, relaunched) = if relaunch && !matches!(control.ready(), Ok(true)) {
                refuse_being_updated(&device, &app)?;
                let (args, env) = relaunch_launch(&running, &ui_tracer(&device)?)?;
                let mut steps = DeviceRelaunch { device: &device, app: &app, args, env };
                ui_trace::ensure_traced(&app, control, true, &mut steps, ui_trace::RELAUNCH_READY_TIMEOUT, &mut std::thread::sleep)?
            } else {
                ui_trace::ensure_traced(&app, control, false, &mut NoRelaunch, Duration::ZERO, &mut |_| {})?
            };
            let pid = control.pid();
            control.sweep(|other| sim_coresim::procs::proc(other).is_some());
            let called = wall_ms();
            // The app's Core Animation commits (#736): one in-device `log stream --signpost` for
            // the app, attached once the window is open and before the trace starts, stopped after
            // it ends.
            let log_pid = u32::try_from(pid).map_err(|_| format!("pid {pid} isn't a process id"))?;
            let (numer, denom) = sim_hostclock::mach_timebase();
            // `log` stamps with the continuous clock, which counts the host's sleep; the trace's is
            // the uptime clock. Their gap, read back to back now, moves one onto the other.
            let clock = sim_core::signpost::StreamClock {
                timebase: sim_core::signpost::Timebase { numer, denom },
                slept_ns: sim_hostclock::continuous_offset_ns(),
            };
            let open = || {
                // A running `frame_stats` stream carries these commits too (its predicate is wider):
                // read it rather than start a second in-device `log` (#2747).
                if let Some(shared) = crate::frames::signposts::join(&device.info().udid) {
                    return Ok(ui_trace::LogStream { reader: shared.reader, stop: shared.stop });
                }
                let (stream_pid, reader) = device.exec_stream("log", &sim_core::signpost::log_args(log_pid), &[]).map_err(err)?;
                // As frame_stats stops its stream: a signal, while the output is still open (#139).
                let stop = move || {
                    let _ = sim_coresim::procs::terminate(stream_pid);
                };
                Ok(ui_trace::LogStream { reader: Box::new(reader), stop: Box::new(stop) })
            };
            let (summary, raw, commits) = ui_trace::measure_with_commits(
                &control,
                level,
                window,
                keep_trace,
                std::thread::sleep,
                log_pid,
                clock,
                ui_trace::StreamTimes::default(),
                open,
            )
            .map_err(|e| ui_trace::refused(&app, &e))?;
            let mut result = ui_trace::trace_result_signposts(&app, &summary, top, &commits);
            // Each app view's `var body` line from the app's dSYM (#734); null with the reason when there is none.
            crate::ui_symbols::fill_from(&mut result, Path::new(&running.exec_path), str_param(p, "dsym").map(Path::new));
            if relaunched {
                ui_trace::mark_relaunched(&mut result);
            }
            ui_trace::keep(crate::perf::host_store(), &info.udid, "simee", (called, wall_ms()), raw, &mut result);
            Ok(result)
        }
        "instruments" => {
            let tool = crate::xctrace::Xctrace::default();
            let runtime = sim_trace::xctrace::runtime_version(&info.runtime_id);
            if let Some(why) = sim_trace::xctrace::refusal(tool.version(), runtime, default_set) {
                return Err(why);
            }
            let seconds = window.as_secs_f64().ceil() as u64;
            let called = wall_ms();
            let (summary, raw) = crate::xctrace::swiftui(&tool, &info.udid, pid, seconds, keep_trace)?;
            let mut result = ui_trace::result("instruments", &app, &summary, seconds as f64 * 1000.0, top, crate::xctrace::LIMITS);
            ui_trace::keep(crate::perf::host_store(), &info.udid, "xctrace", (called, wall_ms()), raw, &mut result);
            Ok(result)
        }
        other => Err(format!(
            "source `{other}` isn't one iOS has: `trace` (SwiftUI's own graph trace; the app is launched with ui_trace) or `instruments` (xctrace's SwiftUI template; a device in the default set)"
        )),
    }
}

static HANG_WATCHES: std::sync::LazyLock<crate::ios_hang::Watches> = std::sync::LazyLock::new(Default::default);

/// How long `sample` may take to capture a stalled main thread (a cold symbol cache can take 10 s).
const HANG_SAMPLE_DEADLINE: Duration = Duration::from_secs(30);

/// `hang_watch` (#184): `start` polls the app's main thread through libproc (microseconds a poll)
/// and, once it has been busy for `threshold_ms`, captures its stack with the host's `sample`;
/// `status` lists the events since `since`; `stop` ends the watch and answers its events.
fn hang_watch(s: &mut Session, p: &Value) -> Result<Value, String> {
    let udid = s.device(p)?.info().udid;
    let pid_param = || p.get("pid").and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok());
    match crate::ios_hang::action(p)? {
        crate::ios_hang::Action::Start { threshold_ms, interval } => {
            let pid = app_pid(&device_tree(&udid)?, p)?;
            let target = crate::ios_hang::Target { pid, bundle_id: str_param(p, "bundle_id").map(str::to_owned), threshold_ms };
            let read = Box::new(move || sim_coresim::procs::main_thread(pid).map(|t| (t.running, t.cpu_permille)));
            let capture = Box::new(move || {
                let out = crate::memtools::run("/usr/bin/sample", &[pid.to_string(), "1".into(), "10".into()], HANG_SAMPLE_DEADLINE)?;
                let main = sim_core::hang::main_thread_stack(&out.stdout);
                Ok(if main.is_empty() { out.stdout } else { main })
            });
            HANG_WATCHES.start(&udid, target, interval, read, capture)
        }
        crate::ios_hang::Action::Status { since } => {
            let pid = HANG_WATCHES.resolve(&udid, pid_param(), str_param(p, "bundle_id"))?;
            HANG_WATCHES.status(&udid, pid, since)
        }
        crate::ios_hang::Action::Stop => {
            let pid = HANG_WATCHES.resolve(&udid, pid_param(), str_param(p, "bundle_id"))?;
            HANG_WATCHES.stop(&udid, pid)
        }
    }
}

/// `mem_leaks`, `mem_heap`, `mem_vmmap`, `mem_history`: the host's tool on one app of the device,
/// within `timeout_s`.
fn mem_tool(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    use crate::memtools::{self, Tool};
    let tool = Tool::for_method(method).ok_or_else(|| format!("`{method}` isn't a memory tool"))?;
    let address = if tool == Tool::History { Some(memtools::address(need_str(p, "address")?)?) } else { None };
    let raw = opt_bool(p, "raw")?.unwrap_or(false);
    let deadline = mem_deadline(p);
    let pid = app_pid(&device_tree(&s.device(p)?.info().udid)?, p)?;
    let save = opt_bool(p, "save")?.unwrap_or(false);
    let udid = s.device(p)?.info().udid;
    let store = if save { Some(crate::perf::host_store()?) } else { None };
    let out = memtools::run(&tool.program(), &tool.args(pid, address.as_deref()), deadline)?;
    let mut result = memtools::finish(tool, pid, &out, raw)?;
    if let Some(address) = address {
        result["address"] = address.into();
    }
    if let Some(store) = store {
        let report = crate::mem_artifacts::Report {
            device: &udid,
            platform: sim_core::platform::Platform::Ios,
            app: str_param(p, "bundle_id"),
            tool: tool.name(),
            pid: i64::from(pid),
            text: &out.stdout,
        };
        result["artifact"] = crate::mem_artifacts::keep_report(&store, &report)?;
        // `leaks --outputGraph` prints no report (only where it wrote the graph), so the graph is a
        // second run: Xcode's memory graph of the same process.
        if tool == memtools::Tool::Leaks {
            match keep_memgraph(&store, &udid, pid, &report, deadline) {
                Ok(v) => result["memgraph"] = v,
                Err(e) => result["warnings"] = json!([format!("no .memgraph kept (the report is): {e}")]),
            }
        }
    }
    Ok(result)
}

/// Runs `leaks --outputGraph` on `pid` and keeps the `.memgraph` it wrote as a memory artifact.
fn keep_memgraph(
    store: &sim_core::perf::store::Store,
    udid: &str,
    pid: i32,
    report: &crate::mem_artifacts::Report<'_>,
    deadline: Duration,
) -> Result<Value, String> {
    let (id, path) = crate::mem_artifacts::memgraph_slot(store, udid)?;
    let args = vec![format!("--outputGraph={}", path.display()), "--noContent".to_owned(), pid.to_string()];
    // leaks exits 1 when it found leaks, having written the graph all the same.
    let kept = crate::memtools::run("/usr/bin/leaks", &args, deadline).and_then(|_| {
        if path.is_file() { crate::mem_artifacts::keep_memgraph(store, &id, report) } else { Err("leaks wrote no graph".into()) }
    });
    if kept.is_err() {
        crate::mem_artifacts::discard(store, udid, &id);
    }
    kept
}

/// Reboots the device with the shaper in its launchd environment, so every process (including
/// WebKit's networking extension and system daemons) is shaped by the device's profile.
fn boot_inject(device: &Device) -> Result<(), String> {
    if boot_injected(device) {
        return Ok(());
    }
    let env = shaper_env(device)?;
    if device.state() == DeviceState::Booted {
        shutdown_device(device)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while device.state() != DeviceState::Shutdown && std::time::Instant::now() < deadline {
            sleep(Duration::from_millis(200));
        }
    }
    boot(device, &sim_coresim::BootOptions { env: &env, jobs: &[] }, Budget::new(Instant::now(), Duration::from_secs(600)))
}

/// Runs one program with the shaper injected first (the device must be booted). A shaper the
/// runtime can't load (a library the runtime lacks) would stop every process the device starts
/// afterwards, `launchctl` too, so injection couldn't be undone without a reboot.
fn shaper_loads(device: &Device, env: &[(String, String)]) -> Result<(), String> {
    let out = device
        .exec_within("launchctl", &["getenv".to_owned(), "SIMEE_NETSHAPE".to_owned()], env, crate::launchd_env::TIMEOUT)
        .map_err(err)?;
    match crate::launchd_env::dyld_failure(&out.stderr) {
        Some(line) => Err(format!("the network shaper doesn't load on this device's runtime: {}", line.trim())),
        None => Ok(()),
    }
}

/// One step of `network_shape`, in the order [`shape_steps`] gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShapeStep {
    /// Check the shaper loads on the device's runtime ([`shaper_loads`]).
    Preflight,
    WriteProfile,
    /// Start the shaping proxy and point the device at it.
    Proxy,
    /// Inject the shaper (`launchd` or `boot`).
    Inject,
}

/// `network_shape`'s steps for `inject_mode` ("none", "launchd" or "boot"), with or without the
/// proxy, on a booted device or not. The preflight comes first, so a shaper the runtime can't load
/// is refused before the profile, proxy or injection changes. It runs only on a booted device:
/// programs run only there, and a shut-down device given "boot" is booted with the shaper.
fn shape_steps(inject_mode: &str, proxy: bool, booted: bool) -> Vec<ShapeStep> {
    let inject = inject_mode != "none";
    let mut steps = Vec::with_capacity(4);
    if inject && booted {
        steps.push(ShapeStep::Preflight);
    }
    steps.push(ShapeStep::WriteProfile);
    if proxy {
        steps.push(ShapeStep::Proxy);
    }
    if inject {
        steps.push(ShapeStep::Inject);
    }
    steps
}

/// The network shaper in launchd's `DYLD_INSERT_LIBRARIES`: any build of it.
const SHAPER: crate::launchd_env::Library = crate::launchd_env::Library { what: "the network shaper", owned: sim_netshape::DYLIB };

/// Sets or removes device-wide socket-shaper injection for processes started from now on: the
/// shaper's entry in launchd's `DYLD_INSERT_LIBRARIES` and `SIMEE_NETSHAPE`, keeping every other
/// inserted library (the camera's and CarPlay's shims), under the device's
/// [`crate::launchd_env::hold`].
fn device_inject(device: &Device, on: bool) -> Result<(), String> {
    let mut launchctl =
        |args: &[String], env: &[(String, String)]| crate::launchctl_helper::run(device, args, env, crate::launchd_env::TIMEOUT);
    let udid = device.info().udid;
    let data = device.data_path();
    let data_dir = Path::new(&data);
    if on {
        let dylib = sim_netshape::dylib(shaper_sdk(device)?)?;
        let profile = sim_netshape::profile_path(&udid).display().to_string();
        crate::launchd_env::locked(&udid, data_dir, || {
            crate::launchd_env::insert(&mut launchctl, SHAPER, &dylib.display().to_string(), &[(sim_netshape::PROFILE_ENV, &profile)])
        })?;
    } else {
        crate::launchd_env::locked(&udid, data_dir, || crate::launchd_env::remove(&mut launchctl, SHAPER, &[sim_netshape::PROFILE_ENV]))?;
    }
    Ok(())
}

/// Running audio taps, keyed by capture id (`mute-<udid>` for mutes).
static CAPTURES: std::sync::Mutex<Option<std::collections::HashMap<String, sim_audio::Capture>>> = std::sync::Mutex::new(None);
static NEXT_CAPTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn with_captures<T>(f: impl FnOnce(&mut std::collections::HashMap<String, sim_audio::Capture>) -> T) -> T {
    let mut guard = CAPTURES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Default::default))
}

/// How many device sets a session keeps a connection (or a preferences backend) for (#409): the
/// ones used last. A farm works in a few; a long-lived server asked about many more reconnects to
/// one it let go of.
pub(crate) const MAX_SETS: usize = 8;

/// Something kept per device set (`None`: the default set) for the [`MAX_SETS`] sets used last.
pub(crate) struct PerSet<T>(Vec<(Option<String>, T)>);

impl<T> Default for PerSet<T> {
    fn default() -> PerSet<T> {
        PerSet(Vec::new())
    }
}

impl<T> PerSet<T> {
    /// `set`'s, made by `make` when it isn't kept; the set used longest ago is let go of first.
    pub(crate) fn get_or_try(&mut self, set: &Option<String>, make: impl FnOnce() -> Result<T, String>) -> Result<&mut T, String> {
        match self.0.iter().position(|(s, _)| s == set) {
            // The most recently used set is last.
            Some(i) => {
                let entry = self.0.remove(i);
                self.0.push(entry);
            }
            None => {
                let made = make()?;
                if self.0.len() >= MAX_SETS {
                    self.0.remove(0);
                }
                self.0.push((set.clone(), made));
            }
        }
        Ok(&mut self.0.last_mut().expect("just pushed").1)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// One simulator service connection, created on first use.
pub struct Session {
    /// A connection per device set used (`None`: the default set), each made on first use.
    ctxs: PerSet<Context>,
    /// The device set of the call in hand ([`Session::use_set`]), or why it can't be used.
    set: Result<Option<String>, String>,
    open: Opener,
}

/// Connects to the simulator service on a device set (`None`: the default set): [`service`], or a
/// test's fake. Input workers and boot threads connect with their session's.
pub(crate) type Opener = Arc<dyn Fn(Option<&str>) -> Result<Context, String> + Send + Sync>;

/// The simulator service on `set`.
fn service(set: Option<&str>) -> Result<Context, String> {
    Context::open(set).map_err(|e| e.to_string())
}

impl Default for Session {
    fn default() -> Session {
        Session::with_opener(Arc::new(service))
    }
}

impl Session {
    /// A session that connects through `open`.
    pub(crate) fn with_opener(open: Opener) -> Session {
        Session { ctxs: PerSet::default(), set: Ok(None), open }
    }

    /// The device set the next calls use (#409): a path, `None` for the default set, or why the
    /// call's set can't be used (each method that connects fails with it).
    pub(crate) fn use_set(&mut self, set: Result<Option<String>, String>) {
        self.set = set;
    }

    /// The device set of the call in hand.
    pub(crate) fn set(&self) -> Result<Option<String>, String> {
        self.set.clone()
    }

    /// How this session connects, for a thread of the call's own.
    pub(crate) fn opener(&self) -> Opener {
        self.open.clone()
    }

    fn ctx(&mut self) -> Result<&Context, String> {
        let set = self.set.clone()?;
        let open = &self.open;
        self.ctxs.get_or_try(&set, || open(set.as_deref())).map(|ctx| &*ctx)
    }

    fn device(&mut self, p: &Value) -> Result<Device, String> {
        let q = str_param(p, "device").unwrap_or("booted");
        self.ctx()?.device(q).map_err(|e| e.to_string())
    }

    /// The UDID the `device` parameter names: as given when it is one (no lookup), else resolved.
    /// The key `wait_idle` reads an input's stamp by (#2738).
    pub(crate) fn udid(&mut self, p: &Value) -> Result<String, String> {
        let q = str_param(p, "device").unwrap_or("booted");
        if sim_core::device::is_udid(q) {
            return Ok(q.to_ascii_uppercase());
        }
        self.ctx()?.resolve(q).map(|(_, info)| info.udid).map_err(|e| e.to_string())
    }
}

/// From now on, this process's HID sends report when they have left, for [`flush_input`]. Only
/// a process that exits after its input asks (an in-process CLI command): a server never waits.
pub fn track_input() {
    sim_coresim::track_sends();
}

/// Waits up to `timeout` for the HID messages sent since [`track_input`] to leave this process;
/// whether they all did.
pub fn flush_input(timeout: Duration) -> bool {
    sim_coresim::wait_sent(timeout)
}

/// How long `tap` holds the touch without `hold_ms`. UIKit and SwiftUI buttons, WKWebView links
/// and table rows recognized 20 of 20 taps at every hold from 0 ms (down and up sent back to back,
/// as idb does) to 30 ms, quiet and with 32 busy processes on the host (docs/benchmarks.md
/// "iOS input defaults"); 10 ms keeps a margin over that floor while a tap stays one display frame.
pub const TAP_HOLD: Duration = Duration::from_millis(10);
/// How long `home` and `lock` hold without `hold_ms` on an iPhone or iPad ([`button_hold`]): both
/// were recognized 20 of 20 times at every hold from 0 ms to 30 ms, quiet and loaded
/// (docs/benchmarks.md "iOS input defaults").
pub const BUTTON_HOLD: Duration = Duration::from_millis(10);
/// The hold before `BUTTON_HOLD` was measured, kept where it wasn't: the other buttons (side, Siri,
/// Apple Pay, Action, volume), the Siri Remote's keys on Apple TV, the Apple Watch's buttons, and a
/// device whose form factor isn't known.
const UNMEASURED_BUTTON_HOLD: Duration = Duration::from_millis(80);

/// How long `button` holds without `hold_ms` on a device of `form_factor`.
fn button_hold(button: Button, form_factor: Option<FormFactor>) -> Duration {
    match (button, form_factor) {
        (Button::Home | Button::Lock, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)) => BUTTON_HOLD,
        _ => UNMEASURED_BUTTON_HOLD,
    }
}
/// The time between key reports when typing or pressing a key, sent against deadlines from the
/// first. A 41-character mixed-case string with punctuation typed the same, autocorrected the same,
/// 10 of 10 times at every gap from 1 ms to 5 ms, quiet and loaded; at 0 ms one run in 10 lost
/// keys (docs/benchmarks.md "iOS input defaults").
pub const KEY_GAP: Duration = Duration::from_millis(3);

/// The methods that send input, each run on its device's input worker.
const INPUT_METHODS: &[&str] = &[
    "tap",
    "swipe",
    "scroll",
    "pinch",
    "multi_touch",
    "drag_path",
    "drag_and_drop",
    "touch",
    "rotary",
    "watch_gesture",
    "remote_swipe",
    "button",
    "type",
    "select",
    "key",
    "pointer",
    "stylus",
    "vision",
    "repair_input",
];

/// One input worker per device (by UDID), shared by every API connection. A worker keeps its
/// device's HID client and display between calls (the service's objects stay on the thread that
/// made them), runs that device's input in order (main-display `screen` and `screenshot` calls
/// too, so a capture follows the input sent before it), and lets go after five idle minutes.
static INPUT: Workers<String, Input> = Workers::new("simee-input", Duration::from_secs(300));

/// A device's input connection, owned by its worker thread: the device, a watch on its state, and
/// the HID client and main display, reused while the device stays in the same boot.
#[derive(Default)]
struct Input {
    /// The device set the device is in (#409) and how to connect to it: the calling session's.
    set: Option<String>,
    open: Option<Opener>,
    ctx: Option<Context>,
    device: Option<Device>,
    /// State changes the watch has seen.
    changes: Arc<AtomicU64>,
    watch: Option<StateWatch>,
    hid: Reuse<BootKey, Hid>,
    screens: Reuse<BootKey, Screens>,
    /// The buttons `pointer` holds (and where the pointer is while it holds one) in this boot: the
    /// moves of a drag start there instead of being homed.
    pointer: HeldPointer,
    /// The device's pointer mark, locked, while `pointer` holds a button in the boot it was taken
    /// in: no other simee process moves the pointer until this one lets go ([`PointerMark`]). Let
    /// go on `up`, a failure, a new boot, `shutdown`, `erase` or `delete`, or when the idle worker
    /// lets go (the mark still says held then, so the next call lets go of the button).
    held_mark: Option<pointer_mark::Kept>,
    /// An iPhone Duo's hinge relay (`fold {continuous: true}`): started on first use, kept for the
    /// boot, and ended (its program with it) on `shutdown`, `erase` or `delete`, on a failure, or
    /// when the idle worker lets go.
    hinge: Reuse<BootKey, sim_coresim::HingeRelay>,
    /// The last read of the device's `dtuhidd` flag (#1177), reused for a couple of seconds.
    dtuhidd: sim_core::dtuhidd::Probe,
    /// Whether the call in hand asked to repair a `dtuhidd` switch before its input (`repair`).
    repair: bool,
    /// The button the call in hand presses (`button`), so a repair can be refused before it.
    pressing: Option<Button>,
    /// Whether the call in hand's touches and keys go through `dtuhidd` (#2741): set by
    /// [`Input::guard`], applied to the HID client by [`Input::try_run`].
    via_dtuhidd: bool,
    /// The last time `dtuhidd` couldn't be reached, so input is refused at once for a while
    /// instead of waiting about 20 s on every call (#2741).
    dtuhidd_down: sim_core::dtuhidd::Outage,
}

/// A device's built-in displays, kept by its input worker: the main one and an iPhone Duo's inner
/// one.
struct Screens {
    main: Display,
    inner: Option<Display>,
    /// Each one's framebuffer size once read (main, inner), with the [`Epoch`] it was read at: our own rotations and the
    /// interface orientation, which a rotation by another process (the desktop, Simulator.app) moves.
    /// Reading it fetches the surface through a remote proxy (~0.15 ms, most of a `screen` call);
    /// a port keeps its surface's size for the boot (rotating turns the picture, not the surface:
    /// 1206x2622 in all four orientations on an iPhone 17 Pro, iOS 27.2), and these displays are
    /// found again, `updateIOPorts` and all, in every new boot.
    sizes: [std::cell::Cell<Option<SizeAt>>; 2],
    /// Each one's own pixels per point (main, inner) once read ([`Display::scale`]): a screen's
    /// mode stays put for the boot, so it is read once, on the first input to it.
    scales: [std::cell::OnceCell<Option<f64>>; 2],
    /// The last screenshot of each (#114): answered again while the surface's seed (or, where the
    /// seed ticks on a still screen, its contents' hash) stays the same. Kept for this boot only,
    /// beside the displays, and dropped with them; shared with the caller, which encodes a miss off
    /// the worker and stores it.
    shots: Shots,
}

/// The screenshot cache's key: which built-in screen (0 main, 1 inner), the format, and the turn
/// that shows it upright (a kept image is of the screen as it faced then).
type ShotKey = (usize, &'static str, Rotation);
type Shots = Arc<std::sync::Mutex<ShotCache<ShotKey>>>;

/// A framebuffer size (width, height) and the [`Epoch`] it was read at.
type SizeAt = (Epoch, (u32, u32));

/// Rotations and folds this process has sent, on any device: a framebuffer size read before one
/// is read again.
static TURNS: AtomicU64 = AtomicU64::new(0);

/// A screen a touch lands on: its framebuffer's size as stored (the panel), the screen ID whose
/// digitizer takes it (`None`: the main digitizer, as before), and how far the panel turns to show
/// upright ([`upright_turn`]), the turn a screenshot takes.
#[derive(Clone, Copy, Debug)]
struct Touched {
    raw: (u32, u32),
    /// The interface orientation the screen showed when this was read: with the rotations this
    /// process sent, what the pointer's kept position was made under.
    ui: Option<Orientation>,
    id: Option<u32>,
    turn: Rotation,
    /// The screen's own pixels per point, where its display says ([`Screens::scale`]): `None`
    /// takes the main screen's ([`Hid::scale`]).
    scale: Option<f64>,
}

impl Touched {
    /// The same screen taking the panel's own pixels: `panel: true` on an input method.
    fn facing(self, panel: bool) -> Self {
        if panel { Self { turn: Rotation::Deg0, ..self } } else { self }
    }

    /// The size its points are given in: the upright screen's, as a screenshot is (#943).
    fn size(&self) -> Size {
        let (w, h) = self.turn.turned(self.raw);
        Size::new(f64::from(w), f64::from(h))
    }

    /// A point of the upright screen, normalized on the panel the digitizer reports in, and the
    /// panel edge a drag from the upright screen's `edge` starts on (#943).
    fn on_panel(&self, p: Point, edge: Option<ScreenEdge>) -> (Point, Option<ScreenEdge>) {
        let (x, y) = self.turn.upright_to_panel((p.x, p.y), self.raw);
        let raw = Size::new(f64::from(self.raw.0), f64::from(self.raw.1));
        (raw.normalize(Point::new(x, y)), edge.map(|e| self.turn.panel_edge(e)))
    }
}

/// A second built-in screen counts as an iPhone Duo's inner screen only on that device type (as
/// the desktop decides), so no other device's touches change path.
fn inner_for<T>(device_type_id: &str, second: Option<T>) -> Option<T> {
    second.filter(|_| duo::folds(device_type_id))
}

impl Screens {
    fn open(device: &Device) -> Result<Self, String> {
        let (main, inner) = device.builtin_displays().map_err(err)?;
        Ok(Self {
            main,
            inner: inner_for(&device.info().device_type_id, inner),
            sizes: Default::default(),
            scales: Default::default(),
            shots: Shots::default(),
        })
    }

    /// The PNG screenshot of `display`, one of these, turned upright by `turn`: the kept one while
    /// its surface still shows it, else the frame to encode (as stored, before the turn), with the
    /// cache to store the encoded bytes in.
    fn shot(&self, display: &Display, turn: Rotation) -> Result<(Lookup<ShotKey>, Shots), String> {
        let key = (usize::from(!std::ptr::eq(display, &self.main)), "png", turn);
        let turns = TURNS.load(Ordering::Acquire);
        let found = self.shots.lock().unwrap_or_else(std::sync::PoisonError::into_inner).lookup(key, turns, &mut Surfaced(display))?;
        Ok((found, self.shots.clone()))
    }

    /// The framebuffer size of `display`, one of these: read once, then kept until a rotation or
    /// fold ([`TURNS`]) or a change of interface orientation, whoever made it. A display with no surface yet is an error, and nothing is kept.
    fn size(&self, display: &Display) -> Result<(u32, u32), String> {
        self.size_under(display, display.ui_orientation())
    }

    /// The pixels per point of `display`, one of these ([`Display::scale`]): read once, then kept.
    fn scale(&self, display: &Display) -> Option<f64> {
        *self.scales[usize::from(!std::ptr::eq(display, &self.main))].get_or_init(|| display.scale())
    }

    /// [`Screens::size`] with the interface orientation `ui` the caller just read.
    fn size_under(&self, display: &Display, ui: Option<Orientation>) -> Result<(u32, u32), String> {
        let slot = &self.sizes[usize::from(!std::ptr::eq(display, &self.main))];
        let epoch = Epoch::new(TURNS.load(Ordering::Acquire), ui);
        if let Some((at, size)) = slot.get()
            && at == epoch
        {
            return Ok(size);
        }
        let size = display.size().map_err(err)?;
        slot.set(Some((epoch, size)));
        Ok(size)
    }

    /// The display `which` names and, on a device with two built-in screens, the screen ID of its
    /// digitizer: the main digitizer follows SpringBoard's primary screen there, so an iPhone Duo's
    /// touches name their screen. The screen in use is the main one unless the device has a second
    /// (the iPhone Duo's inner screen) and only that one is lit ([`duo::active`]).
    fn pick(&self, which: duo::Display) -> Result<(&Display, Option<u32>), String> {
        fn addressed(d: &Display) -> Result<(&Display, Option<u32>), String> {
            d.screen_id().map(|id| (d, Some(id))).ok_or_else(|| "the simulator service doesn't say the screen's ID".into())
        }
        let screen = match (which, &self.inner) {
            (duo::Display::CarPlay, _) => return Err("the CarPlay screen isn't a built-in one".into()),
            (_, None) if which == duo::Display::Builtin(duo::Screen::Inner) => {
                return Err("display=inner is an iPhone Duo's inner screen; this device has one built-in screen".into());
            }
            (_, None) => return Ok((&self.main, None)),
            (duo::Display::Builtin(screen), Some(_)) => screen,
            (duo::Display::Active, Some(inner)) => duo::active(self.main.lit(), inner.lit()),
        };
        match (screen, &self.inner) {
            (duo::Screen::Inner, Some(inner)) => addressed(inner),
            _ => addressed(&self.main),
        }
    }
}

impl Input {
    /// Connects through `open` on `set` from now on: the calling session's. A worker that held a
    /// device of another set (the same UDID asked for in the wrong set, say) lets go of everything.
    fn on_set(&mut self, set: Option<String>, open: Opener) {
        if self.set != set {
            *self = Input { set, ..Input::default() };
        }
        self.open = Some(open);
    }

    /// Runs `send` with the device's HID client and, when `screen` is set, its main screen
    /// ([`Touched`]). Both are reused until the device's state changes (a reboot) and dropped, with
    /// the device, on any failure; a device whose boots can't be told apart connects on every call,
    /// as before.
    fn run<R>(&mut self, udid: &str, screen: bool, send: impl FnOnce(&Hid, Option<Touched>) -> Result<R, String>) -> Result<R, String> {
        let main = screen.then_some(duo::Display::Builtin(duo::Screen::Outer));
        self.run_on(udid, main, false, send)
    }

    /// [`Input::run`] on the built-in screen `screen` names: `send` gets its size, digitizer and
    /// upright turn (none with `panel`, which doesn't read the interface orientation, #948).
    fn run_on<R>(
        &mut self,
        udid: &str,
        screen: Option<duo::Display>,
        panel: bool,
        send: impl FnOnce(&Hid, Option<Touched>) -> Result<R, String>,
    ) -> Result<R, String> {
        let result = self.guard(udid).and_then(|()| self.try_run(udid, screen, panel, send));
        if result.is_err() {
            self.device = None;
            self.watch = None;
        }
        result
    }

    /// Reads the device's `dtuhidd` flag (at most once per [`sim_core::dtuhidd::CHECK_INTERVAL`])
    /// and, while it is set, routes input as [`sim_core::dtuhidd::route`] says (#2741): what
    /// `dtuhidd` carries goes through it and the rest is refused; or repairs first when the call
    /// asked (#1177). With the flag set, the legacy HID services simee's input goes through are
    /// disconnected and touches and keys vanish while every call reports success (buttons too,
    /// once a `dtuhidd` client has connected). A `dtuhidd` that couldn't be reached refuses at
    /// once for [`sim_core::dtuhidd::OUTAGE_RETRY`].
    fn guard(&mut self, udid: &str) -> Result<(), String> {
        use sim_core::dtuhidd::{self, Decision};
        let now = Instant::now();
        let active = match self.dtuhidd.cached(now) {
            Some(active) => Some(active),
            None => {
                let Self { set, open, ctx, device, changes, watch, dtuhidd: probe, .. } = self;
                let (device, _) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
                // An older CoreSimulator has no such state to read: nothing switches its input.
                let read = device.notification_state(dtuhidd::ACTIVE).ok().map(dtuhidd::is_active);
                if let Some(active) = read {
                    probe.record(now, active);
                }
                read
            }
        };
        let decision = dtuhidd::decide(active, self.repair);
        self.via_dtuhidd = decision == Decision::Dtuhidd;
        match decision {
            Decision::Send => Ok(()),
            Decision::Dtuhidd => {
                let Self { set, open, ctx, device, changes, watch, dtuhidd_down, .. } = self;
                let (_, boot) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
                match dtuhidd_down.cached(now, boot) {
                    Some(why) => Err(dtuhidd::blocked(udid, &dtuhidd::outage_reason(why))),
                    None => Ok(()),
                }
            }
            // Repaired, but switched again at once (Device Hub may re-post it): send through
            // dtuhidd rather than into the path that drops input.
            Decision::Repair => {
                // A press the legacy path refuses (Siri, #3130) is refused before the restart.
                if let Some(button) = self.pressing {
                    let Self { set, open, ctx, device, changes, watch, .. } = self;
                    let (device, _) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
                    let info = device.info();
                    if let Some(why) = dtuhidd::refuse_before_repair(decision, Some(button), info.form_factor, &info.runtime_id) {
                        return Err(why);
                    }
                }
                if let (_, Some(true), _) = self.repair(udid)? {
                    self.via_dtuhidd = true;
                }
                Ok(())
            }
        }
    }

    /// Brings the legacy HID path back ([`repair_input`]) and reports the flag before and after.
    /// The HID client is made again on the next input: the one kept was `backboardd`'s old one.
    fn repair_input(&mut self, udid: &str) -> Result<Value, String> {
        use sim_core::dtuhidd;
        let (before, after, elapsed) = self.repair(udid)?;
        Ok(json!({
            "before": dtuhidd::status(before),
            "after": dtuhidd::status(after),
            "elapsed_ms": elapsed.as_millis() as u64,
        }))
    }

    /// [`repair_input`]'s work: the flag before and after, and how long it took.
    fn repair(&mut self, udid: &str) -> Result<(Option<bool>, Option<bool>, Duration), String> {
        use sim_core::dtuhidd;
        let started = Instant::now();
        let Self { set, open, ctx, device, changes, watch, .. } = self;
        let (device, _) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
        let read = |d: &Device| d.notification_state(dtuhidd::ACTIVE).ok().map(dtuhidd::is_active);
        let before = read(device);
        let result = repair_input(device);
        let after = read(device);
        self.hid.clear();
        self.dtuhidd.forget();
        self.dtuhidd_down.forget();
        result?;
        Ok((before, after, started.elapsed()))
    }

    /// Moves an iPhone Duo's hinge to `angle` through its relay ([`crate::duo::relay`]), started
    /// on first use in this boot; the whole degrees sent. The relay and the device are dropped on
    /// failure, as in [`Input::run`].
    fn hinge(&mut self, udid: &str, angle: f64) -> Result<u32, String> {
        self.relay(udid, |relay| relay.set(angle).map_err(err))
    }

    /// Runs `steps` through the device's hinge relay ([`Input::hinge`]'s), in order: an
    /// orientation, an angle, or a wait (#3055).
    fn relay_steps(&mut self, udid: &str, steps: &[duo::RelayStep]) -> Result<(), String> {
        self.relay(udid, |relay| {
            steps.iter().try_for_each(|step| match *step {
                duo::RelayStep::Orient(o) => relay.orient(o).map_err(err),
                duo::RelayStep::Angle(a) => relay.set(a).map(drop).map_err(err),
                duo::RelayStep::Wait(d) => {
                    sleep(d);
                    Ok(())
                }
            })
        })
    }

    /// `use_it` on the device's hinge relay, started on first use in this boot.
    fn relay<T>(&mut self, udid: &str, use_it: impl FnOnce(&sim_coresim::HingeRelay) -> Result<T, String>) -> Result<T, String> {
        let Self { set, open, ctx, device, changes, watch, hinge, .. } = self;
        let result = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)
            .and_then(|(device, key)| hinge.with(key, || crate::duo::relay(device), use_it));
        if result.is_err() {
            self.device = None;
            self.watch = None;
        }
        result
    }

    /// The CarPlay screen's size on the device's runtime ([`sim_core::carplay::plan`]).
    fn carplay_screen(&mut self, udid: &str) -> Result<Size, String> {
        let Self { set, open, ctx, device, changes, watch, .. } = self;
        let (device, _) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
        sim_core::carplay::plan(&device.info().runtime_id).map(carplay_screen)
    }

    /// The key of the device's current boot (none when its boots can't be told apart); the device
    /// is dropped on failure, as in [`Input::run`].
    fn boot(&mut self, udid: &str) -> Result<Option<BootKey>, String> {
        let Self { set, open, ctx, device, changes, watch, .. } = self;
        let result = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid).map(|(_, key)| key);
        match result {
            Ok(key) => pointer_mark::Kept::drop_stale(&mut self.held_mark, key),
            Err(_) => {
                self.device = None;
                self.watch = None;
            }
        }
        result
    }

    /// The device's boot by when it began alone ([`vision_boot`]): a key that stays the same for a
    /// worker made again in the same boot.
    fn lasting_boot(&mut self, udid: &str) -> Result<Option<BootKey>, String> {
        let Self { set, open, ctx, device, changes, watch, .. } = self;
        let result = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)
            .map(|(device, _)| vision_boot(device.state() == DeviceState::Booted, device.last_booted_at()));
        if result.is_err() {
            self.device = None;
            self.watch = None;
        }
        result
    }

    /// Runs `with` on the built-in display `which` names (and the screens it is one of), reused like
    /// the HID client (and dropped, with the device, on any failure).
    fn display<R>(
        &mut self,
        udid: &str,
        which: duo::Display,
        with: impl FnOnce(&Screens, &Display, &Device) -> Result<R, String>,
    ) -> Result<R, String> {
        let result = self.try_display(udid, which, with);
        if result.is_err() {
            self.device = None;
            self.watch = None;
        }
        result
    }

    fn try_display<R>(
        &mut self,
        udid: &str,
        which: duo::Display,
        with: impl FnOnce(&Screens, &Display, &Device) -> Result<R, String>,
    ) -> Result<R, String> {
        let Self { set, open, ctx, device, changes, watch, screens, .. } = self;
        let (device, key) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
        screens.with(key, || Screens::open(device), |s| with(s, s.pick(which)?.0, device))
    }

    fn try_run<R>(
        &mut self,
        udid: &str,
        screen: Option<duo::Display>,
        panel: bool,
        send: impl FnOnce(&Hid, Option<Touched>) -> Result<R, String>,
    ) -> Result<R, String> {
        let Self { set, open, ctx, device, changes, watch, hid, screens, held_mark, via_dtuhidd, dtuhidd_down, .. } = self;
        let (device, key) = connect(ctx, || connect_on(open.as_ref(), set.as_deref()), device, changes, watch, udid)?;
        pointer_mark::Kept::drop_stale(held_mark, key);
        let at = match screen {
            Some(which) => Some(screens.with(
                key,
                || Screens::open(device),
                |s| {
                    let (display, id) = s.pick(which)?;
                    // Panel input reads no interface orientation (#948): its points are the framebuffer's own.
                    let ui = if panel { None } else { display.ui_orientation() };
                    let raw = s.size_under(display, ui)?;
                    let turn = sim_core::pointing::input_turn(panel, || upright_turn_under(device, raw, ui));
                    Ok(Touched { raw, ui, id, turn, scale: s.scale(display) })
                },
            )?),
            None => None,
        };
        let via_dtuhidd = *via_dtuhidd;
        hid.with(
            key,
            || device.hid().map_err(err),
            |hid| {
                // The switch disconnected the legacy services: input goes through dtuhidd, or is
                // refused with the way to repair (#2741).
                hid.use_dtuhidd(via_dtuhidd);
                let result = send(hid, at);
                match (&result, hid.take_refusal()) {
                    (Err(_), Some(sim_coresim::Refusal::Unreachable(why))) => {
                        dtuhidd_down.record(Instant::now(), key, why.clone());
                        Err(sim_core::dtuhidd::blocked(udid, &why))
                    }
                    (Err(_), Some(sim_coresim::Refusal::NotCarried(why))) => Err(sim_core::dtuhidd::blocked(udid, &why)),
                    _ => result,
                }
            },
        )
    }
}

/// An in-device `notifyutil` waiting for SpringBoard's start notification
/// ([`sim_core::dtuhidd::SPRINGBOARD_STARTED`]); started before a restart so the post isn't
/// missed, and killed if the wait stops early.
struct SpringBoardWatch(Option<(i32, std::sync::mpsc::Receiver<()>)>);

impl SpringBoardWatch {
    fn start(device: &Device) -> Result<Self, String> {
        let args = ["-1".to_owned(), sim_core::dtuhidd::SPRINGBOARD_STARTED.to_owned()];
        let (pid, mut reader) = device.exec_stream("notifyutil", &args, &[]).map_err(err)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
            let _ = tx.send(());
        });
        // notifyutil registers for the notification as it starts; give it that moment.
        sleep(Duration::from_millis(300));
        Ok(Self(Some((pid, rx))))
    }

    /// Waits for the notification (at most [`sim_core::dtuhidd::REPAIR_TIMEOUT`]), then
    /// [`sim_core::dtuhidd::REPAIR_SETTLE`] so the next touch isn't lost; `what` was restarted.
    fn settle(mut self, what: &str) -> Result<(), String> {
        use sim_core::dtuhidd::{REPAIR_SETTLE, REPAIR_TIMEOUT};
        if let Some((pid, rx)) = self.0.take()
            && rx.recv_timeout(REPAIR_TIMEOUT).is_err()
        {
            sim_coresim::procs::signal(pid, 9).ok(); // SIGKILL
            let secs = REPAIR_TIMEOUT.as_secs();
            return Err(format!("{what} was restarted, but SpringBoard didn't say it had started within {secs} s"));
        }
        sleep(REPAIR_SETTLE);
        Ok(())
    }
}

impl Drop for SpringBoardWatch {
    fn drop(&mut self) {
        if let Some((pid, _)) = self.0.take() {
            sim_coresim::procs::signal(pid, 9).ok(); // SIGKILL
        }
    }
}

/// Repairs a device whose input switched to `dtuhidd` ([`sim_core::dtuhidd::REPAIR`]): clears and
/// posts the flag, restarts `backboardd` (SpringBoard restarts with it) and waits for SpringBoard
/// to say it has started, so the next touch isn't lost.
fn repair_input(device: &Device) -> Result<(), String> {
    use sim_core::dtuhidd::{self, Step};
    let mut started = None;
    for step in dtuhidd::REPAIR {
        match step {
            Step::Clear => device.set_notification_state(dtuhidd::ACTIVE, 0).map_err(err)?,
            Step::Post => device.post_notification(dtuhidd::ACTIVE).map_err(err)?,
            Step::Watch => started = Some(SpringBoardWatch::start(device)?),
            Step::Restart => {
                device.exec_within("launchctl", &dtuhidd::restart_args(), &[], Duration::from_secs(10)).map_err(err)?;
            }
            Step::Settle => match started.take() {
                Some(watch) => watch.settle("backboardd")?,
                None => sleep(dtuhidd::REPAIR_SETTLE),
            },
        }
    }
    Ok(())
}

/// `drag_and_drop`'s `icon_drags` (#1841): puts the icon drag shim ([`crate::icon_drag_shim`]) into
/// the device, or takes it out, holding the device's launchd environment lock, and restarts
/// SpringBoard when that changed launchd's environment (so SpringBoard starts with it, or without
/// it), waiting until SpringBoard says it has started.
fn icon_drags(device: &Device, on: bool) -> Result<(), String> {
    use crate::icon_drag_shim as shim;
    let data = device.data_path();
    let data = Path::new(&data);
    let staged = if on {
        let built = sim_netshape::c_dylib(shaper_sdk(device)?, shim::BUILD_NAME, shim::SOURCE, shim::BUILD_FLAGS)?;
        Some(shim::stage(data, &built)?)
    } else {
        None
    };
    let mut launchctl =
        |args: &[String], env: &[(String, String)]| crate::launchctl_helper::run(device, args, env, crate::launchd_env::TIMEOUT);
    let changed = crate::launchd_env::locked(&device.info().udid, data, || shim::set(&mut launchctl, data, staged.as_deref()))?;
    if !changed {
        return Ok(());
    }
    let watch = SpringBoardWatch::start(device)?;
    let args = ["kickstart".to_owned(), "-k".to_owned(), "system/com.apple.SpringBoard".to_owned()];
    device.exec_within("launchctl", &args, &[], Duration::from_secs(10)).map_err(err)?;
    watch.settle("SpringBoard")
}

/// A worker's connection: through its session's `open` on `set`, else to the service.
fn connect_on(open: Option<&Opener>, set: Option<&str>) -> Result<Context, String> {
    match open {
        Some(open) => open(set),
        None => service(set),
    }
}

/// The worker's device (found and watched on first use) and the key its connections are reused
/// under.
fn connect<'a>(
    ctx: &'a mut Option<Context>,
    open: impl FnOnce() -> Result<Context, String>,
    device: &'a mut Option<Device>,
    changes: &Arc<AtomicU64>,
    watch: &mut Option<StateWatch>,
    udid: &str,
) -> Result<(&'a Device, Option<BootKey>), String> {
    let ctx = match ctx {
        Some(ctx) => ctx,
        None => ctx.insert(open()?),
    };
    let device = match device {
        Some(device) => device,
        None => {
            let found = ctx.device(udid).map_err(err)?;
            let seen = changes.clone();
            *watch = found
                .watch_state(move || {
                    seen.fetch_add(1, Ordering::Release);
                })
                .ok();
            device.insert(found)
        }
    };
    let changes = watch.as_ref().map(|_| changes.load(Ordering::Acquire));
    let key = BootKey::of(device.state() == DeviceState::Booted, changes, device.last_booted_at());
    Ok((device, key))
}

/// Runs `with` on the built-in display `which` names on the device's input worker, which keeps the
/// displays between calls (and orders a capture after the input sent before it).
fn on_display<R: Send + 'static>(
    s: &mut Session,
    p: &Value,
    which: duo::Display,
    with: impl FnOnce(&Screens, &Display, &Device) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    let (set, open) = (s.set()?, s.opener());
    let udid = s.udid(p)?;
    let result = INPUT.run(&udid.clone(), move |input| {
        input.on_set(set, open);
        sim_coresim::autoreleasepool(|| input.display(&udid, which, with))
    })?;
    result.map_err(|e| as_typed(e, p))
}

/// An error about the device the `device` parameter names, with the UDID as the caller typed it
/// (workers look devices up by the uppercased UDID).
fn as_typed(error: String, p: &Value) -> String {
    match str_param(p, "device") {
        Some(q) if sim_core::device::is_udid(q) && q != q.to_ascii_uppercase() => {
            error.replace(&format!("`{}`", q.to_ascii_uppercase()), &format!("`{q}`"))
        }
        _ => error,
    }
}

/// The `display` a method names: its size, or a capture. Built-in displays go through the
/// device's worker; the CarPlay screen is looked up per call (attaching it isn't a new boot).
/// `screen`'s size: a built-in screen's upright, as its screenshot is and its touches take it
/// (#943), or with `panel` the framebuffer's as stored; CarPlay's display never turns.
fn screen_size(s: &mut Session, p: &Value) -> Result<(u32, u32), String> {
    let panel = opt_panel(p)?;
    match display(p)? {
        duo::Display::CarPlay => s.device(p)?.external_display().and_then(|d| d.size()).map_err(err),
        which => on_display(s, p, which, move |screens, d, device| {
            let raw = screens.size(d)?;
            Ok(if panel { raw } else { upright_turn(device, d, raw).turned(raw) })
        }),
    }
}

/// `safe_area` (#190): the main screen's safe area and cutout for the interface's orientation now.
/// iOS computes a full-screen app's insets inside an app's scene, where no host process reaches,
/// so this answers with what iOS reported for the device type on a booted simulator
/// ([`sim_core::ios_display`], source `measured`), else simee's screen model (`model`).
fn safe_area(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (raw, turn) = on_display(s, p, duo::Display::Active, |screens, d, device| {
        let raw = screens.size(d)?;
        Ok((raw, upright_turn(device, d, raw)))
    })?;
    let info = s.device(p)?.info();
    let row = sim_core::ios_display::get(&info.device_type_id);
    let area = match row {
        Some(row) => sim_core::safe_area::SafeArea::ios(row, raw, turn),
        None => sim_body::body::safe_area_model(&info, raw, turn, None)
            .ok_or_else(|| format!("{}: simee has no screen model for {}", info.name, info.device_type_id))?,
    };
    let mut v = area.to_json();
    v["platform"] = json!("ios");
    match row {
        Some(row) => {
            v["measured_on"] = json!(row.measured_on());
            if !row.measured_on_runtime(&info.runtime_id) {
                let runtime = info.runtime_id.rsplit('.').next().unwrap_or(&info.runtime_id);
                v["note"] = json!(format!(
                    "measured on {}, not this device's {runtime}: another runtime may lay the screen out differently",
                    row.measured_on().join(" and ")
                ));
            }
        }
        None => v["note"] = json!("simee's screen model: iOS's own safe area isn't measured for this device type"),
    }
    Ok(v)
}

/// The `panel` parameter of `screen`, `swipe` and `touch`: points in the framebuffer's pixels as
/// stored, unturned (what the desktop window and the display stream send), instead of upright.
fn opt_panel(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "panel")?.unwrap_or(false))
}

/// The screen the `display` parameter names, upright ([`upright_turn`]; CarPlay's display never
/// turns). The turn is made here, off the device's worker.
fn capture(s: &mut Session, p: &Value) -> Result<sim_core::frame::Frame, String> {
    match display(p)? {
        duo::Display::CarPlay => s.device(p)?.external_display().and_then(|d| d.capture()).map_err(err),
        which => {
            let (frame, turn) = on_display(s, p, which, |_, d, device| {
                let frame = d.capture().map_err(err)?;
                let turn = upright_turn(device, d, (frame.width, frame.height));
                Ok((frame, turn))
            })?;
            Ok(sim_core::overlay::upright(frame, turn))
        }
    }
}

/// How far `device`'s built-in screen `display`, `raw` pixels as its framebuffer stores them,
/// turns clockwise to show upright (#913, #899; [`sim_core::rotation::ios_upright`]): by the
/// screen's own `uiOrientation`, SpringBoard's interface orientation as simctl's screenshot turns
/// by (whoever turned the device; an iPhone held upside down keeps its interface where it was; an
/// iPhone Duo's inner screen's stored quarter counted). Where the screen doesn't say, its stored
/// turn then backboardd's device orientation, else the last one this process sent, else portrait.
/// Lying face up or down with no screen value, it keeps the interface last known
/// ([`sim_core::rotation::ios_fallback_interface`]). The desktop's window turns by this too
/// (#912), so it and the API can't disagree.
///
/// Side effects: it records the interface orientation it settled on in this process's
/// per-device map (`INTERFACES`, read by the next call's fallback), on every call. It makes
/// blocking service calls (`Device::info`, `Display::ui_orientation`, and in the fallback
/// `Device::orientation`), so call it off a UI thread, with a `device` and `display` the calling
/// thread opened itself (service objects stay on the thread that made them).
pub fn upright_turn(device: &Device, display: &Display, raw: (u32, u32)) -> Rotation {
    upright_turn_under(device, raw, display.ui_orientation())
}

/// [`upright_turn`] given the screen's interface orientation `screen`, already read.
fn upright_turn_under(device: &Device, raw: (u32, u32), screen: Option<Orientation>) -> Rotation {
    let info = device.info();
    if let Some(ui) = screen {
        remember_interface(&info.udid, ui);
    }
    // backboardd's says where the device is, not where the interface is: an iPhone held upside
    // down keeps the interface it had, and one lying face up keeps its turn.
    let oriented = || {
        let read = device.orientation().ok().flatten();
        let interface =
            sim_core::rotation::ios_fallback_interface(info.form_factor, read, known_interface(&info.udid), known_orientation(&info.udid));
        remember_interface(&info.udid, interface);
        interface
    };
    sim_core::rotation::ios_upright(&info.device_type_id, info.form_factor, raw, screen, oriented)
}

/// The interface orientation of `device`'s main screen now, for `observe`'s display (#2430): the
/// screen's own `uiOrientation` (SpringBoard's, which an iPhone held upside down keeps where it
/// was), else backboardd's device orientation through
/// [`sim_core::rotation::ios_fallback_interface`]. Records it as [`upright_turn`] does. The device
/// must be booted; a screen that can't be opened reads as the fallback.
pub(crate) fn interface_orientation(device: &Device) -> Orientation {
    let info = device.info();
    if let Some(ui) = device.display().ok().and_then(|d| d.ui_orientation()) {
        remember_interface(&info.udid, ui);
        return ui;
    }
    let read = device.orientation().ok().flatten();
    let interface =
        sim_core::rotation::ios_fallback_interface(info.form_factor, read, known_interface(&info.udid), known_orientation(&info.udid));
    remember_interface(&info.udid, interface);
    interface
}

/// An iPhone Duo's inner screen while it is the one in use (only it lit, [`duo::active`]), for
/// `observe` (#2998): its panel as stored, its pixels per point (the device type's main screen,
/// the helper's, is the outer one) and the turn that shows it upright ([`upright_turn`], the one
/// its screenshot takes). `None` on any other device, folded, or where a screen can't be read.
/// Reads both screens' framebuffers (a sparse sample each), so only a Duo pays for it.
pub(crate) fn inner_panel(device: &Device) -> Option<sim_a11y::ios_ax::Panel> {
    if !duo::folds(&device.info().device_type_id) {
        return None;
    }
    let (main, inner) = device.builtin_displays().ok()?;
    let inner = inner?;
    if duo::active(main.lit(), inner.lit()) != duo::Screen::Inner {
        return None;
    }
    let raw = inner.size().ok()?;
    let turn = u8::try_from(upright_turn(device, &inner, raw).quarters()).ok()?;
    Some(sim_a11y::ios_ax::Panel { raw, scale: inner.scale()?, turn })
}

/// `foreground`'s native path (#2447): SpringBoard's lock and blanking states and the interface
/// orientation through CoreSimulator, then the apps on screen through observe's helper. A read
/// that fails nulls its own fields; the call fails only when neither the lock state nor the apps
/// could be read (so `auto` can fall back to stock).
fn foreground(s: &Session, device: &Device) -> Result<Value, String> {
    use sim_core::foreground::{IOS_BLANKED, IOS_LOCKSTATE};
    let info = device.info();
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", info.name));
    }
    let lockstate = device.notification_state(IOS_LOCKSTATE).map_err(|e| e.to_string());
    let blanked = device.notification_state(IOS_BLANKED).ok();
    let read = device.orientation().ok().flatten();
    let interface =
        sim_core::rotation::ios_fallback_interface(info.form_factor, read, known_interface(&info.udid), known_orientation(&info.udid));
    let o = s.set().and_then(|set| crate::observe_ios::on_screen(set, &info.udid));
    foreground_native_answer(lockstate, blanked, interface.as_str(), o)
}

/// `foreground`'s native answer from its reads: a failed one nulls its own fields (the lock state:
/// `locked` and `keyguard_showing`; the apps: `bundle_id`, `pid` and `app_switcher`), and only both
/// failing fails the call.
fn foreground_native_answer(
    lockstate: Result<u64, String>,
    blanked: Option<u64>,
    interface: &str,
    o: Result<sim_a11y::ios_ax::Observation, String>,
) -> Result<Value, String> {
    if let (Err(lock), Err(apps)) = (&lockstate, &o) {
        return Err(format!("SpringBoard's lock state: {lock}; the apps on screen: {apps}"));
    }
    Ok(sim_core::foreground::ios(lockstate.ok(), blanked, Some(interface), o.ok().as_ref()).to_json())
}

/// `wake_and_unlock`'s native path on iOS (#2450): `sim_core::wake_unlock`'s plan with Home to
/// wake the screen and a swipe up from the bottom edge to dismiss the lock screen (simulators have
/// no passcode), each through the device's input worker as `button` and `swipe` send them, and
/// SpringBoard's lock and blanking states read through CoreSimulator between steps.
fn wake_and_unlock(s: &mut Session, p: &Value, device: Device) -> Result<Value, String> {
    let plan = crate::android_wake_unlock::plan(sim_core::platform::Platform::Ios, p)?;
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", device.info().name));
    }
    let mut target = json!({"device": device.info().udid});
    if let Some(set) = p.get("set").filter(|v| !v.is_null()) {
        target["set"] = set.clone();
    }
    let mut u = IosUnlock { s, target, device, start: Instant::now() };
    sim_core::wake_unlock::run(&mut u, &plan).map(|o| o.to_json())
}

/// An iOS device driven by `wake_and_unlock`; `target` names it (and its set) for the input calls.
struct IosUnlock<'a> {
    s: &'a mut Session,
    target: Value,
    device: Device,
    start: Instant,
}

impl sim_core::wake_unlock::Unlock for IosUnlock<'_> {
    fn read(&mut self) -> Result<sim_core::foreground::Foreground, String> {
        use sim_core::foreground::{IOS_BLANKED, IOS_LOCKSTATE};
        let lockstate = self.device.notification_state(IOS_LOCKSTATE).map_err(|e| format!("SpringBoard's lock state: {e}"))?;
        let blanked = self.device.notification_state(IOS_BLANKED).ok();
        Ok(sim_core::foreground::ios(Some(lockstate), blanked, None, None))
    }

    fn wake(&mut self) -> Result<(), String> {
        let mut p = self.target.clone();
        p["button"] = json!("home");
        input(self.s, "button", &p).map(drop)
    }

    fn dismiss(&mut self) -> Result<(), String> {
        let (w, h) = screen_size(self.s, &self.target)?;
        let (x, bottom) = (f64::from(w) / 2.0, f64::from(h.saturating_sub(1)));
        let mut p = self.target.clone();
        for (k, v) in [("x1", x), ("y1", bottom), ("x2", x), ("y2", f64::from(h) / 2.0)] {
            p[k] = json!(v);
        }
        p["edge"] = json!("bottom");
        p["duration_ms"] = json!(300);
        input(self.s, "swipe", &p).map(drop)
    }

    fn pin_bouncer(&mut self) -> Result<Option<bool>, String> {
        Err("iOS simulators have no passcode".into())
    }

    fn enter(&mut self, _: &sim_core::wake_unlock::Pin) -> Result<(), String> {
        Err("iOS simulators have no passcode".into())
    }

    fn pause(&mut self, d: Duration) {
        sleep(d);
    }

    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
}

/// `simctl` in `d`'s own device set.
fn simctl_for(d: &Device) -> std::process::Command {
    let data = d.data_path();
    let mut cmd = sim_apple_tooling::xcode_host::xcrun();
    cmd.arg("simctl");
    if let Some(set) = Path::new(&data).parent().and_then(Path::parent) {
        cmd.arg("--set").arg(set);
    }
    cmd
}

/// How long one read of `foreground`'s stock path may take.
const FOREGROUND_STOCK_LIMIT: Duration = Duration::from_secs(10);

/// Runs `command` within [`FOREGROUND_STOCK_LIMIT`]: its stdout, or why it failed.
fn stock_read(command: std::process::Command, program: &str) -> Result<String, String> {
    let out = crate::memtools::run_command(command, program, FOREGROUND_STOCK_LIMIT)?;
    if out.code != Some(0) {
        return Err(format!("{program}: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// `foreground`'s stock path: the device is booted and `xcrun` has `simctl`.
fn foreground_stock_check(s: &mut Session, p: &Value) -> Result<Device, String> {
    let d = s.device(p)?;
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    simctl_found()?;
    Ok(d)
}

/// `foreground`'s stock path (#2447): `simctl spawn <udid> notifyutil -g` of SpringBoard's lock
/// and blanking states, `simctl spawn <udid> launchctl list` for the running apps, and the host's
/// `ps -o pid=,pri=` of those apps for the one RunningBoard made focal, a heuristic
/// ([`sim_core::foreground::ios_focal`]: `pri` is the highest thread's current priority, not the band).
/// A read that fails nulls its own fields; the call fails only when every read did.
fn foreground_stock(d: &Device) -> Result<Value, String> {
    use sim_core::foreground::{IOS_BLANKED, IOS_LOCKSTATE};
    let udid = d.info().udid.clone();
    let mut notify = simctl_for(d);
    notify.args(["spawn", &udid, "notifyutil", "-g", IOS_LOCKSTATE, "-g", IOS_BLANKED]);
    let states = stock_read(notify, "simctl spawn notifyutil").map(|out| sim_core::foreground::notify_states(&out));
    let mut list = simctl_for(d);
    list.args(["spawn", &udid, "launchctl", "list"]);
    let apps = stock_read(list, "simctl spawn launchctl list").map(|out| sim_core::foreground::launchd_apps(&out));
    let priorities = match &apps {
        Ok(a) if a.apps.is_empty() => Ok(Vec::new()),
        Ok(a) => {
            let pids: Vec<String> = a.apps.iter().map(|(pid, _)| pid.to_string()).collect();
            let mut ps = std::process::Command::new("/bin/ps");
            ps.args(["-o", "pid=,pri=", "-p", &pids.join(",")]);
            // ps exits 1 when one of the pids has exited since; the rest are still printed.
            crate::memtools::run_command(ps, "ps", FOREGROUND_STOCK_LIMIT).map(|out| sim_core::foreground::ps_priorities(&out.stdout))
        }
        Err(e) => Err(e.clone()),
    };
    if let (Err(n), Err(a)) = (&states, &apps) {
        return Err(format!("notifyutil: {n}; launchctl list: {a}"));
    }
    let states = states.ok();
    Ok(sim_core::foreground::ios_stock(states.as_deref(), apps.as_ref().ok(), priorities.ok().as_deref()).to_json())
}

/// The interface orientation last known per device (UDID): its screen's own, or the one the
/// fallback settled on, so an iPhone turned upside down without a screen that says keeps it.
static INTERFACES: std::sync::Mutex<Option<std::collections::HashMap<String, Orientation>>> = std::sync::Mutex::new(None);

fn known_interface(udid: &str) -> Option<Orientation> {
    INTERFACES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()?.get(udid).copied()
}

fn remember_interface(udid: &str, o: Orientation) {
    let mut guard = INTERFACES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get_or_insert_with(Default::default).insert(udid.to_owned(), o);
}

/// `screenshot`, upright ([`upright_turn`]). A built-in screen is looked up in its worker's cache (#114): an unchanged surface
/// answers with the bytes encoded before; a miss is captured on the worker and encoded here, so the
/// worker is free for input meanwhile, then kept. The CarPlay screen is captured and encoded per
/// call, as before. A scaled or JPEG screenshot (#200) is captured and shaped per call too: the
/// cache holds full-size PNGs, and decoding one to shrink it would cost more than a capture.
fn screenshot(s: &mut Session, p: &Value) -> Result<Value, String> {
    let which = display(p)?;
    if which == duo::Display::CarPlay || !shot_shape(p)?.is_default() {
        return screenshot_result(&capture(s, p)?, p);
    }
    let looked = on_display(s, p, which, |screens, d, device| {
        let turn = upright_turn(device, d, screens.size(d)?);
        Ok((screens.shot(d, turn)?, turn))
    })?;
    let shot = match looked {
        ((Lookup::Hit(shot), _), _) => shot,
        ((Lookup::Miss(frame, ticket), shots), turn) => {
            // Turned here, off the worker, like the encode.
            let frame = sim_core::overlay::upright(frame, turn);
            let png = encode_png(&frame)?;
            // One image per screen and format: the screen at another turn is gone for good.
            let same_screen = |a: &ShotKey, b: &ShotKey| (a.0, a.1) == (b.0, b.1);
            shots.lock().unwrap_or_else(std::sync::PoisonError::into_inner).store_replacing(
                ticket,
                frame.width,
                frame.height,
                png,
                same_screen,
            )
        }
    };
    png_result(shot.width, shot.height, shot.bytes.as_slice(), p)
}

/// How long `simctl io screenshot` may take, as Android's `screencap` (#2428).
const SIMCTL_SHOT_LIMIT: Duration = Duration::from_secs(30);

/// `screenshot`'s stock check (#2428): the main display (all `simctl io screenshot` shows), a
/// ready `path`, a booted device and an `xcrun` that has `simctl` (the Command Line Tools have
/// none). Hands the device to [`screenshot_stock`].
fn screenshot_stock_check(s: &mut Session, p: &Value) -> Result<Device, String> {
    if display(p)? != duo::Display::Active {
        return Err("`simctl io screenshot` shows only the main display".into());
    }
    shot_shape(p)?;
    if let Some(path) = str_param(p, "path") {
        crate::params::shot_path_ready(path)?;
    }
    booted_with_simctl(s, p)
}

/// The device `p` names, booted, and an `xcrun` that has `simctl` (the Command Line Tools have
/// none): what a stock path (#2428) needs before it runs.
fn booted_with_simctl(s: &mut Session, p: &Value) -> Result<Device, String> {
    let d = s.device(p)?;
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted", d.info().name));
    }
    simctl_found()?;
    Ok(d)
}

/// Whether `xcrun` finds `simctl`, which the stock paths run. Resolved once per process (#2742):
/// the first success is kept (`xcrun --find` costs about 19 ms a call), a failure is retried
/// since the user may select an Xcode meanwhile. `DEVELOPER_DIR` is honored at first use, as
/// [`sim_apple_tooling::xcode_host::xcrun`] applies the process's Xcode.
fn simctl_found() -> Result<(), String> {
    static FOUND: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if FOUND.get().is_some() {
        return Ok(());
    }
    let mut find = sim_apple_tooling::xcode_host::xcrun();
    find.args(["--find", "simctl"]);
    let found = crate::memtools::run_command(find, "xcrun", Duration::from_secs(10))?;
    let path = simctl_resolution(found.code, &found.stdout)?;
    let _ = FOUND.set(path);
    Ok(())
}

/// The pure half of [`simctl_found`]: `xcrun --find simctl`'s exit code and stdout as the simctl
/// path, or the error naming how to select a full Xcode.
fn simctl_resolution(code: Option<i32>, stdout: &str) -> Result<String, String> {
    let path = stdout.trim();
    if code != Some(0) || path.is_empty() {
        return Err("xcrun has no simctl (the Command Line Tools alone have none): select a full Xcode with \
                    `sudo xcode-select -s /Applications/Xcode.app` or set DEVELOPER_DIR"
            .into());
    }
    Ok(path.to_owned())
}

/// `app_info`'s stock path (#2443): `xcrun simctl get_app_container <udid> <id> app` (in the
/// device's own set), then the bundle it names read as the native path reads it.
fn app_info_stock(d: &Device, p: &Value) -> Result<Value, String> {
    let id = need_str(p, "bundle_id")?;
    let mut cmd = simctl_for(d);
    cmd.args(["get_app_container", &d.info().udid, id, "app"]);
    let out = crate::memtools::run_command(cmd, "xcrun simctl get_app_container", Duration::from_secs(30))?;
    if out.code != Some(0) {
        return Err(format!("simctl get_app_container: {}", out.stderr.trim()));
    }
    crate::app_info::ios_bundle(Path::new(out.stdout.trim()), id)
}

/// The associated domains `bundle_id`'s entitlement declares, read from its installed bundle.
fn declared_domains(data: &Path, bundle_id: &str) -> Result<Vec<String>, String> {
    let app = crate::app_info::ios_native_find(data, &json!({"bundle_id": bundle_id}))?;
    let info = crate::app_info::ios_bundle(&app, bundle_id)?;
    Ok(info["associated_domains"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// `app_links` on iOS (#3052): swcd's entries for the app, and `set`, `reset` and `verify` as
/// changes to its database. swcd is stopped (SIGKILL: it saves its own copy on SIGTERM) before
/// the database is read for a change and again after it is written; launchd restarts it on demand.
fn app_links(d: &Device, call: &sim_core::app_links::Call) -> Result<Value, String> {
    let data = std::path::PathBuf::from(d.data_path());
    let declared = declared_domains(&data, &call.package);
    let booted = d.state() == DeviceState::Booted;
    let mut stop = || -> Result<Option<String>, String> {
        if !booted {
            return Ok(None);
        }
        let args = ["kill", "SIGKILL", "system/com.apple.swcd"].map(str::to_owned);
        // Its exit status says only whether swcd was running; either way it isn't now.
        d.exec_within("launchctl", &args, &[], Duration::from_secs(10)).map_err(err)?;
        Ok(Some(format!("launchctl {}", args.join(" "))))
    };
    let out = crate::ios_links::links(&data, call, declared.as_deref().unwrap_or_default(), &mut stop)?;
    match declared {
        // A system app has no bundle container; its built-in entries are still read.
        Err(e) if out["links"]["domains"].as_array().is_none_or(Vec::is_empty) => Err(e),
        _ => Ok(out),
    }
}

/// How long `open_url` waits for the app that received the URL to come to the foreground.
const OPEN_URL_SETTLE: Duration = Duration::from_secs(5);

/// The app in front after `open_url` (#3135): with `wait_for` (the app a `route: app` link is for),
/// read until it is in front or `expired`, pausing between reads, answering what it last saw.
/// Without, `None` and no read: a link the system routes has no known app, and the one in front
/// right after the open is most likely the one that was in front before.
fn settle_foreground(
    wait_for: Option<&str>,
    read: &mut dyn FnMut() -> Option<String>,
    pause: &mut dyn FnMut(),
    expired: &mut dyn FnMut() -> bool,
) -> Option<String> {
    let want = wait_for?;
    let mut app = read();
    while app.as_deref() != Some(want) && !expired() {
        pause();
        app = read().or(app);
    }
    app
}

/// `open_url` on iOS (#3052): `route` auto opens the URL as the system routes it; app approves
/// `bundle_id`'s associated domain for the URL's host in swcd first (`app_links set verified`,
/// unless approved already), so the link reaches the app as a universal link with no
/// `apple-app-site-association` fetch. `app` is the app in the foreground once that app is in front
/// (`route: app`), and `null` for `auto`, whose receiving app isn't known (#3135).
fn open_url(s: &mut Session, p: &Value) -> Result<Value, String> {
    let url = need_str(p, "url")?;
    let route = str_param(p, "route").unwrap_or("auto");
    let bundle = str_param(p, "bundle_id");
    let d = s.device(p)?;
    let mut links = Value::Null;
    match route {
        "auto" => {}
        "app" => {
            let bundle = bundle.ok_or("`route: \"app\"` needs `bundle_id`: the app the link is for")?;
            let data = std::path::PathBuf::from(d.data_path());
            let declared = declared_domains(&data, bundle)?;
            let entries = crate::ios_links::entries(&data)?;
            if let Some(domain) = sim_core::swc::route_domain(url, bundle, &declared, &entries)? {
                let set = sim_core::app_links::Call::parse(
                    &json!({"bundle_id": bundle, "action": "set", "domains": [domain], "state": "verified"}),
                )?;
                links = app_links(&d, &set)?;
            }
        }
        "browser" => {
            return Err("`route: \"browser\"` has no path on iOS yet: MobileSafari ignores a URL it is launched with, and \
                        openURL routes an approved domain to its app (`app_links reset` drops simee's override)"
                .into());
        }
        other => return Err(format!("unknown route `{other}` (auto, app)")),
    }
    let read = |s: &mut Session| foreground(s, &d).ok().and_then(|f| f["bundle_id"].as_str().map(str::to_owned));
    d.open_url(url).map_err(err)?;
    // Only `route: app` knows which app to wait for; `auto` answers `app: null` at once.
    let wait_for = if route == "app" { bundle } else { None };
    let deadline = Instant::now() + OPEN_URL_SETTLE;
    let app = settle_foreground(wait_for, &mut || read(s), &mut || sleep(Duration::from_millis(250)), &mut || Instant::now() >= deadline);
    let mut out = json!({"url": url, "route": route, "app": app});
    if !links.is_null() {
        out["links"] = links;
    }
    Ok(out)
}

/// `screenshot`'s stock path (#2428): `xcrun simctl io <udid> screenshot --type=png` (in the
/// device's own set) to a scratch file, within [`SIMCTL_SHOT_LIMIT`], then shaped and written as
/// the framebuffer's PNG is.
fn screenshot_stock(d: &Device, p: &Value) -> Result<Value, String> {
    let png = simctl_png(d)?;
    let (w, h) = sim_core::frame::png_size(&png).ok_or("simctl io screenshot wrote no PNG")?;
    crate::params::shaped_png_result(w, h, png, p)
}

/// `xcrun simctl io <udid> screenshot --type=png` (in the device's own set) to a scratch file,
/// within [`SIMCTL_SHOT_LIMIT`]: the file's bytes (`screenshot`'s stock path, and `ready: "ui"`'s).
fn simctl_png(d: &Device) -> Result<Vec<u8>, String> {
    /// Removes the scratch file on every path out.
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    static SHOTS: AtomicU64 = AtomicU64::new(0);
    let n = SHOTS.fetch_add(1, Ordering::Relaxed);
    let scratch = Scratch(std::env::temp_dir().join(format!("simee-simctl-shot-{}-{n}.png", std::process::id())));
    let mut cmd = simctl_for(d);
    cmd.args(["io", &d.info().udid, "screenshot", "--type=png"]).arg(&scratch.0);
    let out = crate::memtools::run_command(cmd, "xcrun simctl io screenshot", SIMCTL_SHOT_LIMIT)?;
    if out.code != Some(0) {
        return Err(format!("simctl io screenshot: {}", out.stderr.trim()));
    }
    std::fs::read(&scratch.0).map_err(|e| format!("simctl io screenshot wrote no image: {e}"))
}

/// A display as the screenshot cache reads it.
struct Surfaced<'a>(&'a Display);

impl sim_core::shot::Source for Surfaced<'_> {
    fn stamp(&mut self) -> Result<sim_core::shot::Stamp, String> {
        self.0.stamp().map_err(err)
    }
    fn hash(&mut self) -> Result<(sim_core::shot::Stamp, u64), String> {
        self.0.content_hash().map_err(err)
    }
    fn capture(&mut self) -> Result<(sim_core::frame::Frame, sim_core::shot::Stamp, u64), String> {
        self.0.capture_hashed().map_err(err)
    }
}

/// The least time between two looks at the device's state while `wait_idle` waits.
const DEVICE_CHECK: Duration = Duration::from_millis(100);

/// How often `wait_idle` reads the seed of a display that has no frame callback.
const IDLE_POLL: Duration = Duration::from_millis(16);

/// `wait_idle` (#114): waits on this thread, not the device's worker, so input keeps flowing; the
/// screenshot after it goes through the worker's cache like any other.
fn wait_idle(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (quiet, timeout, with_shot) = crate::idle::options(p)?;
    // One path on iOS (the display's frame callback): a caller who named one is told.
    crate::backend::refuse_on_bypass("wait_idle", p, "on iOS")?;
    let which = display(p)?;
    let device = s.device(p)?;
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted", device.info().name));
    }
    // The input simee last sent this device, whose first frame the wait waits for (#2738).
    let input = crate::idle::input_at(p, &s.udid(p)?)?;
    let still = sim_coresim::autoreleasepool(|| {
        let (screens, external);
        let display = match which {
            duo::Display::CarPlay => {
                external = device.external_display().map_err(err)?;
                &external
            }
            which => {
                screens = Screens::open(&device)?;
                screens.pick(which)?.0
            }
        };
        sim_core::idle::wait_idle_after(&mut Watched::new(display, &device), quiet, timeout, sim_core::idle::HASH_EVERY, input)
    })?;
    let mut result = crate::idle::answer(&still);
    if with_shot && let Value::Object(shot) = screenshot(s, p)? {
        result.as_object_mut().expect("an object").extend(shot);
    }
    Ok(result)
}

/// How often `startup_time` looks at the display's seed while it waits for the app's content.
const STARTUP_POLL: Duration = Duration::from_millis(4);

/// Whether a `terminate` error says the app wasn't running (the service's "found nothing to
/// terminate", or its `No such process` POSIX error): nothing to stop, not a failure.
fn terminate_found_nothing(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("found nothing to terminate") || error.contains("no such process")
}

/// How long `startup_time` waits for a terminated app's process to leave the device's tree.
const APP_GONE_TIMEOUT: Duration = Duration::from_secs(10);

/// Waits until `bundle` has no process on `device`, so the next launch starts one.
fn wait_app_gone(device: &Device, bundle: &str) -> Result<(), String> {
    let udid = device.udid();
    let deadline = Instant::now() + APP_GONE_TIMEOUT;
    loop {
        let Ok(pid) = app_pid(&device_tree(&udid)?, &json!({"bundle_id": bundle})) else { return Ok(()) };
        if Instant::now() >= deadline {
            return Err(format!("{bundle} (pid {pid}) was terminated but still ran {} s later", APP_GONE_TIMEOUT.as_secs()));
        }
        if crate::call_canceled() {
            return Err("canceled: startup_time was canceled".to_owned());
        }
        sleep(Duration::from_millis(20));
    }
}

/// `startup_time`'s `settle_ms` (default 500) and `timeout_ms` (default 15 s).
pub(crate) fn startup_options(p: &Value) -> Result<(Duration, Duration), String> {
    let (settle, timeout) =
        (Duration::from_millis(opt_u64(p, "settle_ms").unwrap_or(500)), Duration::from_millis(opt_u64(p, "timeout_ms").unwrap_or(15_000)));
    if timeout <= settle {
        return Err(format!(
            "timeout_ms ({}) must exceed settle_ms ({}): the content has to hold still for settle_ms within it",
            timeout.as_millis(),
            settle.as_millis()
        ));
    }
    Ok((settle, timeout))
}

/// How long `startup_time` waits for its FrontBoard log stream's first line (the banner) before
/// the first launch, so the first start's lines aren't missed.
const READY_LOG_START: Duration = Duration::from_secs(3);

/// FrontBoard's content-state lines for one app ([`sim_core::startup::ready_args`]), streamed by an
/// in-device `log stream` and read on a thread.
struct ReadyLog {
    pid: i32,
    lines: Vec<String>,
    incoming: std::sync::mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<()>,
}

impl ReadyLog {
    fn start(device: &Device, bundle: &str) -> Result<Self, String> {
        use std::io::BufRead as _;
        let args = sim_core::startup::ready_args(bundle).ok_or_else(|| format!("`{bundle}` isn't a bundle id"))?;
        let (pid, reader) = device.exec_stream("log", &args, &[]).map_err(err)?;
        let (send, incoming) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(reader).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut log = Self { pid, lines: Vec::new(), incoming, reader };
        log.lines.extend(log.incoming.recv_timeout(READY_LOG_START).ok());
        Ok(log)
    }

    /// Seconds from a launch at `launched_s` (host continuous clock) to the app's scene becoming
    /// content ready, once FrontBoard has said so.
    fn ready_after(&mut self, bundle: &str, launched_s: f64, timebase: sim_core::signpost::Timebase) -> Option<f64> {
        self.lines.extend(self.incoming.try_iter());
        sim_core::startup::content_ready(self.lines.iter().map(String::as_str), bundle, launched_s, |t| timebase.seconds(t))
    }

    /// Stops the stream: a signal only while its reader runs (a stream that exited may have had
    /// its pid reused).
    fn stop(self) {
        if !self.reader.is_finished() {
            let _ = sim_coresim::procs::terminate(self.pid);
        }
        drop(self.incoming);
        let _ = self.reader.join();
    }
}

/// `startup_time` (#166) on iOS: the time from the `launch` call to the app's scene becoming
/// content ready, FrontBoard's mark that the app committed its first frame
/// ([`sim_core::startup::content_ready`]), on the host's continuous clock (what `log` stamps
/// with). The screen is watched too ([`sim_core::startup::FirstContent`]): its first change is the
/// system's launch animation (`os_transition_median_ms`), and its last change before it held
/// still is `screen_settled_median_ms`, the answer on a runtime that logs no content state.
/// Cold and warm terminate the app before each start and wait until its process is gone, so the
/// timed launch creates it; the device is never rebooted. Warm first starts the app once untimed,
/// so the two differ only in the first timed start: cold's is the first launch of the app in the
/// call, warm's follows that untimed launch (the app's files in the host's page cache); every later
/// start of either kind follows the previous start's launch and terminate. A simulator has no cache
/// of one app to drop. Hot starts it once, then presses Home before each start and fronts it with
/// `launch`'s `restart: false`, refusing a start that found a new process.
fn startup_time(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (bundle, kind, runs) = crate::startup::options(p)?;
    let (settle, timeout) = startup_options(p)?;
    let which = display(p)?;
    let device = s.device(p)?;
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted", device.info().name));
    }
    let mut log = None;
    let timed = startup_runs(s, p, &device, &mut log, (bundle, kind, runs), (which, settle, timeout));
    if let Some(log) = log {
        log.stop();
    }
    let runs = timed?;
    let ready: Option<Vec<f64>> = runs.iter().map(|r| r.ready_ms).collect();
    let screen: Vec<f64> = runs.iter().filter_map(|r| r.settled_ms).collect();
    let transitions: Vec<f64> = runs.iter().filter_map(|r| r.transition_ms).collect();
    let mut answer = match ready {
        Some(ready) => crate::startup::report(
            kind,
            "content ready: the launch call to FrontBoard's `scene content state changed: ready` for the app's scene (its first frame committed)",
            &ready,
        )?,
        None => crate::startup::report(
            kind,
            "screen settled (the runtime logged no scene content state): the launch call to the last change of the screen before it held still (settle_ms)",
            &screen,
        )?,
    };
    answer["os_transition_median_ms"] = json!(sim_core::startup::summarize(&transitions).map(|t| t.median_ms));
    answer["screen_settled_median_ms"] = json!(sim_core::startup::summarize(&screen).map(|t| t.median_ms));
    Ok(answer)
}

/// One timed start: the content-ready mark, and the screen's first change and settle.
struct TimedStart {
    ready_ms: Option<f64>,
    transition_ms: Option<f64>,
    settled_ms: Option<f64>,
}

/// The device's runs of `startup_time`: each prepared as its kind asks ([`sim_core::startup::Kind`]),
/// from a screen at rest.
fn startup_runs(
    s: &mut Session,
    p: &Value,
    device: &Device,
    log: &mut Option<ReadyLog>,
    (bundle, kind, runs): (&str, sim_core::startup::Kind, usize),
    (which, settle, timeout): (duo::Display, Duration, Duration),
) -> Result<Vec<TimedStart>, String> {
    use sim_core::startup::FirstContent;
    let with = |s: &mut Session, method: &str, extra: Value| -> Result<Value, String> {
        let mut sub = p.clone();
        for (k, v) in extra.as_object().into_iter().flatten() {
            sub[k] = v.clone();
        }
        call(s, method, &sub)
    };
    let launch = |s: &mut Session, restart: bool| with(s, "launch", json!({"restart": restart})).map(|r| r["pid"].as_i64());
    // The screen at rest: the app's own pixels have stopped changing, so the next change is the launch's.
    let rest = |s: &mut Session| with(s, "wait_idle", json!({"quiet_ms": 500, "timeout_ms": 15_000})).map(|_| ());
    let (numer, denom) = sim_hostclock::mach_timebase();
    let timebase = sim_core::signpost::Timebase { numer, denom };
    // Hot: the process the first, untimed start left running, which every timed start must find.
    let mut running = None;
    let mut timed = Vec::with_capacity(runs);
    for run in 0..runs {
        if run == 0 && kind.launches_first() {
            // Warm and hot time a process (or a start) the system has seen just before.
            running = launch(s, true)?;
            rest(s)?;
        }
        if kind.stops_process() {
            // An app that isn't running is already stopped: the start is the same.
            match with(s, "terminate", json!({})) {
                Err(e) if terminate_found_nothing(&e) => {}
                other => other.map(|_| ())?,
            }
            wait_app_gone(device, bundle)?;
        } else {
            with(s, "button", json!({"button": "home"}))?;
        }
        rest(s)?;
        let log = match log {
            Some(log) => log,
            None => log.insert(ReadyLog::start(device, bundle)?),
        };
        let found = sim_coresim::autoreleasepool(|| -> Result<_, String> {
            let screens = Screens::open(device)?;
            let display = screens.pick(which)?.0;
            let hash = || display.content_hash().map_err(err);
            let (mut stamp, mut hash_now) = (display.stamp().map_err(err)?, hash()?.1);
            let mut tracker = FirstContent::new(hash_now, settle);
            let (mut screen, mut ready) = (None, None);
            let start = Instant::now();
            let launched_s = sim_hostclock::mach_continuous_ns() as f64 / 1e9;
            let pid = launch(s, !kind.keeps_process())?;
            if kind.keeps_process() && pid != running {
                return Err(format!(
                    "the hot start of {bundle} found a new process ({} after {}): the system ended the backgrounded app",
                    pid.map_or("none".into(), |p| p.to_string()),
                    running.map_or("none".into(), |p| p.to_string()),
                ));
            }
            loop {
                let at = start.elapsed();
                let now = display.stamp().map_err(err)?;
                if now.seed != stamp.seed {
                    (stamp, hash_now) = (now, hash()?.1);
                }
                if screen.is_none() {
                    screen = tracker.sample(at, hash_now);
                }
                if ready.is_none() {
                    ready = log.ready_after(bundle, launched_s, timebase);
                }
                if screen.is_some() && ready.is_some() {
                    break;
                }
                if at >= timeout {
                    if screen.is_none() && ready.is_none() {
                        let seen = if tracker.changed() { "never held still" } else { "never changed" };
                        return Err(format!(
                            "the screen {seen} and the app's scene never became ready within timeout_ms ({}) after launching {bundle}",
                            timeout.as_millis()
                        ));
                    }
                    break;
                }
                if crate::call_canceled() {
                    return Err("canceled: startup_time was canceled".to_owned());
                }
                sleep(STARTUP_POLL);
            }
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            Ok(TimedStart {
                ready_ms: ready.map(|r| r * 1000.0),
                transition_ms: screen.map(|c| ms(c.os_transition)),
                settled_ms: screen.map(|c| ms(c.first_content)),
            })
        })?;
        timed.push(found);
    }
    Ok(timed)
}

/// A display `wait_idle` watches: its frame callback wakes the wait, and a display without one is
/// polled every [`IDLE_POLL`].
struct Watched<'a> {
    display: &'a Display,
    device: &'a Device,
    checked_at: Option<Instant>,
    presented: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    watch: Option<sim_coresim::FrameWatch>,
}

impl<'a> Watched<'a> {
    fn new(display: &'a Display, device: &'a Device) -> Self {
        let presented = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let posted = presented.clone();
        let watch = display
            .watch_frames(move || {
                *posted.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                posted.1.notify_all();
            })
            .ok();
        Self { display, device, checked_at: None, presented, watch }
    }
}

impl sim_core::idle::Probe for Watched<'_> {
    fn seed(&mut self) -> Result<u32, String> {
        sim_coresim::autoreleasepool(|| self.display.stamp()).map(|s| s.seed).map_err(err)
    }
    fn hash(&mut self) -> Result<(u32, u64), String> {
        sim_coresim::autoreleasepool(|| self.display.content_hash()).map(|(stamp, hash)| (stamp.seed, hash)).map_err(err)
    }
    fn wait(&mut self, at_most: Duration) {
        if self.watch.is_none() {
            return sleep(at_most.min(IDLE_POLL));
        }
        let (flag, cv) = &*self.presented;
        let flag = flag.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut flag, _) = cv.wait_timeout_while(flag, at_most, |f| !*f).unwrap_or_else(std::sync::PoisonError::into_inner);
        *flag = false;
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn stop(&mut self) -> Option<String> {
        if crate::call_canceled() {
            return Some("canceled: wait_idle was canceled".to_owned());
        }
        // A device that shuts down freezes its surface, which would read as a still screen: look at
        // its state, at most every `DEVICE_CHECK`.
        let now = Instant::now();
        if self.checked_at.is_some_and(|at| now.duration_since(at) < DEVICE_CHECK) {
            return None;
        }
        self.checked_at = Some(now);
        (self.device.state() != DeviceState::Booted).then(|| format!("{} stopped being booted during wait_idle", self.device.info().name))
    }
}

/// `contrast_check` on a simulator: its screen, its scale, and `appearance`'s two modes.
struct ContrastTarget<'a> {
    s: &'a mut Session,
    p: &'a Value,
}

impl crate::contrast::Target for ContrastTarget<'_> {
    fn capture(&mut self) -> Result<sim_core::frame::Frame, String> {
        capture(self.s, self.p)
    }

    fn scale(&mut self) -> Option<f64> {
        self.s.device(self.p).ok()?.device_type().ok().map(|t| t.screen_scale).filter(|s| *s > 0.0)
    }

    fn set_appearance(&mut self, mode: crate::contrast::Mode) -> Result<(), String> {
        let mode = match mode {
            crate::contrast::Mode::Light => Appearance::Light,
            crate::contrast::Mode::Dark => Appearance::Dark,
        };
        self.s.device(self.p)?.set_appearance(mode).map_err(err)
    }
}

/// Which reader `a11y_tree` and `a11y_element` use on a simulator (#2746).
#[derive(Clone, Copy)]
enum A11yReader {
    /// observe's in-device helper (`crate::observe_ios::on_screen`): the device's kept helper, or
    /// one started for the call. Its windows are already in screen pixels.
    Helper,
    /// The host's accessibility translator (`Device::accessibility_tree`, #671): the frontmost
    /// app in points; the screen's width in pixels says the scale.
    Translator,
}

/// `a11y_tree` and `a11y_element` on a simulator: the frontmost app's tree in the space `tap`
/// takes, read by `reader`.
struct A11yTarget<'a> {
    s: &'a mut Session,
    p: &'a Value,
    reader: A11yReader,
}

impl crate::a11y::Target for A11yTarget<'_> {
    fn read(&mut self, app: Option<&str>) -> Result<crate::a11y::Reading, String> {
        if app.is_some() {
            return Err("`app` isn't supported on iOS: the tree is the frontmost app's; launch it first".into());
        }
        let device = self.s.device(self.p)?;
        if device.state() != DeviceState::Booted {
            return Err(format!("{} isn't booted", device.info().name));
        }
        let (width, height) = screen_size(self.s, self.p)?;
        if let A11yReader::Helper = self.reader {
            let o = crate::observe_ios::on_screen(self.s.set()?, &device.info().udid)?;
            let screen = sim_a11y::Bounds { x: 0, y: 0, width: width as i32, height: height as i32 };
            let tree = sim_core::foreground::ios_front_tree(&o, screen)?;
            let scale = device.device_type().ok().map(|t| t.screen_scale).filter(|s| *s > 0.0);
            return Ok(crate::a11y::Reading { tree, source: "axserver", scale });
        }
        let root = device.accessibility_tree().map_err(err)?;
        let points = root.frame.map(|f| f.width).filter(|w| *w > 0.0).ok_or("the accessibility tree has no application frame")?;
        let scale = f64::from(width) / points;
        if !(0.5..=8.0).contains(&scale) {
            return Err(format!("the screen is {width} px wide but the app's frame is {points} points: no usable scale"));
        }
        let tree = sim_a11y::ax::convert(&root, scale);
        Ok(crate::a11y::Reading { tree, source: "ax", scale: Some(scale) })
    }
}

/// One series pass over the booted simulators (#664, `crate::frames::record_series`): each one's
/// frame monitor started if it isn't running (on a thread of its own, with a backoff after a
/// failure, so the pass never waits on one), and the last `window_s` seconds of the running ones
/// written.
pub(crate) fn record_frames(
    s: &mut Session,
    unix_ms: u64,
    window_s: f64,
    only: Option<&[String]>,
    sink: &dyn sim_trace::frames::SeriesSink,
) -> usize {
    let Ok(devices) = s.ctx().and_then(|c| c.devices().map_err(err)) else { return 0 };
    let booted: Vec<String> = devices.iter().map(Device::info).filter(|d| d.state == DeviceState::Booted).map(|d| d.udid).collect();
    crate::frames::ios::forget_except(&booted);
    let mut written = 0;
    for udid in booted.into_iter().filter(|u| only.is_none_or(|o| o.contains(u))) {
        match crate::frames::ios::running(&udid, window_s) {
            Some(r) => {
                sink.append(&udid, unix_ms, &r.samples());
                written += 1;
            }
            None => {
                crate::frames::ios::start_in_background(&udid, s.opener(), s.set().ok().flatten());
            }
        }
    }
    written
}

/// The simulators to resolve a `device` across platforms with: what selection reads of each.
pub fn selection_infos(s: &mut Session) -> Result<Vec<sim_core::device::DeviceInfo>, String> {
    s.ctx()?.selection_infos().map_err(err)
}

/// A simulator as the camera links (`crate::camera`, #323) see it.
fn camera_target(d: &Device) -> crate::camera::IosTarget {
    let info = d.info();
    crate::camera::IosTarget {
        udid: info.udid,
        name: info.name,
        data_dir: std::path::PathBuf::from(d.data_path()),
        booted: d.state() == DeviceState::Booted,
    }
}

/// How a simulator's camera feed hands frames to a shim of protocol 2 (#679): the shim checks a
/// Mach name in to the device's launchd_sim, found here through the simulator service, and each
/// frame goes across as an IOSurface from a ring the shim's buffers keep in use until it lets go.
/// Devices of the default set only: another set's device gets bytes, as does a host where the
/// lookup is missing (`Error::Unavailable`).
pub(crate) fn camera_surfaces(udid: &str) -> Option<Arc<dyn sim_camera::feed::SurfaceLink>> {
    Some(Arc::new(CameraSurfaces { udid: udid.to_owned() }))
}

struct CameraSurfaces {
    udid: String,
}

/// Surfaces a shim may hold at once before frames are dropped: the newest it keeps, the one it
/// hands an app, a few the app's own queue holds, and those in flight.
const CAMERA_SURFACES: usize = 8;

impl sim_camera::feed::SurfaceLink for CameraSurfaces {
    fn open(&self, name: &str) -> sim_camera::Result<Box<dyn sim_camera::feed::SurfaceSink>> {
        let unavailable = |e: sim_coresim::Error| sim_camera::Error::Missing(format!("camera surfaces for {}: {e}", self.udid));
        let ctx = Context::open(None).map_err(unavailable)?;
        let port = ctx.device(&self.udid).and_then(|d| d.look_up_port(name)).map_err(unavailable)?;
        Ok(Box::new(CameraSink {
            outbox: sim_coresim::SurfaceOutbox::from_send_right(port),
            ring: sim_coresim::SurfaceRing::new(CAMERA_SURFACES),
        }))
    }
}

struct CameraSink {
    outbox: sim_coresim::SurfaceOutbox,
    ring: sim_coresim::SurfaceRing,
}

impl sim_camera::feed::SurfaceSink for CameraSink {
    fn send(&mut self, header: &sim_camera::feed::FrameHeader, bgra: &[u8]) -> sim_camera::Result<bool> {
        let fail = |e: sim_coresim::Error| sim_camera::Error::Io(format!("camera surface: {e}"));
        let Some(surface) = self.ring.free(header.width, header.height).map_err(fail)? else { return Ok(false) };
        surface.write_bgra(bgra, header.width, header.height).map_err(fail)?;
        self.outbox.send_frame(surface, sim_camera::feed::SURFACE_MSG_ID, &header.to_bytes()).map_err(fail)
    }
}

/// The simulator `query` names, for the camera links.
pub(crate) fn camera_device(s: &mut Session, query: &str) -> Result<crate::camera::IosTarget, String> {
    s.ctx()?.device(query).map(|d| camera_target(&d)).map_err(err)
}

/// Every simulator, for `camera_links` without a device.
pub(crate) fn camera_devices(s: &mut Session) -> Result<Vec<crate::camera::IosTarget>, String> {
    Ok(s.ctx()?.devices().map_err(err)?.iter().map(camera_target).collect())
}

/// Runs the device's own `launchctl` (the runtime's, see AGENTS.md): its stdout and stderr.
pub(crate) fn camera_launchctl(s: &mut Session, udid: &str, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
    crate::launchctl_helper::run(&s.ctx()?.device(udid).map_err(err)?, args, env, crate::launchd_env::TIMEOUT)
}

/// The simulator `query` names, as a link sees it; `None` when there is none in the call's set.
pub(crate) fn link_device(s: &mut Session, query: &str) -> Result<Option<crate::links::Sim>, String> {
    match s.ctx()?.device(query) {
        Ok(d) => Ok(Some(link_sim(&d))),
        Err(sim_coresim::Error::NotFound(_)) => Ok(None),
        Err(e) => Err(err(e)),
    }
}

/// Every simulator in the call's set, as a link sees it: for `links` without a device.
pub(crate) fn link_devices(s: &mut Session) -> Result<Vec<crate::links::Sim>, String> {
    Ok(s.ctx()?.devices().map_err(err)?.iter().map(link_sim).collect())
}

fn link_sim(d: &Device) -> crate::links::Sim {
    let info = d.info();
    let running = info.state == DeviceState::Booted;
    crate::links::Sim { udid: info.udid, name: info.name, form_factor: info.form_factor, running }
}

/// simee's state directory in the simulator's data (`<data>/simee/`, beside `cameras.ini`): where
/// the links simee keeps (every kind but a watch pair) have their copy.
pub(crate) fn link_state_dir(s: &mut Session, udid: &str) -> Result<std::path::PathBuf, String> {
    Ok(std::path::PathBuf::from(s.ctx()?.device(udid).map_err(err)?.data_path()).join("simee"))
}

/// Every watch-phone pair in the call's set.
pub(crate) fn link_pairs(s: &mut Session) -> Result<Vec<sim_core::link::Pair>, String> {
    s.ctx()?.device_pairs().map_err(err)
}

/// Whether CoreSimulator would pair the two (by UDID), without pairing them.
pub(crate) fn link_can_pair(s: &mut Session, watch: &str, phone: &str) -> Result<(), String> {
    let ctx = s.ctx()?;
    let (watch, phone) = (ctx.device(watch).map_err(err)?, ctx.device(phone).map_err(err)?);
    ctx.test_pairing(&watch, &phone).map_err(err)
}

/// Pairs the watch with the phone (by UDID).
pub(crate) fn link_pair(s: &mut Session, watch: &str, phone: &str) -> Result<sim_core::link::Pair, String> {
    let ctx = s.ctx()?;
    let (watch, phone) = (ctx.device(watch).map_err(err)?, ctx.device(phone).map_err(err)?);
    ctx.create_pair(&watch, &phone).map_err(err)
}

/// Makes the pair its phone's active one.
pub(crate) fn link_activate(s: &mut Session, id: &str) -> Result<(), String> {
    s.ctx()?.activate_pair(id).map_err(err)
}

/// Removes the pair.
pub(crate) fn link_unpair(s: &mut Session, id: &str) -> Result<(), String> {
    s.ctx()?.unpair(id).map_err(err)
}

/// Runs an input method on its device's worker.
fn input(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    // Before the drag, and off the input worker: a SpringBoard restart can take seconds (#1841).
    if method == "drag_and_drop"
        && let Some(on) = opt_bool(p, "icon_drags")?
    {
        icon_drags(&s.device(p)?, on)?;
    }
    let (set, open) = (s.set()?, s.opener());
    let udid = s.udid(p)?;
    let extra = input_allowance(method, p);
    let (method, params) = (method.to_owned(), p.clone());
    let repair = opt_bool(p, "repair")?.unwrap_or(false);
    INPUT
        .run_within(&udid.clone(), extra, move |input| {
            input.on_set(set, open);
            input.repair = repair;
            sim_coresim::autoreleasepool(|| input_method(input, &udid, &method, &params))
        })?
        .map_err(|e| as_typed(e, p))
}

/// Presses `keys` on the device's input worker, [`KEY_GAP`] apart: `act`'s text edits' chords
/// (#2434), which no public input method sends.
fn press_keys(s: &mut Session, udid: &str, keys: Vec<KeyEvent>) -> Result<(), String> {
    let (set, open) = (s.set()?, s.opener());
    let udid = udid.to_owned();
    let extra = KEY_GAP.saturating_mul(u32::try_from(keys.len()).unwrap_or(u32::MAX));
    INPUT.run_within(&udid.clone(), extra, move |input| {
        input.on_set(set, open);
        input.repair = false;
        sim_coresim::autoreleasepool(|| input.run(&udid, false, |hid, _| send_keys(hid, &keys)))
    })?
}

/// How long an input call may legitimately take beyond the worker's reply timeout: every `*_ms`
/// parameter (`hold_ms`, `duration_ms`, ...) it names, and a pause per character of `text`.
/// `hold_ms` and `duration_ms` have no upper bound, so the wait follows them. `type` waits
/// `clipboard_settle_ms` after every paste run, not once, so that one is counted per run.
fn input_allowance(method: &str, p: &Value) -> Duration {
    let ms: u64 = p.as_object().map_or(0, |o| {
        o.iter()
            .filter(|(k, _)| k.ends_with("_ms") && k.as_str() != "clipboard_settle_ms")
            .filter_map(|(_, v)| v.as_u64())
            .fold(0, u64::saturating_add)
    });
    let text = str_param(p, "text");
    let typed = text.map_or(0, |t| t.chars().count() as u64 * 50);
    let settle = opt_u64(p, "clipboard_settle_ms").unwrap_or(paste::PASTE_SETTLE.as_millis() as u64);
    let settled = text.map_or(0, |t| sim_core::paste::pasted_runs(t) as u64).saturating_mul(settle);
    // A repair (`repair_input`, or `repair: true` on an input call) restarts backboardd and waits
    // for SpringBoard (#1177).
    // A scroll's strokes aren't parameters: allow the longest plan.
    let scrolled = if method == "scroll" { sim_core::scroll::LONGEST.as_millis() as u64 } else { 0 };
    // A multi-finger long press's default hold and a drag path's segment times (#1176) aren't
    // top-level `_ms` parameters: allow the longest each can be.
    let scrolled = scrolled.saturating_add(match method {
        "multi_touch" => sim_core::multitouch::MULTI_TOUCH_DURATION_MAX_MS,
        "drag_path" => sim_core::multitouch::DRAG_PATH_MAX_TOTAL_MS,
        // Its defaults aren't parameters either.
        "drag_and_drop" => sim_core::multitouch::DRAG_AND_DROP_MAX_TOTAL_MS,
        // A select's key reports, KEY_GAP apart (#2435): two per step and its modifiers.
        "select" => {
            let steps = opt_u64(p, "count").unwrap_or(1).clamp(1, u64::from(sim_core::textedit::MAX_SELECT_COUNT));
            (steps * 2 + 4) * KEY_GAP.as_millis() as u64
        }
        _ => 0,
    });
    let repairs = p.get("repair").and_then(Value::as_bool).unwrap_or(false) || method == "repair_input";
    let repair = if repairs { (sim_core::dtuhidd::REPAIR_TIMEOUT + Duration::from_secs(15)).as_millis() as u64 } else { 0 };
    Duration::from_millis(ms.saturating_add(typed).saturating_add(settled).saturating_add(repair).saturating_add(scrolled))
}

fn input_method(input: &mut Input, udid: &str, method: &str, p: &Value) -> Result<Value, String> {
    let null = |r: Result<(), String>| r.map(|()| Value::Null);
    match method {
        // Points are upright pixels, as a screenshot shows them, or the panel's with `panel`
        // (`swipe` and `touch`; #943).
        "tap" => {
            crate::backend::refuse_on_bypass("tap", p, "on iOS")?;
            play_on(input, udid, p, &tap_samples(p, TAP_HOLD)?, None)
        }
        "swipe" => {
            crate::backend::refuse_on_bypass("swipe", p, "on iOS")?;
            play_on(input, udid, p, &swipe_samples(p)?, opt_edge(p)?)
        }
        "scroll" => scroll_on(input, udid, p),
        "pinch" | "multi_touch" | "drag_path" | "drag_and_drop" => gesture_on(input, udid, method, p),
        "touch" => {
            let (at, phase) = touch_sample(p)?;
            play_on(input, udid, p, &[Sample { point: at, phase, delay: Duration::ZERO }], opt_edge(p)?)
        }
        "stylus" => {
            let samples = pencil_samples(p)?;
            null(input.run(udid, true, |hid, screen| {
                let screen = screen.ok_or("no screen size")?;
                paced(&samples, |s| hid.pencil(screen.on_panel(s.point, None).0, s.phase).map_err(err))
            }))
        }
        "pointer" => pointer_on(input, udid, p),
        "vision" => vision_on(input, udid, p),
        "rotary" => {
            let delta = crown_delta(p)?;
            input.run(udid, false, |hid, _| hid.crown(delta).map_err(err)).map(|()| json!({"delta": delta}))
        }
        "watch_gesture" => {
            let name = need_str(p, "gesture")?;
            let gesture = WatchGesture::parse(name).ok_or_else(|| format!("unknown gesture `{name}` (double-tap, wrist-flick)"))?;
            null(input.run(udid, false, |hid, _| hid.watch_gesture(gesture).map_err(err)))
        }
        "remote_swipe" => {
            let samples = remote_swipe_samples(p)?;
            null(input.run(udid, false, |hid, _| paced(&samples, |s| hid.remote_touch(s.point, s.phase).map_err(err))))
        }
        "button" => {
            crate::backend::refuse_on_bypass("button", p, "on iOS")?;
            let (button, given) = (button(p, Duration::ZERO)?.0, opt_u64(p, "hold_ms").map(Duration::from_millis));
            input.pressing = Some(button);
            let result = input.run(udid, false, |hid, _| {
                let hold = given.unwrap_or_else(|| button_hold(button, hid.form_factor()));
                hid.button(button, Direction::Down).map_err(err)?;
                sleep(hold);
                hid.button(button, Direction::Up).map_err(err)
            });
            input.pressing = None;
            null(result)
        }
        // US ASCII as key reports; other text pasted through the pasteboard with Cmd+V (#1121);
        // `clear` empties the focused field first with Cmd+A and Backspace (#2435).
        "type" => {
            let text = need_str(p, "text")?;
            sim_core::paste::check_length(text)?;
            if str_param(p, "mode").is_some_and(|m| m != "auto") {
                return Err("`mode` (other than auto) is Android's: iOS types US ASCII as keys and pastes the rest by word".into());
            }
            let clear = opt_bool(p, "clear")?.unwrap_or(false);
            let restore = opt_bool(p, "restore_clipboard")?.unwrap_or(false);
            let settle = opt_u64(p, "clipboard_settle_ms").map_or(paste::PASTE_SETTLE, Duration::from_millis);
            refuse_stock_keys("type", p)?;
            crate::backend::run(
                "type",
                sim_core::platform::Platform::Ios,
                p,
                input,
                |_| None,
                (
                    |_| Ok(()),
                    |input, ()| {
                        let set = input.set.clone();
                        let board = paste::Simctl { set: set.as_deref(), udid };
                        let restored = input.run(udid, false, |hid, _| {
                            if clear {
                                send_keys(hid, &sim_core::textedit::ios_clear_events())?;
                            }
                            paste::type_text(text, restore, &mut || std::thread::sleep(settle), &board, &mut |keys| send_keys(hid, keys))
                        })?;
                        Ok(match restored {
                            None => Value::Null,
                            Some(r) => restore_report(&r, settle),
                        })
                    },
                ),
                (|_| Err(no_stock_keys("type")), |_, ()| Err(no_stock_keys("type"))),
            )
        }
        // Extends the selection in the focused field with key chords (#2435).
        "select" => {
            let extent = sim_core::textedit::Extent::parse(str_param(p, "extent").unwrap_or("all"))?;
            let count = opt_u64(p, "count").unwrap_or(1).min(u64::from(sim_core::textedit::MAX_SELECT_COUNT)) as u32;
            let keys = sim_core::textedit::ios_select_events(extent, count);
            refuse_stock_keys("select", p)?;
            crate::backend::run(
                "select",
                sim_core::platform::Platform::Ios,
                p,
                input,
                |_| None,
                (|_| Ok(()), |input, ()| null(input.run(udid, false, |hid, _| send_keys(hid, &keys)))),
                (|_| Err(no_stock_keys("select")), |_, ()| Err(no_stock_keys("select"))),
            )
        }
        "key" => {
            if p.get("android_keycode").is_some_and(|v| !v.is_null()) {
                return Err("`android_keycode` is Android only; on iOS press a key by HID `usage`".into());
            }
            crate::backend::refuse_on_bypass("key", p, "on iOS")?;
            refuse_android_key_params(p)?;
            let usage = opt_u64(p, "usage").ok_or("missing number parameter `usage`")? as u32;
            let keys = [KeyEvent { usage, direction: Direction::Down }, KeyEvent { usage, direction: Direction::Up }];
            null(input.run(udid, false, |hid, _| send_keys(hid, &keys)))
        }
        "repair_input" => input.repair_input(udid),
        other => Err(format!("`{other}` isn't an input method")),
    }
}

/// `key` on iOS presses a HID `usage` once: `modifiers`, `long_press` and `hold_ms` belong to
/// Android's `android_keycode`, so they are an error here, not silently ignored.
fn refuse_android_key_params(p: &Value) -> Result<(), String> {
    for name in ["modifiers", "long_press", "hold_ms"] {
        if p.get(name).is_some_and(|v| !v.is_null()) {
            return Err(format!("`{name}` is Android only (with `android_keycode`); on iOS `key` presses a HID `usage` once"));
        }
    }
    Ok(())
}

/// Why `method` (`type`, `select`) has no stock path on iOS: simctl sends no key input.
fn no_stock_keys(method: &str) -> String {
    crate::observe::coded(
        crate::observe::code::UNSUPPORTED,
        format!("`{method}` has no stock path on iOS: simctl sends no key input; use backend native or auto"),
    )
}

/// `backend: stock` on a key method with no stock path answers `unsupported` before anything runs.
fn refuse_stock_keys(method: &str, p: &Value) -> Result<(), String> {
    if str_param(p, "backend") == Some("stock") { Err(no_stock_keys(method)) } else { Ok(()) }
}

/// `clipboard_get` (#162): the pasteboard's plain text, as {text}.
fn clipboard_get(board: &dyn paste::Pasteboard) -> Result<Value, String> {
    Ok(json!({ "text": board.get()? }))
}

/// `clipboard_set` (#162): puts `text` on the pasteboard and reads it back, as `type` does before
/// a paste, so a set the locale garbled is an error, not a silent change.
fn clipboard_set(board: &dyn paste::Pasteboard, text: &str) -> Result<Value, String> {
    sim_core::clipboard::check_text(text)?;
    board.set(text)?;
    sim_core::clipboard::check_readback(text, &board.get()?)?;
    Ok(Value::Null)
}

/// Devices whose accessibility helper couldn't be had for `defaults` (#2744), by device set and
/// UDID, with when and whether it lasts ([`retries_helper`]): their `defaults` runs as the stock
/// tool meanwhile, without paying for another start.
static NO_DEFAULTS_HELPER: std::sync::Mutex<Vec<NoHelper>> = std::sync::Mutex::new(Vec::new());

/// A device set, a UDID, when its helper failed to start, and whether that lasts.
type NoHelper = (Option<String>, String, std::time::Instant, bool);

/// How long the helper gets to answer a `defaults` before the call goes on without it: well under
/// the 10 s a stock spawn is allowed, so a stuck call stays near that.
const DEFAULTS_HELPER_WITHIN: Duration = Duration::from_secs(4);
/// The least a stock `defaults` after the helper is given when the caller set a limit.
const DEFAULTS_STOCK_AT_LEAST: Duration = Duration::from_secs(2);
/// How long a helper that failed to start (not for a lasting reason) is left alone.
const DEFAULTS_HELPER_RETRY_AFTER: Duration = Duration::from_secs(300);

/// Whether a start failure `e` (coded) lasts: a runtime the helper isn't built for, or one it
/// can't be built for, stays so. Anything else (not booted, a helper slow to listen on a loaded
/// host) is tried again after [`DEFAULTS_HELPER_RETRY_AFTER`].
fn start_failure_lasts(e: &str) -> bool {
    [crate::observe::code::UNSUPPORTED, crate::observe::code::NOT_BUILT].iter().any(|code| e.starts_with(&format!("{code}: ")))
}

/// Whether to ask the helper again after a start failure `since` ago that `lasts` or not.
fn retries_helper(lasts: bool, since: Duration) -> bool {
    !lasts && since >= DEFAULTS_HELPER_RETRY_AFTER
}

/// The device's `defaults` with `args`: stdout and stderr (#2744). In a process that keeps the
/// device's accessibility helper across calls (a server: `crate::holds_across_calls`) the helper
/// answers what `defaults` prints through CFPreferences, one socket round trip instead of a spawn
/// (100 to 240 ms), within [`DEFAULTS_HELPER_WITHIN`]; the first call starts the helper. A one-shot
/// call, a form the helper leaves to the stock tool (`ios_ax::defaults_left_to_stock`, or its own
/// answer), a device whose helper couldn't be had, and a read it didn't answer run the device's own
/// `defaults`, given what is left of `within` when there is a limit. A write or delete it was sent
/// and didn't answer fails instead: it could still land after the stock tool's.
/// The simulator's appearance now, `light` or `dark`, read through cfprefsd in the device (fresh,
/// unlike the plist on disk); the style never set is light.
pub(crate) fn appearance_now(s: &mut Session, p: &Value) -> Result<&'static str, String> {
    use sim_core::awake::{IOS_STYLE_DOMAIN, IOS_STYLE_KEY, ios_style};
    let args = ["read".to_owned(), IOS_STYLE_DOMAIN.to_owned(), IOS_STYLE_KEY.to_owned()];
    let (out, _) = run_defaults(s.set()?.as_deref(), &s.device(p)?, &args, None)?;
    Ok(ios_style(&out))
}

fn run_defaults(set: Option<&str>, d: &Device, args: &[String], within: Option<Duration>) -> Result<(String, String), String> {
    use crate::observe_ios::DefaultsFailure;
    use sim_core::a11y::ios_ax::{self, Defaults, Fallback};
    let started = std::time::Instant::now();
    let udid = d.udid();
    let mut skipped = NO_DEFAULTS_HELPER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    skipped.retain(|(_, _, at, lasts)| !retries_helper(*lasts, at.elapsed()));
    let skip = skipped.iter().any(|(s, u, ..)| s.as_deref() == set && *u == udid);
    drop(skipped);
    if crate::holds_across_calls() && !skip && ios_ax::defaults_left_to_stock(args).is_none() {
        let budget = within.map_or(DEFAULTS_HELPER_WITHIN, |w| w.min(DEFAULTS_HELPER_WITHIN));
        match crate::observe_ios::defaults(set.map(str::to_owned), &udid, args, budget) {
            Ok(Defaults::Printed { out, err }) => return Ok((out, err)),
            Ok(Defaults::Stock(_)) | Err(DefaultsFailure::Untouched(_)) => {}
            Err(DefaultsFailure::Start(e)) => {
                eprintln!("simee: {udid}'s defaults run as the stock tool: {e}");
                let lasts = start_failure_lasts(&e);
                let mut skipped = NO_DEFAULTS_HELPER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                skipped.push((set.map(str::to_owned), udid.clone(), std::time::Instant::now(), lasts));
            }
            Err(DefaultsFailure::Unanswered(e)) => match ios_ax::after_unanswered(args) {
                Fallback::Stock => {}
                Fallback::Fail => {
                    return Err(format!(
                        "the device's accessibility helper took the `defaults {}` and didn't answer: {e}; the stock tool wasn't run, \
                         since the helper's change could still land after it",
                        args.first().map_or("", String::as_str)
                    ));
                }
            },
        }
    }
    let out = match within {
        Some(t) => d.exec_within("defaults", args, &[], t.saturating_sub(started.elapsed()).max(DEFAULTS_STOCK_AT_LEAST)),
        None => d.exec("defaults", args, &[]),
    }
    .map_err(err)?;
    Ok((out.stdout, out.stderr))
}

/// Where `locale` keeps what the device's global domain held before its first set (#164), so a
/// reset can write it back: in the device's own data directory, gone with the device.
fn locale_saved_path(d: &Device) -> std::path::PathBuf {
    Path::new(&d.data_path()).join("simee").join("locale-saved.json")
}

/// `locale` (#164): the device's languages, region format, an app's languages, the time zone and
/// right-to-left, through the device's own `defaults` and `launchctl`, each read back
/// (`sim_core::locale::ios_apply`). Apps pick each up when they launch.
fn locale(set: Option<&str>, d: &Device, p: &Value) -> Result<Value, String> {
    use sim_core::locale::{Change, Request, Wanted};
    let reset = opt_bool(p, "reset")?.unwrap_or(false);
    let req = Request::new(sim_core::platform::Platform::Ios, need_str(p, "setting")?, p.get("value"), reset, str_param(p, "bundle_id"))?;
    if let Change::Set(Wanted::Zone(zone)) = &req.change {
        // The device takes any TZ and reads an unknown one as UTC, so the name is checked against
        // the host's zoneinfo, which the simulator's matches.
        let db = Path::new("/usr/share/zoneinfo");
        if db.is_dir() && !db.join(zone).is_file() {
            return Err(format!("`{zone}` isn't a time zone in the host's /usr/share/zoneinfo (the device reads an unknown TZ as UTC)"));
        }
    }
    if d.state() != DeviceState::Booted {
        return Err("boot the device first: `locale` runs the device's own defaults and launchctl".into());
    }
    let path = locale_saved_path(d);
    let mut run = |program: &str, args: &[String]| {
        if program == "defaults" {
            return run_defaults(set, d, args, Some(Duration::from_secs(10)));
        }
        if program == "launchctl" {
            return crate::launchctl_helper::run(d, args, &[], Duration::from_secs(10));
        }
        d.exec_within(program, args, &[], Duration::from_secs(10)).map(|o| (o.stdout, o.stderr)).map_err(err)
    };
    // Held across the read, the device's defaults and the write, so a concurrent call can't drop
    // an original this one saved (or the reverse).
    let (out, kept) = sim_core::locale::update_saved(&path, |saved| sim_core::locale::ios_apply(&mut run, &req, saved));
    let out = out?;
    kept.map_err(|e| format!("keeping what the device's languages were ({}): {e}", path.display()))?;
    Ok(out)
}

/// `accessibility` (`Some` request) and `accessibility_reset` (`None`) on an iOS device (#674):
/// `InvertColorsEnabled` in the device's `com.apple.Accessibility` domain, through its own
/// `defaults`; every other field answers unavailable with its reason.
fn accessibility(set: Option<&str>, d: &Device, req: Option<sim_core::accessibility::Request>) -> Result<Value, String> {
    use sim_core::accessibility as a;
    struct Defaults<'a>(Option<&'a str>, &'a Device);
    impl a::Exec for Defaults<'_> {
        fn run(&mut self, argv: &sim_core::android_settings::Argv) -> Result<String, String> {
            let out = self.read(argv)?;
            if out.contains("rror") { Err(out.trim().to_owned()) } else { Ok(out) }
        }

        fn read(&mut self, argv: &sim_core::android_settings::Argv) -> Result<String, String> {
            let (program, args) = argv.split_first().ok_or("an empty command")?;
            let (out, stderr) = if program == "defaults" {
                run_defaults(self.0, self.1, args, Some(Duration::from_secs(10)))?
            } else {
                let o = self.1.exec_within(program, args, &[], Duration::from_secs(10)).map_err(err)?;
                (o.stdout, o.stderr)
            };
            Ok(format!("{out}{stderr}"))
        }
    }
    if let Some(req) = &req {
        // Refused before the device is asked anything, as on Android.
        a::check(sim_core::platform::Platform::Ios, 0, req)?;
    }
    if d.state() != DeviceState::Booted {
        return Err("boot the device first: `accessibility` runs the device's own defaults".into());
    }
    let mut sh = Defaults(set, d);
    match req {
        Some(req) => a::apply(&mut sh, sim_core::platform::Platform::Ios, 0, &req),
        None => a::reset(&mut sh, sim_core::platform::Platform::Ios, 0),
    }
}

/// `keyboard_layout` (#1244): the hardware keyboard's layout through the device's own `defaults`
/// (`sim_core::keyboard_layout::apply`), what it had kept for `restore` in the device's data
/// directory, then the Darwin notification the keyboard rereads its preferences on and the switch
/// to the layout's language through the device's bridge (`setKeyboardLanguage:`, #1830), which is
/// what makes keys type it. `host` follows the Mac's current keyboard input source. A set with
/// `save: false` keeps nothing for a plain `restore`, and a `restore` given `restore_to` (a read's)
/// writes exactly that back, leaving the saved state alone: the desktop's follow (#1244).
fn keyboard_layout(set: Option<&str>, d: &Device, p: &Value) -> Result<Value, String> {
    use sim_core::keyboard_layout as kl;
    let wanted = kl::wanted(str_param(p, "layout"), || {
        let out = std::process::Command::new("defaults")
            .args(["read", "com.apple.HIToolbox", "AppleCurrentKeyboardLayoutInputSourceID"])
            .output()
            .map_err(|e| format!("reading the host's keyboard input source (defaults): {e}"))?;
        kl::host_source(&String::from_utf8_lossy(&out.stdout))
    })?;
    let restore_to = p.get("restore_to").filter(|v| !v.is_null()).map(kl::restore_to).transpose()?;
    if restore_to.is_some() && wanted != kl::Wanted::Restore {
        return Err("`restore_to` goes with `layout: \"restore\"`".into());
    }
    let save = p.get("save").and_then(Value::as_bool).unwrap_or(true);
    if !save && !matches!(wanted, kl::Wanted::Set { .. }) {
        return Err("`save: false` goes with a set (a layout name, an input source or `host`)".into());
    }
    if d.state() != DeviceState::Booted {
        return Err("boot the device first: `keyboard_layout` runs the device's own defaults".into());
    }
    let path = Path::new(&d.data_path()).join("simee").join("keyboard-layout-saved.json");
    let mut run = |program: &str, args: &[String]| {
        if program == "defaults" {
            return run_defaults(set, d, args, Some(Duration::from_secs(10)));
        }
        d.exec_within(program, args, &[], Duration::from_secs(10)).map(|o| (o.stdout, o.stderr)).map_err(err)
    };
    let note = kl::note(wanted);
    // The whole write, notification and switch runs under the device's saved-state lock, so two
    // sets on one device (threads or simee processes) can't interleave their writes and switches.
    let (out, kept) = sim_core::locale::update_saved(&path, |file| -> Result<kl::Outcome, String> {
        // `restore_to` and `save: false` work on their own copy, so the file stays as it was.
        let mut own = restore_to.unwrap_or_default();
        let saved = if own.is_empty() && save { file } else { &mut own };
        let mut out = kl::apply(&mut run, wanted, saved)?;
        // The defaults alone don't move the keyboard in use (#1830): the bridge rereads them on the
        // notification, then the switch Simulator makes moves it, and apps follow within SETTLE. A
        // switch made before the bridge reread saves its old list over ours: write again, wait longer.
        for attempt in 1..=2u32 {
            if out.changed {
                d.post_notification(kl::CHANGED).map_err(err)?;
            }
            let Some(locale) = out.switch_to.clone() else { break };
            std::thread::sleep(kl::REREAD * attempt);
            d.set_keyboard_language(&locale).map_err(err)?;
            std::thread::sleep(kl::SETTLE);
            kl::reread(&mut run, &mut out)?;
            if out.took() {
                break;
            }
            if attempt == 2 {
                return Err(format!(
                    "the device switched its keyboard to `{locale}` but saved its own keyboards over simee's: `AppleKeyboards` reads \
                     {:?}, not {:?} first; run the call again",
                    out.keyboards, out.wrote
                ));
            }
            let (commands, previous) = (std::mem::take(&mut out.commands), std::mem::take(&mut out.previous));
            out = kl::apply(&mut run, wanted, saved)?;
            out.commands.splice(0..0, commands);
            out.previous = previous;
        }
        Ok(out)
    });
    let out = out?;
    kept.map_err(|e| format!("keeping what the device's keyboards were ({}): {e}", path.display()))?;
    let known: Vec<&str> = kl::LAYOUTS.iter().map(|l| l.name).collect();
    let mut answer = json!({
        "layout": out.layout,
        "hw": out.hw,
        "input_source": out.input_source,
        "keyboards": out.keyboards,
        "previous": out.previous,
        "commands": out.commands,
        "switched_to": out.switch_to,
        "known": known,
    });
    if wanted == kl::Wanted::Read {
        answer["restore_to"] = json!(out.state);
    }
    if let Some(note) = note {
        answer["note"] = json!(note);
    }
    Ok(answer)
}

/// `add_media` (#163): photos and videos from host files into the device's Photos library through
/// `simctl addmedia` (in the device's own set), every file checked on the host first.
fn add_media(d: &Device, p: &Value) -> Result<Value, String> {
    let files = crate::android_media::host_files(p, sim_core::platform::Platform::Ios, None)?;
    if d.state() != DeviceState::Booted {
        return Err("boot the device first: `simctl addmedia` adds to a booted device's Photos library".into());
    }
    let mut cmd = simctl_for(d);
    cmd.args(["addmedia", &d.info().udid]).args(files.iter().map(|f| &f.path));
    let out = cmd.output().map_err(|e| format!("xcrun simctl: {e}"))?;
    if !out.status.success() {
        return Err(format!("simctl addmedia: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let added: Vec<Value> = files.iter().map(crate::android_media::describe).collect();
    Ok(json!({"added": added, "note": "each file is in the device's Photos library; the photo picker lists it"}))
}

/// `type`'s answer when `restore_clipboard` was asked for: the pasteboard's text is back (a call
/// that couldn't read or restore it is an error), `not_restored` names the types that weren't (an image, alone or
/// in a mixed item), and `reason` says why `pbinfo` couldn't tell what else it held (#1174).
fn restore_report(restore: &sim_core::pasteboard::Restore, settle: Duration) -> Value {
    let mut out = json!({"clipboard_restored": true, "settle_ms": settle.as_millis() as u64});
    let Some(note) = restore.note() else {
        out["note"] = json!("the old pasteboard was put back after settle_ms; an app that reads it later would paste the old text");
        return out;
    };
    out["note"] = json!(note);
    if restore.reason.is_some() && restore.lost.is_empty() {
        out["not_restored"] = json!(["unknown"]);
    } else if !restore.lost.is_empty() {
        out["not_restored"] = json!(restore.lost);
    }
    if let Some(reason) = &restore.reason {
        out["reason"] = json!(reason);
    }
    out
}

/// The CarPlay screen's size: the car display simee attaches on this plan's runtime.
fn carplay_screen(plan: sim_core::carplay::Plan) -> Size {
    Size::new(f64::from(plan.width), f64::from(plan.height))
}

/// Whether `carplay on` (or `off`) on `device` puts in (or takes out) the CarPlayApp shim. `on`
/// refuses a device CarPlay can't attach to before anything is built or injected, so an iPad on
/// iOS 27 hears that CarPlay needs an iPhone instead of a shim or SDK error. `off` doesn't refuse:
/// detaching says so, and a shim left in launchd still comes out.
fn carplay_needs_shim(device: &sim_core::device::DeviceInfo, on: bool) -> Result<bool, String> {
    if on {
        return sim_core::carplay::device_plan(device).map(|plan| plan.shim);
    }
    Ok(sim_core::carplay::plan(&device.runtime_id).is_ok_and(|plan| plan.shim))
}

/// Puts the CarPlayApp shim an iOS 27 runtime needs ([`crate::carplay_shim`]) into the device, or
/// takes it out (stopping the CarPlayApp still running: [`crate::carplay_shim::detached`]), holding
/// the device's launchd environment lock ([`crate::launchd_env::hold`]).
fn carplay_shim(device: &Device, on: bool) -> Result<(), String> {
    use crate::carplay_shim as shim;
    let mut launchctl =
        |args: &[String], env: &[(String, String)]| crate::launchctl_helper::run(device, args, env, crate::launchd_env::TIMEOUT);
    let staged = if on {
        let built = sim_netshape::c_dylib(shaper_sdk(device)?, shim::BUILD_NAME, shim::SOURCE, shim::BUILD_FLAGS)?;
        Some(shim::stage(Path::new(&device.data_path()), &built)?)
    } else {
        None
    };
    crate::launchd_env::locked(&device.info().udid, Path::new(&device.data_path()), || match &staged {
        Some(staged) => {
            shim::inject(&mut launchctl, staged)?;
            shim::prune(&mut launchctl, Path::new(&device.data_path()), staged);
            Ok(())
        }
        None => shim::detached(&mut launchctl),
    })
}

/// `carplay off`: detaches the display, then (on a runtime with the shim) stops CarPlayApp and takes
/// the shim out. The shim comes out even when detaching fails part way (#1060): the first error
/// wins. CarPlayApp is stopped after the display is gone (launchd keeps it alive while CarPlay is
/// enabled, so an earlier kill is undone), and before the device's shutdown, so it isn't killed
/// there on its exit timeout with a crash report (#1084, #1180).
fn carplay_off(device: &Device, shim: bool) -> Result<(), String> {
    let detached = device.set_carplay(false).map_err(err);
    let removed = if shim { carplay_shim(device, false) } else { Ok(()) };
    detached.and(removed)
}

/// Before a shutdown: detaches CarPlay from a device whose CarPlayApp is still running, so the
/// shutdown doesn't stop it through launchd and leave a SIGTERM-timeout crash report (#1180; iOS
/// 27's CarPlayApp ignores SIGTERM). Best effort: a device that can't be asked is shut down anyway.
pub(crate) fn carplay_before_shutdown(device: &Device) {
    let info = device.info();
    if !carplay_needs_shim(&info, false).unwrap_or(false) || sim_core::carplay::device_plan(&info).is_err() {
        return;
    }
    let mut launchctl =
        |args: &[String], env: &[(String, String)]| crate::launchctl_helper::run(device, args, env, crate::launchd_env::TIMEOUT);
    if crate::carplay_shim::app_running(&mut launchctl).unwrap_or(false) {
        let _ = carplay_off(device, true);
    }
}

/// Shuts a device down the way `shutdown` does: CarPlay first (`carplay_before_shutdown`), so no
/// path leaves the SIGTERM-timeout crash report (#1180). The desktop's shut down button, a reboot
/// for `network_shape` and deleting a parked device go through this too.
pub fn shutdown_device(device: &Device) -> Result<(), String> {
    carplay_before_shutdown(device);
    device.shutdown().map_err(err)
}

/// How advice names `device` in a command: its UDID, plus `--set <set>` when it isn't in the
/// default set (#2381).
fn device_arg(device: &Device) -> String {
    sim_core::device_stuck::device_arg(&device.udid(), &device.data_path(), std::env::var("HOME").ok().as_deref())
}

/// A failed plain `shutdown`'s error, with the way out when the device is stuck in a state only
/// `--force` gets it out of (#2381).
fn with_way_out(device: &Device, e: String) -> String {
    match sim_core::device_stuck::shutdown_advice(&device_arg(device), device.state()) {
        Some(advice) => format!("{e}; {advice}"),
        None => e,
    }
}

/// How long `shutdown --force` gives the service's own shutdown call (#2381).
const FORCE_SHUTDOWN_CALL: Duration = Duration::from_secs(20);

/// How long `shutdown --force` waits for the device to reach Shutdown after each step (#2381).
const FORCE_SHUTDOWN_SETTLE: Duration = Duration::from_secs(10);

/// `shutdown --force` (#2381): for a device stuck in Creating, Shutting Down or Unknown, where a
/// plain shutdown only gets the service's "current state" error. Records this device's own
/// `launchd_sim` (found by its UDID; no other device's process is touched) and its process tree by
/// pid and start time, asks the service to shut the device down (bounded, whatever its state),
/// then stops every recorded process still running ([`sim_core::device_stuck::force_stop`]): a
/// service that shuts a wedged device down itself leaves its SpringBoard, apps and daemons
/// running. Returns `swept` (processes stopped after the service's call) and `killed` (of those,
/// the ones that needed SIGKILL). Still stuck after both: the error names the service restart,
/// which simee never does itself (it stops every simulator on the host).
fn force_shutdown(device: &Device) -> Result<Value, String> {
    let info = device.info();
    if device.state() == DeviceState::Shutdown {
        return Ok(json!({"swept": 0, "killed": 0}));
    }
    if device.state() == DeviceState::Booted && !carplay_before_force(device) {
        eprintln!(
            "simee: forced shutdown of {} ({}): CarPlay's detach didn't answer within {} s (is its launchd_sim stopped?); \
             going on without it",
            info.name,
            info.udid,
            sim_core::device_stuck::FORCE_BEFORE_SWEEP.as_secs()
        );
    }
    let root = sim_coresim::procs::launchd_sim(&info.udid);
    let forced = sim_core::device_stuck::force_stop(&mut ForceIos(device), root);
    let swept = forced.swept;
    if swept.swept > 0 {
        // A farm's log shows the forced stop happened, and how much of the tree it took.
        eprintln!(
            "simee: forced shutdown of {} ({}): stopped {} of the {} processes recorded from its launchd_sim's tree (pid {}) \
             still running after the service's shutdown, {} of them with SIGKILL after {} s",
            info.name,
            info.udid,
            swept.swept,
            swept.recorded,
            root.unwrap_or_default(),
            swept.killed,
            sim_core::device_stuck::FORCE_TERM_GRACE.as_secs()
        );
    }
    if forced.shut_down {
        return Ok(json!({"swept": swept.swept, "killed": swept.killed}));
    }
    let mut e = sim_core::device_stuck::force_failed(&info.name, &device_arg(device), device.state());
    if swept.swept > 0 {
        e.push_str(&format!(" (stopped {} leftover processes of its tree)", swept.swept));
    }
    let abandoned = matches!(forced.asked, Err(sim_coresim::Error::TimedOut { .. }));
    if let Err(asked) = forced.asked {
        e.push_str(&format!(" (the service's shutdown: {asked})"));
    }
    if abandoned {
        // A service call still running when its bound passed is held as abandoned host-wide.
        e.push_str(
            "; while that call stays unanswered, other devices' boots on this host can report the service as stuck until it returns",
        );
    }
    Err(e)
}

/// `shutdown --force`'s CarPlay detach ([`carplay_before_shutdown`]) on its own thread, bounded by
/// [`sim_core::device_stuck::FORCE_BEFORE_SWEEP`] (#2800): it calls into the device, and a stopped
/// or wedged `launchd_sim` never answers, so the sweep that stops it would never run. Whether it
/// answered in time; one that didn't is left on its thread and fails once the sweep stops the
/// `launchd_sim` it waits on.
fn carplay_before_force(device: &Device) -> bool {
    let device = device.sendable();
    sim_core::device_stuck::bounded(sim_core::device_stuck::FORCE_BEFORE_SWEEP, move || {
        carplay_before_shutdown(&device.into_device());
    })
    .is_some()
}

/// `shutdown --force`'s host for an iOS device: the simulator service's calls and the host's
/// process table, signaled through rustix.
struct ForceIos<'a>(&'a Device);

impl sim_core::device_stuck::ForceHost for ForceIos<'_> {
    type Asked = Result<(), sim_coresim::Error>;
    fn table(&mut self) -> Vec<sim_core::park::Row> {
        sim_coresim::procs::park_table()
    }
    fn row(&mut self, pid: i32) -> Option<sim_core::park::Row> {
        sim_coresim::procs::park_row(pid)
    }
    fn signal(&mut self, pid: i32, sig: sim_core::device_stuck::Sig) {
        use rustix::process::{Pid, Signal, kill_process};
        let sig = match sig {
            sim_core::device_stuck::Sig::Term => Signal::TERM,
            sim_core::device_stuck::Sig::Kill => Signal::KILL,
        };
        if let Some(pid) = Pid::from_raw(pid) {
            let _ = kill_process(pid, sig);
        }
    }
    fn pause(&mut self, d: Duration) {
        sleep(d);
    }
    fn ask_service(&mut self) -> Self::Asked {
        self.0.shutdown_within(FORCE_SHUTDOWN_CALL)
    }
    fn settled(&mut self) -> bool {
        reached_shutdown(self.0, FORCE_SHUTDOWN_SETTLE)
    }
}

/// Whether `device` reaches Shutdown within `within`, looking every 100 ms.
fn reached_shutdown(device: &Device, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if device.state() == DeviceState::Shutdown {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
}

/// `carplay on`'s check, on a runtime with the shim, that CarPlayApp is running once the display is
/// attached ([`crate::carplay_shim::ensure_running`]): the restart an `on` over an attached CarPlay
/// relies on isn't left to launchd's keep-alive alone (#1180).
fn carplay_app_ready(device: &Device) -> Result<(), String> {
    let (udid, data) = (device.info().udid, device.data_path());
    let launchctl =
        |args: &[String], env: &[(String, String)]| crate::launchctl_helper::run(device, args, env, crate::launchd_env::TIMEOUT);
    // The device's launchd environment lock is held for each launchctl call, not across the waits
    // (up to 12 s, a kickstart, 12 s more): `network_shape`'s inject, `carplay off` and the
    // shutdown hook take it too.
    let mut locked =
        |args: &[String], env: &[(String, String)]| crate::launchd_env::locked(&udid, Path::new(&data), || launchctl(args, env));
    crate::carplay_shim::ensure_running(&mut locked)
}

/// Plays samples on a built-in screen: the main digitizer, or the screen `screen_id` names (an
/// iPhone Duo's inner screen).
fn play(hid: &Hid, screen: Touched, samples: &[Sample], edge: Option<ScreenEdge>) -> Result<(), String> {
    paced(samples, |s| {
        let (at, edge) = screen.on_panel(s.point, edge);
        match (screen.id, edge) {
            (Some(id), edge) => hid.screen_touch(id, at, s.phase, edge),
            (None, Some(edge)) => hid.edge_touch(at, s.phase, edge),
            (None, None) => hid.touch(at, s.phase),
        }
        .map_err(err)
    })
}

/// Sends `samples` at their deadlines from the first ([`pace_samples`]), so the time each send
/// takes and each oversleep on a busy host don't add up: a 300 ms swipe stays 300 ms.
fn paced(samples: &[Sample], send: impl FnMut(&Sample) -> Result<(), String>) -> Result<(), String> {
    let started = Instant::now();
    pace_samples(samples, || started.elapsed(), sleep, send)
}

/// Plays touch samples on the screen the `display` parameter names: the one in use (an iPhone
/// Duo's inner screen when it is unfolded), an iPhone Duo's `outer` or `inner` one, or the CarPlay
/// screen; with an `edge`, as a touch that comes in from that edge of the device's screen.
fn play_on(input: &mut Input, udid: &str, p: &Value, samples: &[Sample], edge: Option<ScreenEdge>) -> Result<Value, String> {
    let (which, panel) = (display(p)?, opt_panel(p)?);
    let carplay = which == duo::Display::CarPlay;
    if carplay && edge.is_some() {
        return Err("`edge` is for the device's own screen, not CarPlay's".into());
    }
    let car = if carplay { input.carplay_screen(udid)? } else { Size::new(0.0, 0.0) };
    let played = input.run_on(udid, (!carplay).then_some(which), panel, |hid, screen| match screen {
        Some(screen) => play(hid, screen.facing(panel), samples, edge),
        None => paced(samples, |s| hid.carplay_touch(car.normalize(s.point), s.phase).map_err(err)),
    });
    played.map(|()| Value::Null)
}

/// `scroll` (#1243). On an iPad's main screen, as a trackpad scrolls ([`wheel_on`]); elsewhere,
/// or where the pointer service can't scroll, as planned touch drags on the screen in use
/// ([`sim_core::scroll`]): the plan needs that screen's size (upright, or the panel's with
/// `panel`), so it is made on the input worker. An iPhone takes the pointer service's scroll and
/// scrolls nothing (iOS 26.5 and 27.2), so it always drags. `display: carplay` drags on the car
/// screen in its own pixels ([`sim_core::scroll::carplay`], #2293).
fn scroll_on(input: &mut Input, udid: &str, p: &Value) -> Result<Value, String> {
    let (which, panel) = (display(p)?, opt_panel(p)?);
    let (at, dx, dy) = scroll_params(p)?;
    if which == duo::Display::CarPlay {
        // Planned and led in the car screen's own pixels and scale (2x, under a 3x phone), then
        // touched through its HID service as `play_on` does (#2293).
        let (strokes, samples) = sim_core::scroll::carplay(input.carplay_screen(udid)?, at, dx, dy)?;
        input.run_on(udid, None, panel, |hid, _| paced(&samples, |s| hid.carplay_touch(s.point, s.phase).map_err(err)))?;
        return Ok(json!({"strokes": strokes, "via": "drag"}));
    }
    if which == duo::Display::Active
        && !panel
        && let Some(answer) = wheel_on(input, udid, at, dx, dy)?
    {
        return Ok(answer);
    }
    let mut strokes = 0;
    input.run_on(udid, Some(which), panel, |hid, screen| {
        let screen = screen.ok_or("no screen size")?.facing(panel);
        let plan = sim_core::scroll::plan(screen.size(), at, dx, dy)?;
        strokes = plan.len();
        // A scroll view follows the finger only past UIKit's pan threshold: lead past it, in the
        // touched screen's pixels (#2293).
        let slop = sim_core::scroll::ios_slop(screen.scale, hid.scale());
        play(hid, screen, &sim_core::scroll::samples(&plan, slop), None)
    })?;
    Ok(json!({"strokes": strokes, "via": "drag"}))
}

/// `scroll` on an iPad as a trackpad does it: the pointer moves to `at` (as `pointer` moves it),
/// then a phased scroll of `(dx, dy)` pixels in points goes to the pointer service
/// ([`sim_core::scroll::wheel`]), resting before it ends so the content doesn't coast. `None`
/// (drag instead) on anything but an iPad, while `pointer` holds a button (on this process, or on
/// another: the device's [`PointerMark`] says so, #2192), or where the runtime
/// can't scroll the pointer ([`Hid::can_pointer_scroll`], checked before the pointer moves, so a
/// device that drags never homes it). The device's pointer mark ([`PointerMark`]) is held from the
/// move to the scroll's end, so another simee process's pointer can't move in between. A failure
/// after the scroll began still ends it ([`sim_core::scroll::send_wheel`]).
fn wheel_on(input: &mut Input, udid: &str, at: Point, dx: f64, dy: f64) -> Result<Option<Value>, String> {
    let boot = input.boot(udid)?;
    if !matches!(input.pointer.get(boot), Held::Nothing) {
        return Ok(None);
    }
    let scale = match input.run(udid, false, |hid, _| Ok(hid.can_pointer_scroll().map(|()| hid.scale())))? {
        Ok(scale) if scale > 0.0 => scale,
        Ok(_) => 1.0,
        Err(sim_coresim::Error::Unavailable(_) | sim_coresim::Error::Invalid(_)) => return Ok(None),
        Err(other) => return Err(err(other)),
    };
    let plan = sim_core::scroll::wheel(dx / scale, dy / scale);
    if plan.is_empty() {
        return Ok(Some(json!({"strokes": 0, "via": "wheel"})));
    }
    let Some(mut mark) = hold_mark(input, boot)? else {
        return Ok(None);
    };
    pointer_marked(input, udid, &json!({"x": at.x, "y": at.y}), &mut mark)?;
    let sent = input.run(udid, false, |hid, _| {
        let started = Instant::now();
        match sim_core::scroll::send_wheel(&plan, || started.elapsed(), sleep, |e| hid.pointer_scroll(e.dx, e.dy, e.phase)) {
            Ok(()) => Ok(true),
            Err(WheelStopped { error: sim_coresim::Error::Unavailable(_), sent: 0 }) => Ok(false),
            Err(stopped) => Err(err(stopped.error)),
        }
    })?;
    Ok(sent.then(|| json!({"strokes": 1, "via": "wheel"})))
}

/// `pinch`, `multi_touch`, `drag_path` and `drag_and_drop` (#1176), planned on the screen in use as `scroll` is
/// ([`sim_core::multitouch`]): the plan needs that screen's size, so the parameters are read on
/// the input worker, and anything refused is refused before any input. Two fingers go through the
/// HID builder's second point, three to five as that message with more finger events
/// ([`Hid::touch_fingers`]).
fn gesture_on(input: &mut Input, udid: &str, method: &str, p: &Value) -> Result<Value, String> {
    use sim_core::multitouch::{Frame, pace_frames, plan_drag_and_drop, plan_drag_path, plan_multi_touch, plan_pinch};
    let (which, panel) = (display(p)?, opt_panel(p)?);
    if which == duo::Display::CarPlay {
        return Err(format!("`{method}` is for the device's own screen, not CarPlay's"));
    }
    let fingers = |hid: &Hid, screen: Touched, frames: &[Frame]| {
        let started = Instant::now();
        pace_frames(
            frames,
            || started.elapsed(),
            sleep,
            |f| {
                let points: Vec<_> = f.points.iter().map(|&p| screen.on_panel(p, None).0).collect();
                hid.touch_fingers(screen.id, &points, f.phase).map_err(err)
            },
        )
    };
    let mut answer = Value::Null;
    input.run_on(udid, Some(which), panel, |hid, screen| {
        let screen = screen.ok_or("no screen size")?.facing(panel);
        match method {
            "pinch" => {
                let pinch = plan_pinch(&crate::params::pinch_request(p)?, screen.size())?;
                answer = crate::params::pinch_answer(&pinch);
                fingers(hid, screen, &pinch.frames())
            }
            "multi_touch" => {
                let plan = plan_multi_touch(&crate::params::multi_touch_request(p)?, screen.size())?;
                answer = crate::params::multi_touch_answer(&plan);
                fingers(hid, screen, &plan.frames())
            }
            "drag_and_drop" => {
                let plan = plan_drag_and_drop(&crate::params::drag_and_drop_request(p)?, screen.size())?;
                answer = crate::params::drag_and_drop_answer(&plan);
                play(hid, screen, &plan.samples, None)
            }
            _ => {
                let (points, hold, release) = crate::params::drag_path_request(p)?;
                play(hid, screen, &plan_drag_path(&points, hold, release, screen.size())?, None)
            }
        }
    })?;
    Ok(answer)
}

/// `vision`'s state per device (by device set and UDID) in this process: the head the camera
/// message last put (it is absolute, so turns and moves compose onto it) and a held pinch. Kept
/// apart from the input worker, which lets go of an idle device while the device keeps its head.
type VisionKey = (Option<String>, String);
static VISION: std::sync::Mutex<Option<std::collections::HashMap<VisionKey, VisionState>>> = std::sync::Mutex::new(None);

fn vision_state(key: &VisionKey) -> VisionState {
    VISION.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|m| m.get(key).copied()).unwrap_or_default()
}

fn keep_vision(key: VisionKey, state: VisionState) {
    VISION.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_default().insert(key, state);
}

/// Forgets `vision`'s state for a device that shut down, was erased or deleted (in any device set:
/// a UDID names one device), so the map holds only devices that may still be looked through.
fn forget_vision(udid: &str) {
    if let Some(map) = VISION.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
        map.retain(|(_, kept), _| kept != udid);
    }
}

/// The boot `vision`'s state is kept for: when the device's boot began, which outlives the input
/// worker (as the log streams' key does). The worker's count of state changes starts over when an
/// idle worker is let go and made again, so it would forget the head in the same boot.
fn vision_boot(booted: bool, booted_at: Option<f64>) -> Option<BootKey> {
    BootKey::of(booted, None, booted_at)
}

/// `fold {angle, continuous: true}` on an iPhone Duo: the angle goes to the device's hinge relay
/// on its input worker, which keeps the relay between calls, and the call returns once it is
/// written, without waiting for the hinge (the relay moves it there over 0.3 s).
fn fold_continuous(s: &mut Session, p: &Value) -> Result<Value, String> {
    let angle = crate::duo::continuous_angle(p)?;
    let (set, open) = (s.set()?, s.opener());
    let udid = s.udid(p)?;
    // The hinge may swap screens: a bare rotate steps from the lit screen afresh. Read first, so
    // a slider's 30 sends a second take no lock.
    if crate::duo::has_turn(&udid) {
        crate::duo::forget_turn(&udid);
    }
    let degrees = INPUT.run(&udid.clone(), move |input| {
        input.on_set(set, open);
        sim_coresim::autoreleasepool(|| input.hinge(&udid, angle))
    })??;
    Ok(crate::duo::continuous_answer(angle, degrees))
}

/// Ends what the device's input worker keeps for the boot before the device stops, is erased or
/// deleted: the hinge relay (so its program exits on its own) and a held button's pointer mark
/// lock, marked let go (the guest lets go of the button as it stops; an `erase` removes the file).
fn end_hinge(udid: &str) {
    if !udid.is_empty() {
        let _ = INPUT.run(&udid.to_owned(), |input| {
            input.hinge.clear();
            if let Some(kept) = input.held_mark.take() {
                kept.release();
            }
        });
    }
}

/// visionOS input (#1134): gaze and pinch at the screenshot's pixels, and turns and moves of the
/// head, composed onto the head this process holds for the device's boot.
fn vision_on(input: &mut Input, udid: &str, p: &Value) -> Result<Value, String> {
    let command: VisionCommand = serde_json::from_value(p.clone()).map_err(|e| format!("vision: {e} ({})", vision::USAGE))?;
    command.check()?;
    let boot = input.lasting_boot(udid)?;
    let key = (input.set.clone(), udid.to_owned());
    let kept = vision_state(&key).in_boot(boot);
    let sent = input.run(udid, true, |hid, screen| {
        let size = screen.ok_or("no screen size")?.size();
        let (sends, next) = match kept.plan(command, size, crate::holds_across_calls()) {
            Ok(planned) => planned,
            Err(refused) => return Ok(Err(refused)),
        };
        for (i, send) in sends.iter().enumerate() {
            if i > 0 {
                sleep(vision::PINCH_GAP);
            }
            match *send {
                vision::Send::Camera(pose) => hid.vision_camera(pose),
                vision::Send::Manipulator { gaze, left, right } => hid.vision_manipulator(gaze, left, right),
            }
            .map_err(err)?;
        }
        Ok(Ok(next))
    });
    let next = match sent {
        Ok(Ok(next)) => next,
        // Refused before anything was sent: the state stays.
        Ok(Err(refused)) => return Err(refused),
        Err(failed) => {
            // A failed send may have left a pinch down or not: nothing is held from here, and a
            // `pinch` (a click) starts over. The head is where the last good call put it.
            let mut kept = kept;
            kept.pinch = None;
            keep_vision(key, kept);
            return Err(failed);
        }
    };
    keep_vision(key, next);
    Ok(json!({"yaw": next.head.yaw, "pitch": next.head.pitch, "position": next.head.position, "pinching": next.pinch.is_some()}))
}

/// This process's token in the device's pointer mark ([`Mover::owner`]): its PID with the time it
/// first moved a pointer, so a reused PID is another owner.
fn mark_owner() -> u64 {
    static OWNER: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *OWNER.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        (u64::from(std::process::id()) << 32) | (nanos as u64 & 0xffff_ffff)
    })
}

/// How long a pointer call waits for another simee process moving the same device's pointer.
const MARK_WAIT: Duration = Duration::from_secs(30);

/// Why a `pointer` call can't run while another process holds a button.
const HELD_ELSEWHERE: &str = "another simee process (a server's `pointer {action: down}`) holds a pointer button on this \
     device, and moving the pointer now would drag it: that process's `pointer {action: up}` lets go (so does that process \
     exiting)";

/// Takes the input worker's device's pointer mark (`<data>/simee/pointer-mark`, locked by `pointer-mark.lock`,
/// [`PointerMark::hold`]) in `boot`, the device's boot as the call read it once: the lock this
/// worker kept while it holds a button in this boot, else the file's, waiting up to
/// [`MARK_WAIT`] for another process that moves the pointer or clicks; `None` at once when
/// another process holds a button between calls.
fn hold_mark(input: &mut Input, boot: Option<BootKey>) -> Result<Option<PointerMark>, String> {
    let data = input.device.as_ref().map(Device::data_path).ok_or("no device")?;
    let path = Path::new(&data).join("simee").join("pointer-mark");
    PointerMark::hold(&path, mark_owner(), boot, &mut input.held_mark, MARK_WAIT)
}

/// `pointer`: brings the iPad's pointer to a point (pixels) and hovers, clicks, presses or releases
/// a button there, or drags from it to another. The pointer only moves relatively, so it moves on
/// from where the last call on this server in this boot left it (while no other simee process
/// has moved it since: the device's [`PointerMark`]), or from where a held button
/// (`down`) keeps it, and is homed against the screen's edges first (`sim_core::pointer`) when
/// neither is known: the first call, after another process's move, a failure or a rotation, and every
/// [`pointer::REHOME_EVERY`] calls (touches, the only other input, don't move the pointer). A
/// `down` that no later call could see (a CLI call run in its own process), an `up` with nothing held, and a
/// `move` or `up` after a failed call lost what was held are refused ([`pointer::check`]), and so
/// is any call while another simee process holds a button (#2192: homing through it would drag).
fn pointer_on(input: &mut Input, udid: &str, p: &Value) -> Result<Value, String> {
    pointer_request(p)?;
    // The boot is read once per call: a reboot between reads would record a held button under
    // one boot and end the mark with the other's (nothing held), letting go of the lock while the
    // guest holds the button.
    let boot = input.boot(udid)?;
    let mut mark = hold_mark(input, boot)?.ok_or(HELD_ELSEWHERE)?;
    let result = pointer_marked(input, udid, p, &mut mark);
    input.held_mark = mark.finish(input.pointer.get(boot));
    result
}

/// [`pointer_on`] holding the device's pointer mark, in the boot the mark was taken in
/// ([`PointerMark::boot`]): it moves on from where this process left the
/// pointer only while the mark is still the one this process wrote ([`HeldPointer::start`]), and
/// writes its own before it sends anything. A mark left saying another process held a button (it
/// exited holding one) lets go of the buttons before the pointer homes.
fn pointer_marked(input: &mut Input, udid: &str, p: &Value, mark: &mut PointerMark) -> Result<Value, String> {
    let PointerRequest { at, action, button, hold, drag_to } = pointer_request(p)?;
    let boot = mark.boot();
    let held = input.pointer.get(boot);
    pointer::check(action, drag_to.is_some(), held, crate::holds_across_calls())?;
    let turns = TURNS.load(Ordering::Acquire);
    let kept = input.pointer;
    let last = mark.last();
    let left_down = last.is_some_and(Mover::left_down);
    let pressing = drag_to.is_some() || matches!(action, PointerAction::Click | PointerAction::Down);
    let mine = mark.claim(mark_owner(), Press::during(held, pressing));
    let result = input.run(udid, true, |hid, screen| {
        let screen = screen.ok_or("no screen size")?;
        // Where the pointer is known to be, under the interface orientation the screen shows now:
        // a rotation made by another process (the desktop, Simulator.app) homes it too.
        let epoch = Epoch::new(turns, screen.ui);
        let from = kept.start(boot, epoch, last);
        // The pointer moves in the interface's frame, so its points and the edges it homes
        // against are the upright screen's (#943).
        let screen = screen.size();
        let scale = if hid.scale() > 0.0 { hid.scale() } else { 1.0 };
        let points = Size::new(screen.width / scale, screen.height / scale);
        let in_points = |p: Point| Point::new(p.x.clamp(0.0, screen.width) / scale, p.y.clamp(0.0, screen.height) / scale);
        let to = in_points(at);
        let mut buttons = match held {
            Held::Down { buttons, .. } => buttons,
            Held::Nothing if !left_down => 0,
            Held::Nothing | Held::Lost => {
                // Let go of whatever the guest may hold (here after a failure, or by a process,
                // this one included, that let go of the mark holding a button or mid-click), where
                // the pointer is, before homing: a held button would drag along the edges.
                for b in [PointerButton::Primary, PointerButton::Secondary] {
                    hid.pointer_button(b, false, 0).map_err(err)?;
                }
                0
            }
        };
        // Against deadlines from the first report, so a busy host doesn't stretch the call; whether
        // a report went out late (a stall), after which where the pointer stopped isn't known.
        let glide = |from: Option<Point>, to: Point, buttons: u32| -> Result<bool, String> {
            let plan = pointer::plan(from, to, points);
            let started = Instant::now();
            let late =
                pointer::send_paced(&plan, || started.elapsed(), sleep, |(dx, dy)| hid.pointer_motion(dx, dy, buttons).map_err(err))?;
            sleep(pointer::INTERVAL);
            Ok(late)
        };
        // Where the pointer is known to be after the call: not after a stall, nor on an edge or in
        // a corner, where the guest may stop it short.
        let known = |at: Point, late: bool| (!late && pointer::lands_at(at, points)).then_some(at);
        let late = glide(from, to, buttons)?;
        let mask = button.mask();
        let left = |at: Point, buttons: u32| if buttons == 0 { Held::Nothing } else { Held::Down { at, buttons } };
        if let Some(end) = drag_to.map(in_points) {
            sleep(pointer::INTERVAL * 3);
            hid.pointer_button(button, true, buttons | mask).map_err(err)?;
            let late = glide(Some(to), end, buttons | mask)? || late;
            sleep(pointer::INTERVAL * 3);
            hid.pointer_button(button, false, buttons).map_err(err)?;
            return Ok((left(end, buttons), known(end, late), from.is_none(), epoch));
        }
        match action {
            PointerAction::Move => {}
            PointerAction::Click | PointerAction::Down => {
                // Let the last move land: a press in the same frame can be lost.
                sleep(pointer::INTERVAL * 3);
                buttons |= mask;
                hid.pointer_button(button, true, buttons).map_err(err)?;
                if action == PointerAction::Click {
                    sleep(hold);
                    buttons &= !mask;
                    hid.pointer_button(button, false, buttons).map_err(err)?;
                }
            }
            PointerAction::Up => {
                buttons &= !mask;
                hid.pointer_button(button, false, buttons).map_err(err)?;
            }
        }
        Ok((left(to, buttons), known(to, late), from.is_none(), epoch))
    });
    match result {
        Ok((next, at, homed, epoch)) => input.pointer.set(boot, next, at, homed, epoch, mine),
        Err(e) => {
            input.pointer.failed(boot, held, pressing);
            return Err(e);
        }
    }
    Ok(Value::Null)
}

/// The orientation simee last set per device (UDID), so `rotate` without one turns 90° from there.
/// Held only to read or record one: never while a device turns, which on an iPhone Duo can take
/// seconds (a first display-tool build and parse) and would stall every other device's `rotate`.
static ORIENTATIONS: std::sync::Mutex<Option<std::collections::HashMap<String, Orientation>>> = std::sync::Mutex::new(None);

fn known_orientation(udid: &str) -> Option<Orientation> {
    ORIENTATIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()?.get(udid).copied()
}

fn remember_orientation(udid: &str, o: Orientation) {
    let mut guard = ORIENTATIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get_or_insert_with(Default::default).insert(udid.to_owned(), o);
}

/// One lock per device (UDID) that `rotate` holds while it reads, turns and records: two `rotate`s
/// of one device at once turn it twice, one after the other, while other devices turn freely.
fn turn_lock(udid: &str) -> std::sync::Arc<std::sync::Mutex<()>> {
    static LOCKS: std::sync::Mutex<Option<std::collections::HashMap<String, std::sync::Arc<std::sync::Mutex<()>>>>> =
        std::sync::Mutex::new(None);
    let mut locks = LOCKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.get_or_insert_with(Default::default).entry(udid.to_owned()).or_default().clone()
}

/// The orientation one step clockwise of `read` (the device's own report); when that is unavailable
/// (an error, or lying face up or down), of `cached` (what simee last set), else of portrait.
fn next_step(read: Option<Orientation>, cached: Option<Orientation>) -> Orientation {
    read.or(cached).unwrap_or(Orientation::Portrait).clockwise()
}

fn rotate(device: &Device, wanted: Option<Orientation>) -> Result<Value, String> {
    let info = device.info();
    let lock = turn_lock(&info.udid);
    let _turning = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Without an orientation, one step from where the device is now: backboardd's own (a turn
    // made by another process or tool counts), simee's cache only when that can't be read.
    let next = wanted.unwrap_or_else(|| next_step(device.orientation().ok().flatten(), known_orientation(&info.udid)));
    // Counted before and after: a pointer call that starts while the device turns, or reads the
    // count before it, doesn't move on from where the pointer was before.
    TURNS.fetch_add(1, Ordering::AcqRel);
    let sent = device.set_orientation(next).map_err(err);
    TURNS.fetch_add(1, Ordering::AcqRel);
    sent?;
    remember_orientation(&info.udid, next);
    Ok(json!({"orientation": next.as_str()}))
}

/// `rotate` on an iPhone Duo (#3055). Its inner screen ignores the orientation event (#880) and
/// backboardd's orientation doesn't follow a turn, so a bare rotate steps clockwise from the
/// orientation the lit screen shows ([`crate::duo::shown`]), as the desktop's Rotate does, or on
/// past one the app in front refused ([`duo::bare_step`]). `via`
/// picks the path ([`duo::turn_plan`]): the hinge relay's orientation (about 0.3 s, iOS 27.2) or
/// the display tool's sweep to where the hinge rests (seconds); `auto` tries the relay first and
/// falls back to the sweep. The answer says the orientation asked for, the one the lit screen
/// shows after (`shown`: an app that doesn't turn that way keeps its own), the path that ran
/// (`via`), why the relay was passed over (`fallback_reason`), the time taken, and a `note` where
/// the device turned but the app kept its orientation.
fn duo_rotate(s: &mut Session, p: &Value, device: &Device) -> Result<Value, String> {
    let wanted = opt_orientation(p)?;
    let via = duo::Via::parse(str_param(p, "via"))?;
    let info = device.info();
    let lock = turn_lock(&info.udid);
    let _turning = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let started = Instant::now();
    let shown = crate::duo::shown(device);
    let shown_o = shown.map(|(_, o)| o);
    let next = wanted.unwrap_or_else(|| duo::bare_step(shown_o, crate::duo::last_turn(device), known_orientation(&info.udid)));
    let (set, open) = (s.set()?, s.opener());
    let udid = info.udid.clone();
    let relay = move |steps: Vec<duo::RelayStep>| -> Result<(), String> {
        let (set, open, udid) = (set.clone(), open.clone(), udid.clone());
        INPUT.run(&udid.clone(), move |input| {
            input.on_set(set, open);
            sim_coresim::autoreleasepool(|| input.relay_steps(&udid, &steps))
        })?
    };
    TURNS.fetch_add(1, Ordering::AcqRel);
    let turned = crate::duo::turn(device, next, via, shown, relay);
    TURNS.fetch_add(1, Ordering::AcqRel);
    let turned = turned?;
    remember_orientation(&info.udid, next);
    // Only an ask the screen didn't show: a turn that showed and later came back (Home, another
    // app) is no refusal for the next bare rotate to step past.
    crate::duo::remember_turn(device, duo::refused_turn(shown_o, next, turned.shown));
    let mut out = json!({
        "orientation": next.as_str(),
        "via": turned.path.as_str(),
        "seconds": (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
    });
    // Each only where there is one: what the screen shows when it can be read, why `auto` passed
    // the relay over, and that the device turned but the app in front kept its orientation.
    for (key, value) in
        [("shown", turned.shown.map(|o| o.as_str().to_owned())), ("fallback_reason", turned.fallback), ("note", turned.note)]
    {
        if let Some(value) = value {
            out[key] = json!(value);
        }
    }
    Ok(out)
}

/// Sends key reports [`KEY_GAP`] apart, against deadlines from the first ([`pace`]), so a busy
/// host doesn't stretch a string (a late report goes at once and the next keeps its deadline).
fn send_keys(hid: &Hid, keys: &[KeyEvent]) -> Result<(), String> {
    let delays = key_delays(keys.len(), KEY_GAP);
    let started = Instant::now();
    pace(
        &delays,
        || started.elapsed(),
        sleep,
        |i| match keys.get(i) {
            Some(k) => hid.key(k.usage, k.direction).map_err(err),
            None => Ok(()),
        },
    )
}

/// The wait before each of `keys` reports and one more `gap` after the last, so the next call's
/// first report doesn't land on it.
fn key_delays(keys: usize, gap: Duration) -> Vec<Duration> {
    (0..=keys).map(|i| if i == 0 { Duration::ZERO } else { gap }).collect()
}

/// Tells the boot call's caller that the boot reached `stage` (#2380).
fn boot_step(stage: Stage, udid: &str) {
    crate::progress::call_step(stage.phase(), stage.done(), Stage::TOTAL, format!("{udid}: {}", stage.reached()));
}

/// Connects to the simulator service before a boot, with what is left of `budget` (#2380): a
/// wedged service is an error naming the service stage instead of a call that never returns, and
/// one still stuck from an earlier attempt is refused at once. The service context is shared, so
/// the connections the boot makes next are immediate.
fn boot_connect(budget: &Budget) -> Result<(), String> {
    match sim_coresim::connect_within(budget.left()) {
        Ok(()) => {
            crate::progress::call_step(Stage::Service.phase(), Stage::Service.done(), Stage::TOTAL, Stage::Service.reached());
            Ok(())
        }
        Err(sim_coresim::Error::TimedOut { after, .. }) => Err(boot_watch::hung(Stage::Service, None, None, after)),
        Err(sim_coresim::Error::Stuck { pending, .. }) => Err(boot_watch::still_stuck(Stage::Service, &pending)),
        Err(e) => Err(err(e)),
    }
}

/// How long the shutdown after an abandoned boot call may take (#2380).
const SHUTDOWN_AFTER_HUNG_BOOT: Duration = Duration::from_secs(30);

/// After a boot call abandoned at its deadline (#2380): asks the service to shut the device down,
/// bounded, so it doesn't go on booting with no caller; what became of it, for the error.
fn stop_hung_boot(device: &Device, udid: &str) -> String {
    match device.shutdown_within(SHUTDOWN_AFTER_HUNG_BOOT) {
        Ok(()) => format!(" It was asked to shut down (state now {}).", device.state().as_str()),
        Err(e) => format!(" Shutting it down failed ({e}), so it may still be booting: stop it with `simee shutdown {udid}`."),
    }
}

/// One look at a booting device: its state and boot status, and, once it has finished, its
/// display and the display's surface.
fn boot_look(device: &Device) -> boot_watch::Sample {
    let state = device.state();
    let booted = state == DeviceState::Booted;
    let boot_finished = device.boot_finished();
    let display = if booted && boot_finished.unwrap_or(true) { device.display().ok() } else { None };
    let surface = display.as_ref().is_some_and(|d| d.surface().is_some());
    boot_watch::Sample { state: state.as_str().to_owned(), booted, boot_finished, display: display.is_some(), surface }
}

/// Boots (if needed, with `opts`) and waits until the device reports booted and its display has
/// a frame, all by `budget`'s deadline (#2380): the service's boot call runs on a watchdog thread
/// with the time left, the wait gets what remains after it, each stage reached is a `call_step`,
/// and a boot that runs out of time says how far it got. A boot call abandoned at the deadline is
/// followed by a bounded shutdown, so the device doesn't boot on with no caller.
fn boot(device: &Device, opts: &sim_coresim::BootOptions<'_>, budget: Budget) -> Result<(), String> {
    let udid = device.udid();
    // A device stuck between states gets a way out, not the service's "current state" error (#2381).
    match sim_core::device_stuck::boot_start(&device.info().name, &device_arg(device), device.state()) {
        BootStart::Refuse(why) => return Err(why),
        BootStart::WaitForShutdown => {
            let waited = sim_core::device_stuck::BOOT_WAITS_FOR_SHUTDOWN.min(budget.left());
            if !reached_shutdown(device, waited) {
                return Err(sim_core::device_stuck::boot_gave_up(&device.info().name, &device_arg(device), waited, device.state()));
            }
        }
        BootStart::Booted | BootStart::Boot => {}
    }
    if device.state() != DeviceState::Booted {
        boot_step(Stage::BootRequested, &udid);
        match device.boot_within(opts, budget.left()) {
            Ok(()) => {}
            Err(sim_coresim::Error::TimedOut { after, .. }) => {
                let state = device.state();
                let mut e = boot_watch::hung(Stage::BootRequested, Some(&udid), Some(state.as_str()), after);
                e.push_str(&stop_hung_boot(device, &udid));
                return Err(e);
            }
            Err(sim_coresim::Error::Stuck { pending, .. }) => return Err(boot_watch::still_stuck(Stage::BootRequested, &pending)),
            Err(e) => return Err(err(e)),
        }
    }
    let mut seen = Seen::at(Stage::BootRequested);
    loop {
        for stage in seen.observe(&boot_look(device)) {
            boot_step(stage, &udid);
        }
        if seen.ready() {
            return Ok(());
        }
        if budget.over_at(Instant::now()) {
            return Err(boot_watch::timed_out(&udid, budget.total, &seen));
        }
        sleep(Duration::from_millis(100));
    }
}

/// What a boot waits for and changes beyond the service's own "booted" (`boot` and `boot_many`).
#[derive(Clone, Debug)]
struct BootPlan {
    /// For the boot itself (until the service reports it booted and the display has a frame).
    timeout: Duration,
    /// Spent of `timeout` before the device's boot began (#2380): the call's connect to the
    /// service, so a boot takes at most `timeout` counting it.
    charged: Duration,
    env: Vec<(String, String)>,
    /// The network shapers to inject, one per simulator SDK among the devices (empty: unshaped),
    /// resolved once by the caller: `boot_many`'s workers must not each build one into the same
    /// cache.
    shapers: Shapers,
    /// Wait until the device is quiet too (see [`crate::settle`]), for at most `settle_timeout`
    /// after the boot. The wait samples from the boot call on.
    settle: Option<crate::settle::Rule>,
    settle_timeout: Duration,
    /// Return the settle wait's samples and their replay at other windows (`settle_trace`).
    settle_trace: bool,
    /// Daemons to turn off once booted (a named profile).
    profile: Option<&'static Profile>,
}

/// A named set of in-device launchd jobs a farm device runs without.
#[derive(Debug)]
pub struct Profile {
    pub name: &'static str,
    /// launchd labels (in the device's `system` domain) disabled and stopped: the labels of the
    /// profile's table in `sim_trace::launchd_profiles`, in order.
    pub disabled: &'static [&'static str],
}

/// Profiles `boot {profile}` applies. Each job is disabled in the device's own launchd database
/// and booted out (stopped now). `boot` of a shut-down device writes the disables into that
/// database before the boot ([`preset_profile`], and the boot's `disabled_jobs` for a runtime
/// that reads them, [`boot_jobs`]), so the jobs never start, and when launchd read them all
/// ([`preset_held`]) nothing is spawned after the boot. A plain reboot keeps
/// the disables on runtimes that read `/private/var/tmp` (iOS 18.6 and newer); on iOS 18.0,
/// whose launchd reads the `/private/tmp` file CoreSimulator writes, any boot without the
/// `disabled_jobs` option deletes it. A clone of the device keeps none (a new UDID, a new database): apply the
/// profile on every boot. Again it touches only the jobs that came back, and `profile {undo}`
/// enables the jobs.
///
/// The paired-watch daemons (the runtime's `NanoLaunchDaemons`: companionappd, NPKCompanionAgent,
/// brookcompaniond, addressbooksyncd, bulletindistributord, pairedsyncd and 11 more) are
/// `Disabled` in their own plists; nanoregistrylaunchd enables all 17 each time it runs (one to
/// three minutes after a boot, measured on iOS 27.2), which is why they came back on every boot.
/// The profile disables nanoregistrylaunchd itself, and the ones that run once enabled.
///
/// What each profile turns off, why, what it was measured to save and what breaks without it, and
/// what is kept on purpose, is data: `sim_trace::launchd_profiles` (docs/ios.md, "Launchd job
/// profiles").
///
/// `automobile` is the set AutoMobile turns off in every simulator it creates (wallpaper, widgets
/// and Live Activities; docs/research/automobile-ios-defaults.md): `create {profile}` writes it
/// before the first boot, as AutoMobile does, and `boot {profile}` or `profile {name}` as above.
pub const PROFILES: &[Profile] = &[Profile { name: "slim", disabled: &SLIM }, Profile { name: "automobile", disabled: &AUTOMOBILE }];

/// The `slim` profile's labels, from its table.
const SLIM: [&str; sim_trace::launchd_profiles::SLIM.len()] = sim_trace::launchd_profiles::labels(sim_trace::launchd_profiles::SLIM);

/// The `automobile` profile's labels, from its table.
const AUTOMOBILE: [&str; sim_trace::launchd_profiles::AUTOMOBILE.len()] =
    sim_trace::launchd_profiles::labels(sim_trace::launchd_profiles::AUTOMOBILE);

/// `profile` of `create` and `boot`: absent or null for none, else a profile's name (anything
/// else is refused, as Android refuses any value).
fn profile_param(p: &Value) -> Result<Option<&'static Profile>, String> {
    match p.get("profile") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => profile(name).map(Some),
        Some(other) => Err(format!("`profile` must be a string, not {other}")),
    }
}

/// Each profile's name and labels, as [`sim_core::launchd::Ledger::undo`] takes them.
fn profile_table() -> Vec<(&'static str, &'static [&'static str])> {
    PROFILES.iter().map(|p| (p.name, p.disabled)).collect()
}

fn profile(name: &str) -> Result<&'static Profile, String> {
    PROFILES.iter().find(|p| p.name == name).ok_or_else(|| {
        let names: Vec<&str> = PROFILES.iter().map(|p| p.name).collect();
        format!("unknown profile `{name}` ({})", names.join(", "))
    })
}

/// `launch`'s `restart`: true (the default) terminates a running instance and cold-starts the
/// app; false leaves a running app as it is.
fn launch_restart(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "restart")?.unwrap_or(true))
}

/// How long a launch SpringBoard refused as being updated is answered from memory before one goes
/// to the device again.
const BEING_UPDATED_RECHECK: Duration = Duration::from_secs(60);

/// Apps whose launch SpringBoard refused as being updated (`LaunchServicesDataMismatch`, #123), by
/// (UDID, bundle id): the boot it happened in (the device's `launchd_sim` pid), when, and the
/// error. SpringBoard retries for about 12.6 s before it refuses and only a reboot is known to clear
/// the state, so a launch of one of them fails at once with that error until the device reboots or
/// [`BEING_UPDATED_RECHECK`] passes.
#[derive(Default)]
struct BeingUpdated(std::collections::HashMap<(String, String), (i32, Instant, String)>);

impl BeingUpdated {
    /// The error to fail this launch with at once, if `bundle` on `udid` was refused in this boot
    /// less than [`BEING_UPDATED_RECHECK`] ago. `boot` (the device's `launchd_sim` pid now) is asked
    /// only for an app listed here, so other launches pay nothing.
    fn refusal(&mut self, udid: &str, bundle: &str, now: Instant, boot: impl FnOnce() -> Option<i32>) -> Option<String> {
        let key = (udid.to_owned(), bundle.to_owned());
        let (seen_boot, at, message) = self.0.get(&key)?;
        let age = now.saturating_duration_since(*at);
        if age < BEING_UPDATED_RECHECK && boot() == Some(*seen_boot) {
            return Some(format!(
                "{message} (simee answered from memory: SpringBoard refused this launch {} s ago in this boot; it asks the \
                 device again after a reboot or {} s)",
                age.as_secs(),
                BEING_UPDATED_RECHECK.as_secs()
            ));
        }
        self.0.remove(&key);
        None
    }

    /// Remembers `error` for `bundle` on `udid` when it is SpringBoard's being-updated refusal and
    /// the device's boot is known.
    fn note(&mut self, udid: &str, bundle: &str, error: &sim_coresim::Error, now: Instant, boot: impl FnOnce() -> Option<i32>) {
        if is_being_updated(error)
            && let Some(boot) = boot()
        {
            self.0.insert((udid.to_owned(), bundle.to_owned()), (boot, now, error.to_string()));
        }
    }
}

/// Whether a launch failed because SpringBoard holds the app as being updated (sim-coresim names
/// `LaunchServicesDataMismatch` in that error alone).
fn is_being_updated(error: &sim_coresim::Error) -> bool {
    matches!(error, sim_coresim::Error::Service { op: "launch", message } if message.contains("LaunchServicesDataMismatch"))
}

static BEING_UPDATED: std::sync::Mutex<Option<BeingUpdated>> = std::sync::Mutex::new(None);

fn with_being_updated<T>(f: impl FnOnce(&mut BeingUpdated) -> T) -> T {
    let mut guard = BEING_UPDATED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Default::default))
}

/// How long a boot may take (`timeout_s`, default 300 s): the service's calls and the wait.
fn boot_timeout(p: &Value) -> Duration {
    Duration::from_secs(opt_u64(p, "timeout_s").unwrap_or(300))
}

/// The plan for `p`, booting `concurrent` devices at once (1 for `boot`); `settle_default` when
/// `settle` isn't given. `shapers` resolves the network shapers the devices need (built on first
/// use), called at most once, here on the caller's thread.
fn boot_plan(
    p: &Value,
    concurrent: usize,
    settle_default: bool,
    shapers: impl FnOnce() -> Result<Shapers, String>,
) -> Result<BootPlan, String> {
    let settle = match p.get("settle") {
        None | Some(Value::Null) => settle_default,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("settle must be true or false, not {other}")),
    };
    let shaped = p.get("shaped").and_then(Value::as_bool).unwrap_or(false);
    Ok(BootPlan {
        timeout: boot_timeout(p),
        charged: Duration::ZERO,
        env: pairs(p, "env"),
        shapers: if shaped { shapers()? } else { Vec::new() },
        settle: if settle { Some(settle_rule(p, "settle_")?) } else { None },
        settle_timeout: opt_u64(p, "settle_timeout_s")
            .map_or_else(|| crate::settle::default_settle_timeout(concurrent), Duration::from_secs),
        settle_trace: opt_bool(p, "settle_trace")?.unwrap_or(false),
        profile: profile_param(p)?,
    })
}

/// What `boot` (settle off unless asked) or `boot_many` (`many`: settle on unless asked) plans for
/// `p`, as text: what the schema's defaults are checked against.
#[cfg(test)]
pub(crate) fn boot_plan_text(p: &Value, many: bool) -> Result<String, String> {
    boot_plan(p, 1, many, || Ok(Vec::new())).map(|plan| format!("{plan:?}"))
}

/// `logs`' window, predicate and whether it answers from the device's stream (`stream`, default false).
pub(crate) fn log_options(p: &Value) -> Result<(&str, Option<&str>, bool), String> {
    Ok((str_param(p, "last").unwrap_or("1m"), str_param(p, "predicate"), opt_bool(p, "stream")?.unwrap_or(false)))
}

/// How long a memory tool may run (`timeout_s`, default [`crate::memtools::DEFAULT_TIMEOUT`]).
pub(crate) fn mem_deadline(p: &Value) -> Duration {
    opt_u64(p, "timeout_s").map_or(crate::memtools::DEFAULT_TIMEOUT, Duration::from_secs)
}

/// Boots `device` by `plan`: the boot, then the profile, then the settle wait, each timed. Only
/// a failed boot is an error: a profile or settle wait that fails after it is reported in the
/// timings (`profile.error`; `settled: false` with `settle_error`), the device left booted.
/// `launching` is asked just before the boot is issued for a device that is off at that instant
/// (not booted or booting): `Err` boots it not, and only a device it said yes to is this call's.
fn boot_device(device: &Device, plan: &BootPlan, launching: &dyn Fn() -> Result<(), String>) -> Result<Value, String> {
    let start = std::time::Instant::now();
    let info = device.info();
    let udid = info.udid;
    let mut env = plan.env.clone();
    if !plan.shapers.is_empty() {
        env.extend(sim_netshape::launch_env(&udid, shaper_for(&plan.shapers, &info.runtime_id)?));
    }
    let was_booted = device.state() == DeviceState::Booted;
    // Before the boot, so this boot never starts the profile's jobs (a clone starts with no
    // disables of its own): the preset for a runtime whose launchd reads `/private/var/tmp`, the
    // boot option for one that reads `/private/tmp` (see `sim_core::launchd`).
    let preset = plan.profile.filter(|_| !was_booted).map(|profile| preset_profile(&udid, profile));
    let jobs = plan.profile.filter(|_| !was_booted).map(|profile| boot_jobs(&udid, profile)).unwrap_or_default();
    // The settle wait samples from here on, so its window fills while the device boots and the
    // profile is applied, and answers once both are done (#2184); a failed boot abandons it.
    let settling = plan.settle.map(|rule| {
        let gate = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(GATE_BOOTING));
        let settler = crate::settle::settler(rule, !was_booted, plan.settle_trace);
        let (udid, timeout, g) = (udid.clone(), plan.settle_timeout, gate.clone());
        let wait = std::thread::spawn(move || wait_settled_from(&udid, settler, timeout, start, || gate_of(&g)));
        (rule, OpenOnDrop(gate), wait)
    });
    let boot_started = std::time::SystemTime::now();
    // Read again now: another caller may have booted it since, and then this call only waits.
    if !matches!(device.state(), DeviceState::Booted | DeviceState::Booting) {
        launching()?;
    }
    // A device booted (by another caller) since `was_booted` was read gets no options: it only
    // waits.
    let opts = if was_booted { sim_coresim::BootOptions::default() } else { sim_coresim::BootOptions { env: &env, jobs: &jobs } };
    boot(device, &opts, Budget::charged(start, plan.timeout, plan.charged))?;
    let boot_s = start.elapsed().as_secs_f64();
    let mut result = json!({"device": udid, "boot_s": round(boot_s), "was_booted": was_booted});
    if let Some(profile) = plan.profile {
        let t = std::time::Instant::now();
        // launchd read every disable as it started: nothing of the profile's was loaded, and
        // nothing to spawn. Otherwise (a device booted already, a runtime that keeps its overrides
        // elsewhere, a label enabled since) launchctl does it.
        let held = if was_booted { None } else { preset_held(&udid, profile, boot_started) };
        let mut r = match held {
            Some(n) => json!({"disabled": n, "already": n, "failed": [], "not_loaded": [], "verified": "file"}),
            None => match apply_profile(device, profile, false) {
                Ok(applied) => applied.to_json(false),
                Err(e) => json!({"error": e}),
            },
        };
        r["name"] = json!(profile.name);
        r["took_s"] = json!(round(t.elapsed().as_secs_f64()));
        match preset {
            Some(Ok(n)) => r["preset"] = json!(n),
            Some(Err(e)) => r["preset_error"] = json!(e),
            None => {}
        }
        result["profile"] = r;
    }
    if let Some((rule, gate, wait)) = settling {
        // On the wait's clock: from here on it may answer (`settle_trace` replays from here).
        let open_s = start.elapsed().as_secs_f64();
        gate.open();
        let Settled { at, settler } = wait.join().map_err(|_| "the settle wait panicked".to_owned())?;
        if let Some(at) = at {
            // From the start of the boot call, the profile included.
            result["settled"] = json!(true);
            result["settle_s"] = json!(round(at));
        } else {
            result["settled"] = json!(false);
            result["settle_error"] = json!(not_settled(&settler, rule, plan.settle_timeout));
            result["waited_s"] = json!(round(start.elapsed().as_secs_f64()));
        }
        put_load(&mut result, &settler);
        if plan.settle_trace {
            crate::settle::put_trace(&mut result, &settler, rule, open_s);
        }
    }
    Ok(result)
}

const GATE_BOOTING: u8 = 0;
const GATE_OPEN: u8 = 1;
const GATE_ABANDONED: u8 = 2;

fn gate_of(g: &std::sync::atomic::AtomicU8) -> crate::settle::Gate {
    match g.load(std::sync::atomic::Ordering::Acquire) {
        GATE_BOOTING => crate::settle::Gate::Booting,
        GATE_OPEN => crate::settle::Gate::Open,
        _ => crate::settle::Gate::Abandoned,
    }
}

/// A boot's settle gate: [`OpenOnDrop::open`] once the boot and profile are done; dropped
/// unopened (the boot failed and returned early), it abandons the wait, whose thread then ends
/// at its next sample.
struct OpenOnDrop(std::sync::Arc<std::sync::atomic::AtomicU8>);

impl OpenOnDrop {
    fn open(&self) {
        let _ = self.0.compare_exchange(GATE_BOOTING, GATE_OPEN, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire);
    }
}

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        let _ = self.0.compare_exchange(
            GATE_BOOTING,
            GATE_ABANDONED,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        );
    }
}

/// What applying (or undoing) a profile did: the labels now in the wanted state, those that
/// aren't (a `launchctl` that failed, or a label the device's launchd doesn't report so), and
/// those that weren't loaded when it was applied (stopped already, or not in this runtime).
#[derive(Debug, Default, PartialEq)]
struct Applied {
    changed: usize,
    failed: Vec<String>,
    not_loaded: Vec<String>,
    /// Labels that were disabled and not loaded before, so left alone (counted in `changed`).
    already: usize,
    /// Undo: the labels left disabled (another applied profile holds them, or they were disabled
    /// before the first profile).
    kept: Vec<String>,
}

impl Applied {
    fn to_json(&self, undo: bool) -> Value {
        let key = if undo { "enabled" } else { "disabled" };
        let mut v = json!({(key): self.changed, "failed": self.failed});
        if undo {
            v["kept"] = json!(self.kept);
        } else {
            v["not_loaded"] = json!(self.not_loaded);
            v["already"] = json!(self.already);
        }
        v
    }
}

/// The labels `launchctl print-disabled` reports disabled (`"label" => disabled` or `=> true`).
fn disabled_labels(text: &str) -> std::collections::HashSet<&str> {
    text.lines()
        .filter_map(|l| {
            let (label, state) = l.split_once("=>")?;
            let state = state.trim();
            (state == "disabled" || state == "true").then(|| label.trim().trim_matches('"'))
        })
        .collect()
}

/// Whether launchctl's stderr reports an error. A running job's `disable`/`enable` warns
/// "Warning: Please switch to user/foreground/`<label>` service identifier" and still works.
fn launchctl_refused(stderr: &str) -> bool {
    stderr.lines().map(str::trim).any(|l| !l.is_empty() && !l.starts_with("Warning:"))
}

/// What launchctl said while a profile was applied to `labels`: `loaded` is `launchctl list`
/// before (PID, status, label; empty when it couldn't run), `refused` the labels whose
/// `disable`/`enable` failed or printed an error, `disabled` is `launchctl print-disabled system`
/// after. With that listing each label is judged by it, else by `refused` alone.
/// `already` are the labels that were off before and left alone (see [`still_on`]).
fn profile_outcome(labels: &[&str], loaded: &str, already: &[&str], refused: &[&str], disabled: &str, undo: bool) -> Applied {
    let loaded = loaded_labels(loaded);
    let listed = disabled.contains("=>");
    let disabled = disabled_labels(disabled);
    let mut out = Applied { already: already.len(), ..Applied::default() };
    for l in labels {
        if !loaded.is_empty() && !loaded.contains(l) && !already.contains(l) {
            out.not_loaded.push((*l).to_owned());
        }
        if !refused.contains(l) && (!listed || disabled.contains(l) != undo) {
            out.changed += 1;
        } else {
            out.failed.push((*l).to_owned());
        }
    }
    out
}

/// The labels in a `launchctl list` (PID, status, label).
fn loaded_labels(text: &str) -> std::collections::HashSet<&str> {
    text.lines().filter_map(|l| l.split_whitespace().nth(2)).collect()
}

/// The labels of `labels` a profile still has to disable and stop: those `print-disabled`
/// (`disabled`) doesn't list disabled, and those `launchctl list` (`loaded`) shows loaded. The
/// rest are off already and are left alone, so applying a profile again on a later boot costs a
/// spawn or two per job that came back, not two per job. Without either listing, all of them.
/// A job in [`LOADED_WHEN_DISABLED`] that is disabled and loaded but not running is left alone too.
fn still_on<'a>(labels: &[&'a str], loaded: &str, disabled: &str) -> Vec<&'a str> {
    let loaded_set = loaded_labels(loaded);
    if loaded_set.is_empty() || !disabled.contains("=>") {
        return labels.to_vec();
    }
    let running = running_labels(loaded);
    let disabled = disabled_labels(disabled);
    labels
        .iter()
        .copied()
        .filter(|l| !disabled.contains(l) || (loaded_set.contains(l) && (running.contains(l) || !LOADED_WHEN_DISABLED.contains(l))))
        .collect()
}

/// Jobs launchd_sim loads whatever the overrides say ("created the implicit endpoint upfront")
/// and re-creates within 0.25 s of a bootout (measured, iOS 27.2): disabled and not running, they
/// are as off as they get, and stopping them again costs two spawns on every boot for nothing.
const LOADED_WHEN_DISABLED: &[&str] = &["com.apple.siri.context.service"];

/// The labels a `launchctl list` shows running (a PID, not `-`).
fn running_labels(text: &str) -> std::collections::HashSet<&str> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?;
            let label = f.nth(1)?;
            pid.parse::<i64>().is_ok().then_some(label)
        })
        .collect()
}

/// Disables and stops each of the profile's jobs, or with `undo` enables them again (they run
/// from the next boot: an enabled job isn't loaded until launchd bootstraps it). The disables
/// live in the device's launchd database, so a plain reboot keeps most of them; a few jobs come
/// back enabled on every boot (measured, docs/farm.md), so a farm applies the profile on every
/// boot, and a job that is still off costs nothing here.
///
/// Undo enables only the labels no other applied profile holds and that weren't disabled before
/// the first profile, by simee's record of what each profile changed
/// ([`sim_core::launchd::Ledger`], beside the overrides file).
fn apply_profile(device: &Device, profile: &Profile, undo: bool) -> Result<Applied, String> {
    // The device's kept launchctl helper (#2740, well under a millisecond a call), else the
    // runtime's launchctl (a bare `launchctl` would be the host's, see AGENTS.md), each call its
    // own spawn (~0.2 s). Neither reports an exit status: a failed call is one that printed an
    // error, and the effect is read back from launchd's own lists.
    apply_recorded(&sim_core::launchd::ledger_path(&device.info().udid), profile, undo, &mut DeviceLaunchctl(device))
}

/// How many `disable`/`enable`/`bootout` spawns [`apply_jobs`] has in flight at once. The device's
/// launchd doesn't serialize them: 8 concurrent `launchctl print-disabled` took about 2.8 times
/// one call's wall time, not 8 (measured through simctl, iOS 27.2, #112).
const LAUNCHCTL_POOL: usize = 8;

/// A device's launchctl, one call (its arguments) at a time or a batch at once.
trait Launchctl {
    fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String>;

    /// Runs every call of `calls` (at most [`LAUNCHCTL_POOL`]), in no particular order but all
    /// started before any is waited for; one result per call, in order.
    fn run_all(&mut self, calls: &[Vec<&str>]) -> Vec<Result<sim_coresim::ExecOutput, String>> {
        calls.iter().map(|args| self.run(args)).collect()
    }
}

/// Any one-call-at-a-time runner: its batches run in turn.
impl<F: FnMut(&[&str]) -> Result<sim_coresim::ExecOutput, String>> Launchctl for F {
    fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
        self(args)
    }
}

/// The runtime's launchctl in `device` (a bare `launchctl` would be the host's, see AGENTS.md).
struct DeviceLaunchctl<'a>(&'a Device);

impl DeviceLaunchctl<'_> {
    fn start(&self, args: &[&str]) -> Result<sim_coresim::Running, String> {
        self.0.exec_start("launchctl", &owned(args), &[]).map_err(err)
    }

    /// `args` answered by the device's kept launchctl helper (#2740), well under a millisecond;
    /// `None` when the call is a spawned `launchctl`'s.
    fn helped(&self, args: &[&str]) -> Option<sim_coresim::ExecOutput> {
        let (stdout, stderr) = crate::launchctl_helper::helped(self.0, &owned(args), crate::launchd_env::TIMEOUT)?;
        Some(sim_coresim::ExecOutput { pid: 0, stdout, stderr })
    }
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

impl Launchctl for DeviceLaunchctl<'_> {
    fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
        match self.helped(args) {
            Some(out) => Ok(out),
            None => self.start(args)?.wait(None).map_err(err),
        }
    }

    fn run_all(&mut self, calls: &[Vec<&str>]) -> Vec<Result<sim_coresim::ExecOutput, String>> {
        // The helper answers in turn; what it leaves is spawned: every spawn first (each returns
        // once the program has started), then each read to EOF in turn: a launchctl change prints
        // a line at most, so none blocks on a full pipe meanwhile.
        let helped: Vec<Option<sim_coresim::ExecOutput>> = calls.iter().map(|args| self.helped(args)).collect();
        let started: Vec<Option<Result<sim_coresim::Running, String>>> =
            calls.iter().zip(&helped).map(|(args, h)| h.is_none().then(|| self.start(args))).collect();
        helped
            .into_iter()
            .zip(started)
            .map(|(h, s)| match (h, s) {
                (Some(out), _) => Ok(out),
                (None, Some(r)) => r.and_then(|r| r.wait(None).map_err(err)),
                (None, None) => Err("launchctl wasn't started".into()),
            })
            .collect()
    }
}

/// [`apply_profile`] over `run`, with the ledger at `ledger`: read before, written after.
fn apply_recorded(ledger: &Path, profile: &Profile, undo: bool, run: &mut impl Launchctl) -> Result<Applied, String> {
    // The lock covers each read-modify-write of the ledger, not the launchctl spawns between (a
    // farm's apply is tens of seconds, longer than a lock is held before it counts as stale).
    if undo {
        let plan = {
            let _lock = lock_ledger(ledger)?;
            read_ledger(ledger)?.undo(profile.name, profile.disabled, &profile_table())
        };
        let enable: Vec<&str> = plan.enable().collect();
        let (mut applied, _) = apply_jobs(&enable, true, run)?;
        applied.kept = plan.kept;
        // The ledger is read again: another process may have applied a profile meanwhile.
        let _lock = lock_ledger(ledger)?;
        let mut record = read_ledger(ledger)?;
        record.undo(profile.name, profile.disabled, &profile_table());
        write_ledger(ledger, &record)?;
        Ok(applied)
    } else {
        let (applied, before) = apply_jobs(profile.disabled, false, run)?;
        let _lock = lock_ledger(ledger)?;
        let mut record = read_ledger(ledger)?;
        let changed = match before {
            Some(before) => record.apply(profile.name, profile.disabled, &sim_core::launchd::parse_print_disabled(&before)),
            // The listing failed: what the labels were isn't known, and is never guessed.
            None => record.apply_unread(profile.name, profile.disabled),
        };
        if changed {
            write_ledger(ledger, &record)?;
        }
        Ok(applied)
    }
}

/// The lock of the ledger at `ledger` (and of the overrides file beside it), held until dropped.
/// Its directory is made 0700 first, as [`replace_file`] does, since it is under /private/var/tmp.
fn lock_ledger(ledger: &Path) -> Result<sim_android::StateLock, String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let dir = ledger.parent().ok_or("no directory")?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = ledger.file_name().and_then(|f| f.to_str()).unwrap_or(sim_core::launchd::LEDGER_FILE);
    sim_android::StateLock::take(dir, file)
}

/// [`apply_profile`] for `labels` over `run`: the reads one at a time, the changes in batches of
/// [`LAUNCHCTL_POOL`] (each batch's `disable`s, then its `bootout`s); also returns
/// `print-disabled` from before (`None` for an undo, or when it couldn't run).
fn apply_jobs(labels: &[&str], undo: bool, run: &mut impl Launchctl) -> Result<(Applied, Option<String>), String> {
    let loaded = if undo { String::new() } else { run.run(&["list"]).map(|o| o.stdout).unwrap_or_default() };
    let before = if undo { None } else { run.run(&["print-disabled", "system"]).map(|o| o.stdout).ok() };
    let listed = before.clone().unwrap_or_default();
    let todo = if undo { labels.to_vec() } else { still_on(labels, &loaded, &listed) };
    let already: Vec<&str> = labels.iter().copied().filter(|l| !todo.contains(l)).collect();
    let mut refused = Vec::new();
    for chunk in todo.chunks(LAUNCHCTL_POOL) {
        let targets: Vec<String> = chunk.iter().map(|label| format!("system/{label}")).collect();
        let verb = if undo { "enable" } else { "disable" };
        let changes: Vec<Vec<&str>> = targets.iter().map(|t| vec![verb, t.as_str()]).collect();
        for (label, changed) in chunk.iter().zip(run.run_all(&changes)) {
            if changed.as_ref().map_or(true, |o| launchctl_refused(&o.stderr)) {
                refused.push(*label);
            }
        }
        if !undo {
            // Reports failure in a simulator even when it stops the job: not read.
            let stops: Vec<Vec<&str>> = targets.iter().map(|t| vec!["bootout", t.as_str()]).collect();
            run.run_all(&stops);
        }
    }
    // Nothing changed (a device whose disables were preset before its boot): the listing read
    // before is the one after.
    let disabled = if todo.is_empty() { listed } else { run.run(&["print-disabled", "system"])?.stdout };
    Ok((profile_outcome(labels, &loaded, &already, &refused, &disabled, undo), before))
}

/// `create {profile}`: `profile`'s disables written into the new device's launchd overrides file
/// before it ever boots, as AutoMobile writes its own when it creates a simulator. Every later
/// boot (simee's, `simctl boot`, AutoMobile's) starts without the jobs on runtimes whose launchd
/// reads `/private/var/tmp` (iOS 18.6 and newer); iOS 18.0's reads the file CoreSimulator writes
/// at boot, so there nothing is written and the answer says the profile isn't applied (`applied:
/// false` and why): `boot {profile}` does it. A failed write leaves the device made and says why.
fn created_profile(info: &sim_core::device::DeviceInfo, profile: &Profile) -> Value {
    created_profile_at(&sim_core::launchd::disabled_plist_path(&info.udid), &info.runtime_id, profile)
}

fn created_profile_at(path: &Path, runtime_id: &str, profile: &Profile) -> Value {
    use sim_core::launchd::PresetRead;
    let read = sim_core::launchd::preset_read(runtime_id);
    if let PresetRead::Ignored(why) = read {
        return json!({"name": profile.name, "applied": false,
                      "reason": format!("{why}: `boot {{profile: \"{}\"}}` applies it", profile.name)});
    }
    match preset_disables(path, profile.name, profile.disabled) {
        Ok(n) => {
            let (applied, reason) = match read {
                PresetRead::Read => (json!(true), "written before the first boot, which this runtime's launchd reads".to_owned()),
                _ => (
                    Value::Null,
                    format!(
                        "written before the first boot, but this runtime hasn't been measured to read it: `boot {{profile: \"{}\"}}` applies it for certain",
                        profile.name
                    ),
                ),
            };
            json!({"name": profile.name, "applied": applied, "reason": reason, "preset": n, "path": path.display().to_string()})
        }
        Err(e) => json!({"name": profile.name, "applied": false, "reason": format!("not written: {e}"), "preset_error": e}),
    }
}

/// Writes `profile`'s disables into the shut-down device `udid`'s launchd overrides file (see
/// [`sim_core::launchd`]) before it boots, so that boot never loads the profile's jobs: a clone's
/// first boot then skips starting ~60 daemons and the disable and bootout spawns that would stop
/// them (measured, docs/farm.md). Keeps the file's other overrides; returns how many labels it
/// newly disabled. After the boot [`preset_held`] reads back what launchd used, and
/// [`apply_profile`] does whatever neither this nor the boot option did.
fn preset_profile(udid: &str, profile: &Profile) -> Result<usize, String> {
    preset_disables(&sim_core::launchd::disabled_plist_path(udid), profile.name, profile.disabled)
}

/// `profile {undo}` on a shut-down device: the profile's labels put back in its overrides file
/// as they were before simee's first profile (by the ledger beside it), except those another
/// applied profile holds, so a create-time preset is undone before the first boot.
fn undo_preset(udid: &str, profile: &Profile) -> Result<Value, String> {
    undo_preset_at(&sim_core::launchd::disabled_plist_path(udid), profile)
}

fn undo_preset_at(path: &Path, profile: &Profile) -> Result<Value, String> {
    let ledger = path.with_file_name(sim_core::launchd::LEDGER_FILE);
    let _lock = lock_ledger(&ledger)?;
    let entries = read_overrides(path)?;
    let mut record = read_ledger(&ledger)?;
    let plan = record.undo(profile.name, profile.disabled, &profile_table());
    let restored = sim_core::launchd::restore(&entries, &plan.restore);
    if restored != entries {
        replace_file(path, sim_core::launchd::render_entries(&restored).as_bytes())?;
    }
    write_ledger(&ledger, &record)?;
    // Only the labels that were disabled in the file and now aren't.
    let off: std::collections::HashSet<&str> = sim_core::launchd::disabled(&entries).collect();
    let enabled = plan.enable().filter(|l| off.contains(l)).count();
    Ok(json!({"name": profile.name, "enabled": enabled, "failed": [], "kept": plan.kept,
              "path": path.display().to_string()}))
}

/// The launchd overrides in the file at `path`: XML as launchd writes it, or a binary plist as
/// AutoMobile writes it; none when the file doesn't exist. Anything else is an error, so a caller
/// never rewrites a file it couldn't read.
fn read_overrides(path: &Path) -> Result<Vec<(String, bool)>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse_overrides(&bytes).ok_or_else(|| format!("{} isn't a property list simee reads", path.display()))
}

/// [`read_overrides`]' parse: a dictionary of booleans, XML or binary.
fn parse_overrides(bytes: &[u8]) -> Option<Vec<(String, bool)>> {
    use crate::prefs::plist::{Plist, decode, is_binary};
    if !is_binary(bytes) {
        return sim_core::launchd::parse(std::str::from_utf8(bytes).ok()?);
    }
    match decode(bytes).ok()? {
        Plist::Dict(entries) => entries
            .into_iter()
            .map(|(k, v)| match v {
                Plist::Bool(b) => Some((k, b)),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// simee's ledger at `path`; empty when there is none.
fn read_ledger(path: &Path) -> Result<sim_core::launchd::Ledger, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(sim_core::launchd::Ledger::parse(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes `ledger` to `path`; an empty one removes the file.
fn write_ledger(path: &Path, ledger: &sim_core::launchd::Ledger) -> Result<(), String> {
    if *ledger == sim_core::launchd::Ledger::default() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        };
    }
    replace_file(path, ledger.render().as_bytes())
}

/// The `disabled_jobs` for a boot of the shut-down device `udid` with `profile`: every label
/// disabled, over the overrides CoreSimulator's file for the device holds from its last boot (on
/// a runtime whose launchd_sim reads that file, iOS 18.0, they are launchd's own, and the boot
/// replaces the file with what it is given). Passed on every such boot: CoreSimulator deletes the
/// file on a boot without it.
fn boot_jobs(udid: &str, profile: &Profile) -> Vec<(String, bool)> {
    boot_jobs_from(&sim_core::launchd::boot_plist_path(udid), profile.disabled)
}

fn boot_jobs_from(path: &Path, labels: &[&str]) -> Vec<(String, bool)> {
    let entries = read_overrides(path).unwrap_or_default();
    sim_core::launchd::with(&entries, labels, true)
}

/// Whether this boot's launchd_sim (started after `boot_started`) read every one of `profile`'s
/// labels disabled: then none of its jobs was loaded and [`apply_profile`]'s spawns can be
/// skipped. Reads the overrides file in the directory launchd_sim used, the preset's
/// (`/private/var/tmp`) or the boot option's (`/private/tmp`), found by where it logged since the
/// boot. `Some(labels)` when it holds them all; `None` otherwise (a label enabled, no such file
/// or log: a runtime that keeps them elsewhere), and the caller spawns as before.
fn preset_held(udid: &str, profile: &Profile, boot_started: std::time::SystemTime) -> Option<usize> {
    let var_tmp = sim_core::launchd::disabled_plist_path(udid);
    let tmp = sim_core::launchd::boot_plist_path(udid);
    preset_held_in(&var_tmp, &tmp, profile.disabled, boot_started)
}

fn preset_held_in(var_tmp: &Path, tmp: &Path, labels: &[&str], boot_started: std::time::SystemTime) -> Option<usize> {
    let logged = |plist: &Path| std::fs::metadata(plist.with_file_name("launchd.log")).and_then(|m| m.modified()).ok();
    let read = match sim_core::launchd::data_dir_in_use(logged(var_tmp), logged(tmp), boot_started)? {
        sim_core::launchd::DataDir::VarTmp => var_tmp,
        sim_core::launchd::DataDir::Tmp => tmp,
    };
    let entries = parse_overrides(&std::fs::read(read).ok()?)?;
    sim_core::launchd::all_disabled(&entries, labels).then_some(labels.len())
}

/// Disables `labels` (the profile `name`'s) in the launchd overrides file at `path` (made, with
/// its directory, when missing; XML or binary, rewritten as XML); returns how many weren't
/// disabled there already. Records the profile, and what its labels were before, in the ledger
/// beside the file, so `profile {undo}` can put them back.
fn preset_disables(path: &Path, name: &str, labels: &[&str]) -> Result<usize, String> {
    let ledger = path.with_file_name(sim_core::launchd::LEDGER_FILE);
    let _lock = lock_ledger(&ledger)?;
    let entries = read_overrides(path)?;
    let off: std::collections::HashSet<&str> = sim_core::launchd::disabled(&entries).collect();
    let new = labels.iter().filter(|l| !off.contains(*l)).count();
    let mut record = read_ledger(&ledger)?;
    if new > 0 {
        replace_file(path, sim_core::launchd::render(&entries, labels, true).as_bytes())?;
    }
    if record.apply(name, labels, &entries) {
        write_ledger(&ledger, &record)?;
    }
    Ok(new)
}

/// Replaces the file at `path` with `bytes` by a rename, making its directory (0700) when missing.
fn replace_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let dir = path.parent().ok_or("no directory")?;
    // launchd_sim makes it 0700 when it doesn't exist.
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // The directory is under world-writable /private/var/tmp: a unique name, created exclusively.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let file = path.file_name().and_then(|f| f.to_str()).unwrap_or("file");
    let tmp = dir.join(format!("{file}.simee.{}.{nanos}", std::process::id()));
    write_new(&tmp, dir, bytes)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Writes `bytes` to a file that must not exist yet in `dir` (`create_new` is `O_CREAT|O_EXCL`,
/// which never follows a symlink planted at the name), and refuses a `dir` owned by another user:
/// the file just made is ours, so its owner is this process's uid (no libc needed).
fn write_new(path: &Path, dir: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt as _;
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| fail(&e))?;
    let checked = file.metadata().and_then(|m| Ok((m.uid(), std::fs::symlink_metadata(dir)?))).map_err(|e| fail(&e));
    let result = checked.and_then(|(uid, d)| {
        if d.file_type().is_symlink() || d.uid() != uid {
            Err(format!("{} isn't a directory owned by the current user; refusing to write the launchd overrides there", dir.display()))
        } else {
            file.write_all(bytes).map_err(|e| fail(&e))
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// A device's processes read through libproc (see [`crate::settle::Procs`]).
struct LibProc;

impl crate::settle::Procs for LibProc {
    fn list(&mut self) -> Vec<crate::settle::Entry> {
        sim_coresim::procs::list()
            .iter()
            .map(|p| crate::settle::Entry { pid: p.pid, ppid: p.ppid, springboard: p.name() == "SpringBoard" })
            .collect()
    }

    fn cpu(&mut self, pid: i32) -> Option<crate::settle::Cpu> {
        sim_coresim::procs::usage(pid)
            .map(|u| crate::settle::Cpu { total_s: u.cpu_ns as f64 / 1e9, background_s: u.background_ns as f64 / 1e9 })
    }
}

/// Waits until the booted device `udid` is settled by `rule`, reading its process tree (its
/// `launchd_sim` and descendants, nothing else on the host) every
/// [`crate::settle::IOS_SAMPLE_EVERY`]. `since_boot`: the
/// device was just booted, so the CPU its tree used before the first sample counts too.
fn wait_settled(udid: &str, rule: crate::settle::Rule, timeout: Duration, since_boot: bool) -> Settled {
    let settler = crate::settle::settler(rule, since_boot, false);
    wait_settled_from(udid, settler, timeout, std::time::Instant::now(), || crate::settle::Gate::Open)
}

/// [`wait_settled`] from `start` (a boot call's, for a wait that samples while the device boots)
/// behind `gate` (see [`crate::settle::wait`]): `at` and every sample's time are seconds from
/// `start`. Until the device's `launchd_sim` exists there is nothing to sample, and the wait
/// goes on.
fn wait_settled_from(
    udid: &str,
    settler: crate::settle::Settler,
    timeout: Duration,
    start: std::time::Instant,
    gate: impl FnMut() -> crate::settle::Gate,
) -> Settled {
    // Found by a scan of the host's processes, then reused while it is still a launchd_sim.
    let mut root: Option<i32> = None;
    let sample = || {
        if root.is_none_or(|r| !sim_coresim::procs::is_launchd_sim(r)) {
            root = sim_coresim::procs::launchd_sim(udid);
        }
        let t = start.elapsed().as_secs_f64();
        root.and_then(|r| crate::settle::tree(&mut LibProc, r)).map(|tree| (t, tree))
    };
    let mut clock = crate::settle::Host { start, every: crate::settle::IOS_SAMPLE_EVERY };
    crate::settle::wait(settler, timeout, sample, &mut clock, gate)
}

/// A device set and how to connect to it, for threads of a call's own.
type SetOpener = (Option<String>, Opener);

/// Boots `udids` with at most `concurrency` boots (and settle waits) in flight; one result per
/// device, in order: the `boot_device` timings, or `{device, error}`. `hook` is asked before each
/// device starts (one it stops gets its reason as the error) and told as each finishes. With
/// `clones`, `udids` are its reserved names and each slot makes its clone just before booting it
/// (#2733), so clones overlap boots instead of all preceding them.
fn boot_many(
    udids: &[String],
    concurrency: usize,
    plan: &BootPlan,
    hook: &dyn crate::progress::BootHook,
    on: &SetOpener,
    clones: Option<&ClonePlan>,
) -> Vec<Value> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(vec![Value::Null; udids.len()]);
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..concurrency.clamp(1, udids.len().max(1)) {
            scope.spawn(|| {
                // Each thread has its own service connection: the service's objects stay on the
                // thread that made them.
                let ctx = (on.1)(on.0.as_deref());
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(udid) = udids.get(i) else { break };
                    if let Err(why) = hook.start(i) {
                        if let Some(c) = clones {
                            c.skip(udid);
                        }
                        results.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[i] = json!({"device": udid, "error": why});
                        continue;
                    }
                    let queued_s = start.elapsed().as_secs_f64();
                    let result = sim_coresim::autoreleasepool(|| {
                        let ctx = match ctx.as_ref() {
                            Ok(ctx) => ctx,
                            Err(e) => {
                                if let Some(c) = clones {
                                    c.skip(udid);
                                }
                                return Err(e.clone());
                            }
                        };
                        let device = match clones {
                            Some(c) => c.make(ctx, udid)?,
                            None => ctx.device(udid).map_err(err)?,
                        };
                        boot_device(&device, plan, &|| hook.launching(i))
                    });
                    let mut value = result.unwrap_or_else(|e| json!({"device": udid, "error": e}));
                    value["started_s"] = json!(round(queued_s));
                    value["done_s"] = json!(round(start.elapsed().as_secs_f64()));
                    hook.finished(i, &value);
                    results.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[i] = value;
                }
            });
        }
    });
    results.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `boot_many` of `p`'s `devices`, with `hook` asked before each device starts and told as each
/// finishes.
pub(crate) fn boot_many_hooked(s: &mut Session, p: &Value, hook: &dyn crate::progress::BootHook) -> Result<Value, String> {
    boot_many_planned(s, p, hook, None)
}

/// [`boot_many_hooked`] of `clones`' planned clones (#2733): `p`'s `devices` are its reserved
/// names (some or all of them), and each boot slot makes its clone before it boots it.
pub(crate) fn boot_many_cloning(
    s: &mut Session,
    p: &Value,
    hook: &dyn crate::progress::BootHook,
    clones: &ClonePlan,
) -> Result<Value, String> {
    boot_many_planned(s, p, hook, Some(clones))
}

fn boot_many_planned(
    s: &mut Session,
    p: &Value,
    hook: &dyn crate::progress::BootHook,
    clones: Option<&ClonePlan>,
) -> Result<Value, String> {
    let udids = strings(p, "devices");
    if udids.is_empty() {
        return Err("give `devices`: a list of UDIDs or names".into());
    }
    let concurrency = crate::params::concurrency(p)?;
    let spares = crate::park::park_spare(p, udids.len())?;
    let connected = Instant::now();
    boot_connect(&Budget::new(connected, boot_timeout(p)))?;
    let connect_s = connected.elapsed();
    // Settles by default: the slot is held through the settle wait, so K bounds the boot
    // storms in flight (what the K sweep measured), not just the service's boot calls.
    let mut exact = Vec::with_capacity(udids.len());
    let mut runtimes = Vec::with_capacity(udids.len());
    let mut named = Vec::with_capacity(udids.len());
    for q in &udids {
        // A planned clone doesn't exist yet: its slot makes it, from the golden's runtime.
        if let Some(c) = clones {
            if !c.planned(q) {
                return Err(format!("`{q}` isn't one of this call's planned clones"));
            }
            exact.push(q.clone());
            runtimes.push(c.runtime_id().to_owned());
            continue;
        }
        let (_, info) = s.ctx()?.resolve(q).map_err(err)?;
        named.push((info.udid.clone(), info.name));
        exact.push(info.udid);
        runtimes.push(info.runtime_id);
    }
    // A golden is never booted here: clones of it are (`clone_from`).
    golden::refuse_goldens(&named)?;
    let mut plan = boot_plan(p, concurrency.min(udids.len()), true, || build_shapers(&runtimes))?;
    // Every device's boot counts the connect made for them all (#2380).
    plan.charged = connect_s;
    if spares > 0 && plan.settle.is_none() {
        return Err("park_spare parks devices once they settle: leave settle on".into());
    }
    let start = std::time::Instant::now();
    let mut results = boot_many(&exact, concurrency, &plan, hook, &(s.set()?, s.opener()), clones);
    let failed = results.iter().filter(|r| r.get("error").is_some()).count();
    let unsettled = results.iter().filter(|r| r["settled"] == json!(false)).count();
    let mut r = json!({"concurrency": concurrency, "all_s": round(start.elapsed().as_secs_f64()), "failed": failed,
        "unsettled": unsettled});
    if spares > 0 {
        r["parked"] = json!(crate::park::park_spares(&mut results, spares, |udid| park::park_now(s, udid)));
    }
    r["devices"] = Value::Array(results);
    Ok(r)
}

/// The OS name a bare runtime number means for a device type of `form_factor` (iOS when unknown).
fn ios_family(form_factor: Option<FormFactor>) -> &'static str {
    match form_factor {
        Some(FormFactor::Watch) => "watchOS",
        Some(FormFactor::Tv) => "tvOS",
        Some(FormFactor::Vision) => "visionOS",
        _ => "iOS",
    }
}

/// Rejects a `create` whose device type isn't the requested form factor. CarPlay (auto) is valid
/// for iOS but isn't a device type of its own.
fn check_form_factor(ctx: &Context, device_type: &str, form_factor: FormFactor) -> Result<(), String> {
    if form_factor == FormFactor::Auto {
        return Err("CarPlay is a display attached to an iPhone simulator, not a device type: create an iPhone, boot it, then call \
                    `carplay` with on=true"
            .into());
    }
    let types = ctx.device_types().map_err(err)?;
    let actual = types.iter().find(|t| t.name == device_type || t.identifier == device_type).and_then(|t| t.form_factor);
    match actual {
        Some(actual) if actual != form_factor => {
            Err(format!("device type `{device_type}` is a {}, not a {}", actual.as_str(), form_factor.as_str()))
        }
        _ => Ok(()),
    }
}

/// `import` of an iOS bundle (#421): a new simulator `name` in the call's device set, of the
/// bundle's device type on its runtime (identifier and build, refused when not installed), with
/// the bundle's data directory. Like `create`, it makes the set's directory.
fn import(s: &mut Session, p: &Value) -> Result<Value, String> {
    if let Some(set) = s.set()? {
        std::fs::create_dir_all(&set).map_err(|e| format!("the device set {set}: {e}"))?;
    }
    let ctx = s.ctx()?;
    let (from, name) = (need_str(p, "from")?, need_str(p, "name")?);
    if p.get("allow_mismatch").and_then(Value::as_bool) == Some(true) {
        return Err("`allow_mismatch` is Android's: an iOS bundle needs its runtime's build".into());
    }
    let reader = sim_bundle::Reader::open(Path::new(from)).map_err(err)?;
    let im = sim_bundle::ios::import(&sim_coresim::Bundles(ctx), reader, name).map_err(err)?;
    let info = ctx.device(&im.device.udid).map_err(err)?.info();
    let m = &im.manifest;
    Ok(json!({
        "device": info,
        "runtime": {"identifier": im.runtime.identifier, "name": im.runtime.name, "version": im.runtime.version,
            "build": im.runtime.build},
        "dropped": m.dropped,
        "extracted": im.extracted,
        "exported_as": m.device.name,
        "guest_identity": m.guest_identity,
        "note": sim_bundle::ios::DUPLICATED_IDENTITY,
        "notes": im.notes,
        "resume": m.resume,
        "relink_hints": m.links,
    }))
}

/// The simulator behind `app_export` and `app_import`'s host side.
struct AppControl(Device);

impl crate::app_bundle::Control for AppControl {
    fn install(&self, app: &Path) -> Result<(), String> {
        self.0.install(&app.to_string_lossy()).map_err(err)
    }

    fn launch(&self, bundle_id: &str) -> Result<(), String> {
        self.0.launch(bundle_id).map(|_| ()).map_err(err)
    }

    fn terminate(&self, bundle_id: &str) -> Result<(), String> {
        self.0.terminate(bundle_id).map_err(err)
    }
}

/// `app_export` and `app_import` of one app of an iOS simulator (#174): its containers on the
/// host, through `sim_bundle::app_ios`.
fn app_bundle(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    use crate::app_bundle::{Files, export_json, import_json, include_param};
    let device = s.device(p)?;
    let udid = device.info().udid;
    let control = AppControl(device);
    let svc = sim_coresim::Bundles(s.ctx()?);
    if method == "app_export" {
        let (id, to) = (need_str(p, "bundle_id")?, need_str(p, "to")?);
        let include = include_param(p, sim_core::platform::Platform::Ios)?;
        let ex = sim_bundle::app_ios::export(&svc, &Files(&control), &udid, id, include, Path::new(to), &sim_bundle::Options::default())
            .map_err(err)?;
        return export_json(&udid, to, &ex.manifest, &ex.summary, &ex.left_out);
    }
    let from = need_str(p, "from")?;
    let reader = sim_bundle::Reader::open(Path::new(from)).map_err(err)?;
    let done = sim_bundle::app_ios::import(&svc, &Files(&control), reader, &udid).map_err(err)?;
    Ok(import_json(&udid, from, &done.manifest, &done.applied, &done.skipped, done.installed, None))
}

/// `runtimes` with the next step for each unavailable one (#2379): another installed Xcode that
/// runs it, a service restart for an image that isn't mounted, or a download. Apple's reason is
/// always there (in-process); the fix asks simctl under each installed Xcode, so only when `detail`
/// (`explain: true`, or an error naming the runtime) or nothing is usable
/// ([`sim_core::runtime_why::explain`]).
fn explained(mut runtimes: Vec<sim_core::device::RuntimeInfo>, detail: bool) -> Vec<sim_core::device::RuntimeInfo> {
    sim_core::runtime_why::explain(&mut runtimes, detail, crate::tooling::apple::runtime_hints);
    runtimes
}

/// Dispatches one device method.
pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let ok = |r: sim_coresim::Result<()>| r.map(|()| Value::Null).map_err(err);
    match method {
        "devices" => {
            let booted = p.get("booted").and_then(Value::as_bool).unwrap_or(false);
            let list: Vec<_> =
                s.ctx()?.devices().map_err(err)?.iter().map(Device::info).filter(|d| !booted || d.state == DeviceState::Booted).collect();
            serde_json::to_value(list).map_err(err)
        }
        "runtimes" => {
            let detail = p.get("explain").and_then(Value::as_bool).unwrap_or(false);
            serde_json::to_value(explained(s.ctx()?.runtimes().map_err(err)?, detail)).map_err(err)
        }
        "device_types" => serde_json::to_value(s.ctx()?.device_types().map_err(err)?).map_err(err),
        "create" => {
            crate::android::reject_android_hw("create", p)?;
            let device_type = need_str(p, "device_type")?;
            // The one method that makes a device set's directory (#409): opening a set makes none.
            if let Some(set) = s.set()? {
                std::fs::create_dir_all(&set).map_err(|e| format!("the device set {set}: {e}"))?;
            }
            if let Some(form_factor) = opt_form_factor(p)? {
                check_form_factor(s.ctx()?, device_type, form_factor)?;
            }
            // Checked before the device is made: an unknown name creates nothing.
            let profile = profile_param(p)?;
            let runtimes = s.ctx()?.runtimes().map_err(err)?;
            let ty = s.ctx()?.device_types().map_err(err)?.into_iter().find(|t| t.name == device_type || t.identifier == device_type);
            let ff = ty.as_ref().and_then(|t| t.form_factor);
            // The runtime must run this device type: a bare `27.2` is the general iOS 27.2, not a
            // device-specific one of the same name (#2854).
            let type_id = ty.as_ref().map(|t| t.identifier.as_str());
            let (runtime, picked) = match str_param(p, "runtime") {
                Some(query) => {
                    let os = ios_family(ff);
                    let found = sim_core::device::resolve_runtime(&runtimes, query, os, type_id)
                        .ok_or_else(|| sim_core::device::runtime_not_installed(&explained(runtimes.clone(), true), query))?;
                    (
                        found.identifier.clone(),
                        (!found.identifier.eq_ignore_ascii_case(query) && !found.name.eq_ignore_ascii_case(query))
                            .then(|| found.name.clone()),
                    )
                }
                None => {
                    let found = sim_core::device::default_runtime(&runtimes, ff, type_id).ok_or_else(|| {
                        let list: Vec<String> =
                            runtimes.iter().filter(|r| r.available).map(|r| format!("{} ({})", r.name, r.identifier)).collect();
                        let fits = |r: &&sim_core::device::RuntimeInfo| {
                            sim_core::form_factor::runtime_fits(
                                sim_core::platform::Platform::Ios,
                                ff.unwrap_or(sim_core::form_factor::FormFactor::Phone),
                                &r.identifier,
                            )
                        };
                        let off: Vec<String> = explained(runtimes.clone(), true)
                            .iter()
                            .filter(|r| !r.available)
                            .filter(fits)
                            .map(sim_core::runtime_why::describe)
                            .collect();
                        format!(
                            "no installed {} runtime runs `{device_type}`; installed: {}{}. `simee runtimes` lists them; \
                             `simee tooling setup` or Xcode's Settings > Components downloads one",
                            ios_family(ff),
                            if list.is_empty() { "none".to_owned() } else { list.join(", ") },
                            if off.is_empty() { String::new() } else { format!("; installed but unavailable: {}", off.join(", ")) }
                        )
                    })?;
                    (found.identifier.clone(), Some(found.name.clone()))
                }
            };
            let runtime = runtime.as_str();
            // The service's own refusal ("Incompatible device") names neither: say which runtime.
            let d = s.ctx()?.create(need_str(p, "name")?, device_type, runtime).map_err(|e| match e {
                sim_coresim::Error::Service { .. } => {
                    let name = runtimes.iter().find(|r| r.identifier == runtime).map_or("", |r| r.name.as_str());
                    format!("{} (`{device_type}` on {name} {runtime})", err(e))
                }
                e => err(e),
            })?;
            let mut v = serde_json::to_value(d.info()).map_err(err)?;
            if let Some(name) = picked {
                v["runtime_picked"] = json!(format!(
                    "{name} (the call's `runtime` {})",
                    if str_param(p, "runtime").is_some() { "matched it" } else { "was omitted: the newest usable one" }
                ));
            }
            if let Some(profile) = profile {
                v["profile"] = created_profile(&d.info(), profile);
            }
            Ok(v)
        }
        "delete" => {
            let d = s.device(p)?;
            // It must be shut down first, as Android's `delete` demands; a stuck state names a way out (#2381).
            let info = d.info();
            if let Some(why) = sim_core::device_stuck::delete_refusal(&info.name, &device_arg(&d), d.state()) {
                return Err(why);
            }
            let udid = info.udid;
            end_hinge(&udid);
            s.ctx()?.delete(&d).map_err(err)?;
            crate::camera::ios_stopped(&udid);
            forget_vision(&udid);
            // The service leaves launchd_sim's directory (its log, ~1-3 MB, and the disables)
            // behind, and the one it wrote a boot's `disabled_jobs` to (launchd's own on iOS
            // 18.0); both are keyed by the UDID, so nothing reads them again.
            if !udid.is_empty() {
                for plist in [sim_core::launchd::disabled_plist_path(&udid), sim_core::launchd::boot_plist_path(&udid)] {
                    if let Some(dir) = plist.parent() {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                }
            }
            Ok(Value::Null)
        }
        "boot" => {
            crate::android::reject_android_hw("boot", p)?;
            // One deadline for the connect, the boot call and the wait (#2380).
            let called = Instant::now();
            let ready = ready::ready_param(p)?;
            boot_connect(&Budget::new(called, boot_timeout(p)))?;
            let d = s.device(p)?;
            if ready == sim_core::boot_ready::Ready::Ui {
                ready::supported(&d)?;
            }
            let mut plan = boot_plan(p, 1, false, || build_shapers(&[d.info().runtime_id]))?;
            plan.charged = called.elapsed();
            let mut timed = boot_device(&d, &plan, &crate::progress::launching)?;
            // The device's saved camera links (#323): its feed and the device-wide injection.
            crate::camera::ios_booted(s, &d.info().udid);
            // `ready: "ui"` (#2485): then SpringBoard's screen readable, before the boot's deadline
            // (after the settle wait, when there is one): `settle {ready: "ui"}`'s wait, on `auto`
            // (`boot` takes no `backend`). A UI that isn't readable in time leaves the boot's
            // result and adds `ui_ready: false`, `ui_error` (as `settle` answers `settled: false`).
            if ready == sim_core::boot_ready::Ready::Ui {
                let deadline = called + boot_timeout(p);
                let (set, udid) = (s.set()?, d.info().udid);
                let ui = ready::run_ui(
                    p,
                    (|| ready::native_check(&d), || ready::native(set, &udid, deadline, called)),
                    (|| ready::stock_check(&d), || ready::stock(&d, deadline, called)),
                )
                .map_err(|e| format!("{} booted, but {e}", d.info().name))?;
                ready::merge(&mut timed, ui);
                return Ok(timed);
            }
            // Without settle or a profile, `boot` answers as it always has.
            Ok(if plan.settle.is_some() || plan.profile.is_some() { timed } else { Value::Null })
        }
        "boot_many" => boot_many_hooked(s, p, &crate::progress::Unwatched),
        "golden_ensure" => golden::ensure(s, p),
        "golden_list" => golden::list(s),
        "park" => park::park(s, p),
        "unpark" => park::unpark(s, p),
        "settle" => {
            let d = s.device(p)?;
            if d.state() != DeviceState::Booted {
                return Err(format!("{} isn't booted", d.info().name));
            }
            let (rule, timeout) = settle_options(p)?;
            let ready = ready::ready_param(p)?;
            let traced = opt_bool(p, "settle_trace")?.unwrap_or(false);
            let start = std::time::Instant::now();
            // `ready: "ui"` (#2485): SpringBoard's screen readable first, then the quiet wait in
            // what is left of `timeout_s`; both times count from the call's start.
            let ui = if ready == sim_core::boot_ready::Ready::Ui {
                let (set, udid) = (s.set()?, d.info().udid);
                let deadline = start + timeout;
                let ui = ready::run_ui(
                    p,
                    (|| ready::native_check(&d), || ready::native(set, &udid, deadline, start)),
                    (|| ready::stock_check(&d), || ready::stock(&d, deadline, start)),
                )?;
                // The time is spent: the answer is the timeout, with what was last read.
                if let Some(why) = ready::not_ready(&ui) {
                    return Err(format!("{}: {why}", d.info().name));
                }
                Some(ui)
            } else {
                None
            };
            let settler = crate::settle::settler(rule, false, traced);
            let open_s = start.elapsed().as_secs_f64();
            let left = timeout.saturating_sub(start.elapsed());
            let Settled { at, settler } = wait_settled_from(&d.info().udid, settler, left, start, || crate::settle::Gate::Open);
            let settle_s = at.ok_or_else(|| not_settled(&settler, rule, timeout))?;
            let mut result = json!({"settle_s": round(settle_s)});
            if let Some(ui) = ui {
                ready::merge(&mut result, ui);
            }
            put_load(&mut result, &settler);
            if traced {
                crate::settle::put_trace(&mut result, &settler, rule, open_s);
            }
            Ok(result)
        }
        "profile" => {
            let d = s.device(p)?;
            let profile = profile(need_str(p, "name")?)?;
            let undo = p.get("undo").and_then(Value::as_bool).unwrap_or(false);
            // A shut-down device's preset (`create {profile}`) is undone in its overrides file.
            if undo && d.state() == DeviceState::Shutdown {
                return undo_preset(&d.info().udid, profile);
            }
            if d.state() != DeviceState::Booted {
                return Err(format!("{} isn't booted", d.info().name));
            }
            let mut r = apply_profile(&d, profile, undo)?.to_json(undo);
            r["name"] = json!(profile.name);
            Ok(r)
        }
        "clone" => {
            let template = s.device(p)?;
            if template.state() != DeviceState::Shutdown {
                return Err(format!("{} must be shut down to clone it", template.info().name));
            }
            let (d, relocated) = clone_isolation::clone(s.ctx()?, &template, need_str(p, "name")?)?;
            let mut out = serde_json::to_value(d.info()).map_err(err)?;
            out["relocated"] = relocated;
            Ok(out)
        }
        "rename" => {
            // One rename at a time in this process, so two to one name can't both pass the check.
            // Other processes can still race it: CoreSimulator itself allows duplicate names.
            static RENAMING: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = RENAMING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let d = s.device(p)?;
            let info = d.info();
            let all: Vec<_> = s.ctx()?.devices().map_err(err)?.iter().map(|d| d.info()).collect();
            let name = sim_core::device::checked_name(
                need_str(p, "name")?,
                &info.udid,
                all.iter().map(|d| (d.udid.as_str(), d.name.as_str())),
                [],
            )?;
            s.ctx()?.rename(&d, &name).map_err(err)?;
            Ok(json!({"device": info.udid, "name": name, "previous": info.name}))
        }
        "export" => {
            let udid = s.device(p)?.info().udid;
            let to = need_str(p, "to")?;
            let opts = sim_bundle::Options { links: crate::links::hints_in(p), ..Default::default() };
            let ex = sim_bundle::ios::export(&sim_coresim::Bundles(s.ctx()?), &udid, Path::new(to), &opts).map_err(err)?;
            let m = &ex.manifest;
            Ok(json!({
                "device": udid,
                "to": to,
                "summary": ex.summary,
                "identity": m.identity,
                "captures": m.captures,
                "resume": m.resume,
                "secrets": m.secrets,
                "guest_identity": m.guest_identity,
                "dropped": m.dropped,
                "left_out": ex.left_out,
                "links": m.links,
            }))
        }
        "import" => import(s, p),
        "app_export" | "app_import" => app_bundle(s, method, p),
        // Two backends (#2428, #2443): native finds the bundle container on the host (a system
        // app's bundle in the runtime root, #3188), stock asks `simctl get_app_container`; both
        // read the same bundle.
        "app_info" => crate::backend::run(
            "app_info",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (
                |s: &mut Session| {
                    need_str(p, "bundle_id")?;
                    let d = s.device(p)?;
                    let root = d.runtime_root().ok().map(std::path::PathBuf::from);
                    crate::app_info::ios_app_find(Path::new(&d.data_path()), root.as_deref(), p)
                },
                |_: &mut Session, app: std::path::PathBuf| crate::app_info::ios_bundle(&app, need_str(p, "bundle_id")?),
            ),
            (
                |s: &mut Session| {
                    need_str(p, "bundle_id")?;
                    booted_with_simctl(s, p)
                },
                |_: &mut Session, d: Device| app_info_stock(&d, p),
            ),
        ),
        // A device that stops (or is erased, which removes its socket) takes its camera feed with it.
        "shutdown" | "erase" => {
            let d = s.device(p)?;
            // Erasing wipes `<data>/`, the device's `links.json` with it: keep the links
            // (docs/design/device-links.md, "Persistence").
            let links_dir = std::path::PathBuf::from(d.data_path()).join("simee");
            let links_file = crate::links::records::LINKS_FILE;
            let kept = if method == "erase" { std::fs::read_to_string(links_dir.join(links_file)).ok() } else { None };
            end_hinge(&d.info().udid);
            let done = if method == "shutdown" {
                if opt_bool(p, "force")?.unwrap_or(false) {
                    force_shutdown(&d)
                } else {
                    shutdown_device(&d).map_err(|e| with_way_out(&d, e)).map(|()| Value::Null)
                }
            } else {
                ok(d.erase())
            };
            if let Some(text) = kept {
                sim_android::StateLock::take(&links_dir, links_file)
                    .and_then(|_lock| sim_android::write_state_file(&links_dir, links_file, Some(&text)))
                    .map_err(|e| format!("{} was erased but its links weren't kept: {e}", d.info().name))?;
            }
            let done = done?;
            crate::camera::ios_stopped(&d.info().udid);
            forget_vision(&d.info().udid);
            Ok(done)
        }
        "screen" => {
            let (w, h) = screen_size(s, p)?;
            Ok(json!({"width": w, "height": h}))
        }
        "safe_area" => safe_area(s, p),
        // Two backends (#2428): native is the framebuffer, stock `xcrun simctl io screenshot`.
        "screenshot" => crate::backend::run(
            "screenshot",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |s| s.device(p).ok().and_then(|d| sim_trace::xctrace::runtime_version(&d.info().runtime_id)).map(|(major, _)| major),
            (|_: &mut Session| Ok(()), |s: &mut Session, ()| screenshot(s, p)),
            (|s: &mut Session| screenshot_stock_check(s, p), |_: &mut Session, d: Device| screenshot_stock(&d, p)),
        ),
        // What is in front (#2447). Two backends (#2428): native is observe's helper and
        // SpringBoard's notification states through CoreSimulator; stock is `simctl spawn`'s
        // notifyutil and launchctl list, and the host's ps for the focal app.
        "foreground" => crate::backend::run(
            "foreground",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (|s: &mut Session| s.device(p), |s: &mut Session, d: Device| foreground(s, &d)),
            (|s: &mut Session| foreground_stock_check(s, p), |_: &mut Session, d: Device| foreground_stock(&d)),
        ),
        // Wake and unlock (#2450). Native is the HID and SpringBoard's lock state; the stock tools
        // send no input, so there is no stock path.
        "wake_and_unlock" => crate::backend::run(
            "wake_and_unlock",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (|s: &mut Session| s.device(p), |s: &mut Session, d: Device| wake_and_unlock(s, p, d)),
            (
                |_: &mut Session| -> Result<(), String> { Err("simctl sends no input: no stock wake_and_unlock".into()) },
                |_: &mut Session, ()| -> Result<Value, String> { Err("simctl sends no input: no stock wake_and_unlock".into()) },
            ),
        ),
        // An app's lifecycle (#2442). Two backends (#2428): native is libproc, `foreground`'s
        // native read, the HID and kill(2); stock is `simctl spawn`'s launchctl, the host's ps and
        // `foreground`'s stock read.
        m if crate::app_state::METHODS.contains(&m) => app_state::call(s, m, p),
        "wait_idle" => wait_idle(s, p),
        "startup_time" => startup_time(s, p),
        "frames" => {
            let window = crate::frames::window(p)?;
            let device = s.device(p)?;
            if device.state() != DeviceState::Booted {
                return Err(format!("{} isn't booted", device.info().name));
            }
            let udid = device.info().udid;
            let r = crate::frames::ios::rollup(&udid, window, s.opener(), s.set()?)?;
            Ok(crate::frames::rollup_json(&udid, sim_core::platform::Platform::Ios, crate::frames::IOS_SOURCE, &r))
        }
        "frame_stats" => frame_stats(s, p),
        "contrast_check" => crate::contrast::run(&mut ContrastTarget { s, p }, p),
        // Native: observe's in-device helper; stock: the host's accessibility translator (#2746).
        "a11y_tree" | "a11y_element" => crate::backend::run(
            method,
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (|_| Ok(()), |s, ()| crate::a11y::run(&mut A11yTarget { s, p, reader: A11yReader::Helper }, method, p)),
            (|_| Ok(()), |s, ()| crate::a11y::run(&mut A11yTarget { s, p, reader: A11yReader::Translator }, method, p)),
        ),
        m if INPUT_METHODS.contains(&m) => input(s, m, p),
        "rotate" => {
            let device = s.device(p)?;
            if duo::folds(&device.info().device_type_id) {
                duo_rotate(s, p, &device)
            } else if str_param(p, "via").is_some() {
                Err(format!(
                    "`via` picks how an iPhone Duo turns ({}); {} turns by its orientation event",
                    duo::Via::CHOICES,
                    device.info().name
                ))
            } else {
                rotate(&device, opt_orientation(p)?)
            }
        }
        "fold" if opt_bool(p, "continuous")? == Some(true) => fold_continuous(s, p),
        "fold" => {
            let device = s.device(p)?;
            // The same per-device lock as `rotate`: a fold and a turn of one device don't interleave.
            let lock = turn_lock(&device.info().udid);
            let _turning = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            TURNS.fetch_add(1, Ordering::AcqRel);
            let folded = crate::duo::fold(&device, p);
            TURNS.fetch_add(1, Ordering::AcqRel);
            crate::duo::forget_turn(&device.info().udid);
            // A fold that told SpringBoard an orientation (laptop, tent, or one given) turned the
            // device: a bare `rotate` turns on from there.
            if let Some(o) = folded.as_ref().ok().and_then(|r| r["orientation"].as_str()).and_then(Orientation::parse) {
                remember_orientation(&device.info().udid, o);
            }
            folded
        }
        "carplay" => {
            let on = need_bool(p, "on")?;
            let device = s.device(p)?;
            let shim = carplay_needs_shim(&device.info(), on)?;
            if !on {
                return carplay_off(&device, shim).map(|_| Value::Null);
            }
            // iOS 27: CarPlayApp crashes without the shim (an Apple bug, #831). It goes in before
            // the display attaches, since the attach launches CarPlayApp: attaching first crashed
            // that launch. A shim that can't go in leaves CarPlay off rather than attached and black.
            if shim {
                carplay_shim(&device, true)?;
            }
            let attached = device
                .set_carplay(true)
                .map_err(err)
                .and_then(|plan| if shim { carplay_app_ready(&device).map(|()| plan) } else { Ok(plan) });
            let plan = match attached {
                Ok(plan) => plan,
                Err(e) => {
                    // Not left attached and black: the display and the shim come out again.
                    if shim {
                        let _ = device.set_carplay(false);
                        let _ = carplay_shim(&device, false);
                    }
                    return Err(e);
                }
            };
            let size = carplay_screen(plan);
            Ok(json!({"display": "carplay", "width": size.width, "height": size.height}))
        }
        // Universal links (#3052): `route: "app"` approves the app's domain in swcd first.
        "open_url" => open_url(s, p),
        // One path (#3052): swcd's database in process; simctl has no associated-domains command.
        "app_links" => crate::backend::run(
            "app_links",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (
                |s: &mut Session| Ok((s.device(p)?, sim_core::app_links::Call::parse(p)?)),
                |_: &mut Session, (d, call): (Device, sim_core::app_links::Call)| app_links(&d, &call),
            ),
            (
                |_: &mut Session| -> Result<(), String> { Err("simctl has no associated-domains command: no stock app_links".into()) },
                |_: &mut Session, ()| -> Result<Value, String> {
                    Err("simctl has no associated-domains command: no stock app_links".into())
                },
            ),
        ),
        "install" => {
            crate::backend::refuse_on_bypass("install", p, "on iOS")?;
            for key in ["paths", "downgrade", "grant_all", "test", "user", "existing"] {
                if p.get(key).is_some_and(|v| !v.is_null() && *v != json!(false) && *v != json!([])) {
                    return Err(format!("`install` takes `{key}` for Android devices only (an iOS device installs one .app: `path`)"));
                }
            }
            let path = need_str(p, "path")?;
            let d = s.device(p)?;
            // `if_changed` and `reset_data` (#3051): skip an identical build, clear the app's data.
            let Some(mut check) = crate::install_check::Ios::read(p, Path::new(path))? else { return ok(d.install(path)) };
            let data = d.data_path();
            let terminate = |id: &str| {
                // Not running is nothing to stop.
                let _ = d.terminate(id);
            };
            if let Some(skipped) = check.skip(Path::new(&data), terminate)? {
                return Ok(skipped);
            }
            d.install(path).map_err(err)?;
            check.after(Path::new(&data), terminate)
        }
        "uninstall" => ok(s.device(p)?.uninstall(need_str(p, "bundle_id")?)),
        "launch" => {
            let d = s.device(p)?;
            let bundle = need_str(p, "bundle_id")?;
            refuse_being_updated(&d, bundle)?;
            if let Some(key) = sim_core::launch::INTENT_KEYS.iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null())) {
                let hint = if *key == "backend" { "" } else { " (an Android app starts from an intent: see `intent`)" };
                return Err(format!("`launch` takes `{key}` for Android devices only{hint}"));
            }
            let mut env = pairs(p, "env");
            if p.get("shaped").and_then(Value::as_bool).unwrap_or(false) {
                env.extend(shaper_env(&d)?);
            }
            if opt_bool(p, "malloc_stack_logging")?.unwrap_or(false) {
                env.push(("MallocStackLogging".into(), "1".into()));
            }
            if opt_bool(p, "ui_trace")?.unwrap_or(false) {
                insert_library(&mut env, &ui_tracer(&d)?)?;
            }
            add_app_shim(&mut env, crate::app_shim::launch_env(Path::new(&d.data_path()), bundle), || app_shim(&d))?;
            let pid = launch_app(&d, bundle, &strings(p, "args"), &env, launch_restart(p)?)?;
            Ok(json!({"pid": pid}))
        }
        "terminate" => ok(s.device(p)?.terminate(need_str(p, "bundle_id")?)),
        "apps" => serde_json::to_value(s.device(p)?.installed_apps().map_err(err)?).map_err(err),
        "appearance" => {
            let mode = match need_str(p, "mode")? {
                "light" => Appearance::Light,
                "dark" => Appearance::Dark,
                other => return Err(format!("unknown mode `{other}` (light or dark)")),
            };
            ok(s.device(p)?.set_appearance(mode))
        }
        // A simulator never locks itself (`sim_core::awake`): nothing to change, nothing to put back.
        "screen_awake" => {
            s.device(p)?;
            Ok(json!({"on": true, "changed": false, "prior": null, "backend_used": "native",
                "note": "a simulator never locks itself: SpringBoard's idle timer doesn't run on one, so it stays awake already"}))
        }
        "location" => ok(s.device(p)?.set_location(need_f64(p, "latitude")?, need_f64(p, "longitude")?)),
        // Two backends (#2428): native is CoreSimulator's privacy calls, stock is `simctl privacy`;
        // both read back from the device's TCC.db and locationd's plist.
        "privacy" => crate::backend::run(
            "privacy",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (|s: &mut Session| s.device(p), |_: &mut Session, d: Device| privacy::call(&d, p)),
            (
                |s: &mut Session| {
                    let d = s.device(p)?;
                    privacy::stock_check(&d, p)?;
                    Ok(d)
                },
                |_: &mut Session, d: Device| privacy::call_stock(&d, p),
            ),
        ),
        "push" => {
            let payload = p.get("payload").ok_or("missing parameter `payload`")?;
            ok(s.device(p)?.push(need_str(p, "bundle_id")?, &payload.to_string()))
        }
        "status_bar" => {
            let pick = |key: &str, table: &[&str]| -> Result<Option<u64>, String> {
                match str_param(p, key) {
                    Some(name) => debug::index_of(table, name).map(Some).ok_or_else(|| format!("unknown {key} `{name}`")),
                    None => Ok(None),
                }
            };
            let bars = |key: &str| opt_u64(p, key).unwrap_or(3);
            let overrides = StatusBar {
                time: str_param(p, "time").map(str::to_owned),
                data_network: pick("data_network", debug::DATA_NETWORKS)?,
                wifi: pick("wifi_mode", debug::RADIO_MODES)?.map(|m| (m, bars("wifi_bars"))),
                cellular: pick("cellular_mode", debug::RADIO_MODES)?.map(|m| (m, bars("cellular_bars"))),
                operator: str_param(p, "operator").map(str::to_owned),
                battery: pick("battery_state", debug::BATTERY_STATES)?.map(|st| (st, opt_u64(p, "battery_level").unwrap_or(100))),
            };
            ok(s.device(p)?.override_status_bar(&overrides))
        }
        "clear_status_bar" => ok(s.device(p)?.clear_status_bar()),
        "content_size" => {
            let size = p.get("size").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).ok_or("missing parameter `size`")?;
            let category = debug::content_size(&size).ok_or_else(|| format!("unknown size `{size}`"))?;
            ok(s.device(p)?.set_content_size(category))
        }
        // The pasteboard's plain text (#162), through the simctl helpers `type` pastes with. The
        // device is looked up first, so one the set lacks is named as every other method names it.
        "clipboard_get" => {
            let (set, udid) = (s.set()?, s.device(p)?.udid());
            clipboard_get(&paste::Simctl { set: set.as_deref(), udid: &udid })
        }
        "clipboard_set" => {
            let (set, udid) = (s.set()?, s.device(p)?.udid());
            clipboard_set(&paste::Simctl { set: set.as_deref(), udid: &udid }, need_str(p, "text")?)
        }
        // Language, locale, an app's language, time zone and right-to-left (#164).
        "locale" => locale(s.set()?.as_deref(), &s.device(p)?, p),
        // Photos and videos into the Photos library (#163).
        "add_media" => add_media(&s.device(p)?, p),
        // Documents into the Files app's "On My iPhone" (#3047): a copy into the local File
        // Provider's storage; simctl has no command for the Files app, so there is no stock path.
        "add_files" => crate::backend::run(
            "add_files",
            sim_core::platform::Platform::Ios,
            p,
            s,
            |_| None,
            (|s: &mut Session| s.device(p), |_: &mut Session, d: Device| crate::add_files::ios(std::path::Path::new(&d.data_path()), p)),
            (
                |_: &mut Session| -> Result<(), String> { Err("simctl has no command for the Files app: no stock add_files".into()) },
                |_: &mut Session, ()| -> Result<Value, String> {
                    Err("simctl has no command for the Files app: no stock add_files".into())
                },
            ),
        ),
        "increase_contrast" => ok(s.device(p)?.set_increase_contrast(need_bool(p, "on")?)),
        // The display accommodations by one set of names on both platforms (#674).
        "accessibility" => accessibility(s.set()?.as_deref(), &s.device(p)?, Some(sim_core::accessibility::Request::parse(p)?)),
        "accessibility_reset" => accessibility(s.set()?.as_deref(), &s.device(p)?, None),
        "dynamic_island" => ok(s.device(p)?.set_dynamic_island_suppressed(need_bool(p, "suppressed")?)),
        "backlight" => ok(s.device(p)?.set_backlight(need_bool(p, "on")?)),
        "keyboard_language" => ok(s.device(p)?.set_keyboard_language(need_str(p, "language")?)),
        "hardware_keyboard" => ok(s.device(p)?.set_hardware_keyboard(need_bool(p, "on")?)),
        // The hardware keyboard's layout, the host's by default (#1244).
        "keyboard_layout" => keyboard_layout(s.set()?.as_deref(), &s.device(p)?, p),
        "ca_debug" => {
            let option =
                p.get("option").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).ok_or("missing parameter `option`")?;
            let id = debug::ca_option(&option).ok_or_else(|| format!("unknown option `{option}`"))?;
            let on = need_bool(p, "on")?;
            ok(s.device(p)?.set_ca_debug(id, on))
        }
        "ca_debug_state" => {
            let d = s.device(p)?;
            Ok(debug::CA_OPTIONS
                .iter()
                .map(|(id, key, label)| json!({"id": id, "option": key, "label": label, "on": d.ca_debug(*id)}))
                .collect())
        }
        "reset_keychain" => ok(s.device(p)?.reset_keychain()),
        // A device back at its baseline (#2464): its apps through the service, data containers on the host.
        "reset" => {
            let d = s.device(p)?;
            let dir = crate::device_reset::default_dir("ios")?;
            crate::device_reset::run(&IosResetTarget(&d), "ios", &d.udid(), &dir, p)
        }
        "memory_warning" => ok(s.device(p)?.memory_warning()),
        "notify" => {
            let d = s.device(p)?;
            let name = need_str(p, "name")?;
            if let Some(state) = opt_u64(p, "state") {
                d.set_notification_state(name, state).map_err(err)?;
            }
            ok(d.post_notification(name))
        }
        "biometric" => {
            let d = s.device(p)?;
            let face = p.get("face").and_then(Value::as_bool).unwrap_or(true);
            match need_str(p, "action")? {
                "match" => ok(d.post_notification(debug::biometric_notification(face, true))),
                "nomatch" => ok(d.post_notification(debug::biometric_notification(face, false))),
                action @ ("enroll" | "unenroll") => {
                    d.set_notification_state(debug::BIOMETRIC_ENROLLMENT, u64::from(action == "enroll")).map_err(err)?;
                    ok(d.post_notification(debug::BIOMETRIC_ENROLLMENT))
                }
                other => Err(format!("unknown action `{other}`")),
            }
        }
        // UIKit's shake motion event (#2486): native posts its notification, stock `notifyutil -p`.
        "shake" => shake::call(s, p),
        // A typed Siri request (#2486): simee's in-device tool asks assistantd; stock has none.
        "siri" => siri::call(s, p),
        // AutoMobile's prototype agent inserted at launch (#2528): native only, stock `unsupported`.
        "prototype_launch" => {
            let d = s.device(p)?;
            let bundle = need_str(p, "bundle_id")?.to_owned();
            refuse_being_updated(&d, &bundle)?;
            let (mut env, args) = (pairs(p, "env"), strings(p, "args"));
            // An explicit stock path is refused by name, before the plan's generic refusal.
            if str_param(p, "backend") == Some("stock") {
                return Err(prototype::no_stock());
            }
            crate::backend::run(
                "prototype_launch",
                sim_core::platform::Platform::Ios,
                p,
                s,
                |_| None,
                (
                    |_: &mut Session| prototype::check(&bundle),
                    |_: &mut Session, ready| {
                        // The in-app shim as `launch` inserts it (a mic source, #2948), then the agent.
                        add_app_shim(&mut env, crate::app_shim::launch_env(Path::new(&d.data_path()), &bundle), || app_shim(&d))?;
                        prototype::launch(ready, &mut env, prototype::CONNECT_WITHIN, |env| launch_app(&d, &bundle, &args, env, true))
                    },
                ),
                (|_: &mut Session| Err::<(), _>(prototype::no_stock()), |_: &mut Session, ()| Err(prototype::no_stock())),
            )
        }
        // CtrlProxy's XCTest runner (#2458): native installs through CoreSimulator, stock `simctl install`;
        // both start it with `xcodebuild test-without-building`.
        "ctrlproxy" => ctrlproxy::call(s, p),
        "exec" => {
            sim_core::root_access::refuse_on_ios(opt_bool(p, "root")?.unwrap_or(false))?;
            let out = s.device(p)?.exec(need_str(p, "program")?, &strings(p, "args"), &pairs(p, "env")).map_err(err)?;
            Ok(json!({"pid": out.pid, "stdout": out.stdout, "stderr": out.stderr}))
        }
        "logs" => logs(s, p),
        "processes" => serde_json::to_value(processes_in(&device_tree(&s.device(p)?.info().udid)?)).map_err(err),
        "kill" => {
            // `pid`, or the running app `bundle_id` names, as help says (scripts/e2e-harness.sh found it refused).
            let tree = device_tree(&s.device(p)?.info().udid)?;
            let pid = app_pid(&tree, p)?;
            let signal = p.get("signal").and_then(Value::as_i64).unwrap_or(15);
            kill_in(&tree, i64::from(pid), signal)
        }
        "connections" => {
            let bytes = opt_bool(p, "bytes")?.unwrap_or(false);
            serde_json::to_value(connections_in(&device_tree(&s.device(p)?.info().udid)?, bytes)).map_err(err)
        }
        "traffic" => serde_json::to_value(sim_debug::net::traffic(&device_tree(&s.device(p)?.info().udid)?)?).map_err(err),
        "mem_leaks" | "mem_heap" | "mem_vmmap" | "mem_history" => mem_tool(s, method, p),
        "hang_watch" => hang_watch(s, p),
        "ui_updates" => ui_updates(s, p),
        "containers" => stock_tools::containers(s, p),
        "ls" => {
            let root = s.device(p)?.data_path();
            serde_json::to_value(sim_debug::storage::list(Path::new(&root), str_param(p, "path").unwrap_or(""))?).map_err(err)
        }
        "read" => {
            let root = s.device(p)?.data_path();
            let bytes = sim_debug::storage::read(Path::new(&root), need_str(p, "path")?)?;
            Ok(
                json!({"bytes": bytes.len(), "base64": base64::engine::general_purpose::STANDARD.encode(&bytes), "text": String::from_utf8(bytes).ok()}),
            )
        }
        "write" => {
            let root = s.device(p)?.data_path();
            let bytes = match (str_param(p, "text"), str_param(p, "base64")) {
                (Some(t), _) => t.as_bytes().to_vec(),
                (None, Some(b)) => base64::engine::general_purpose::STANDARD.decode(b).map_err(err)?,
                (None, None) => return Err("give `text` or `base64`".into()),
            };
            sim_debug::storage::write(Path::new(&root), need_str(p, "path")?, &bytes).map(|()| Value::Null)
        }
        "rm" => {
            let root = s.device(p)?.data_path();
            sim_debug::storage::remove(Path::new(&root), need_str(p, "path")?).map(|()| Value::Null)
        }
        "clear_container" => {
            let root = s.device(p)?.data_path();
            let rel = need_str(p, "path")?;
            if !rel.trim_start_matches('/').starts_with("Containers/") {
                return Err("only paths under Containers/ can be cleared".into());
            }
            for entry in sim_debug::storage::list(Path::new(&root), rel)? {
                sim_debug::storage::remove(Path::new(&root), &format!("{}/{}", rel.trim_end_matches('/'), entry.name))?;
            }
            Ok(Value::Null)
        }
        "du" => {
            let root = s.device(p)?.data_path();
            let path = sim_debug::storage::confine(Path::new(&root), str_param(p, "path").unwrap_or(""))?;
            Ok(json!({"bytes": sim_debug::storage::size(&path)}))
        }
        "defaults_read" => {
            let args = ["read".to_owned(), need_str(p, "domain")?.to_owned()];
            let (out, stderr) = run_defaults(s.set()?.as_deref(), &s.device(p)?, &args, None)?;
            if out.is_empty() { Err(stderr.trim().to_owned()) } else { Ok(Value::String(out)) }
        }
        "defaults_write" => {
            let ty = match str_param(p, "type").unwrap_or("string") {
                "string" => "-string",
                "int" => "-int",
                "float" => "-float",
                "bool" => "-bool",
                other => return Err(format!("unknown type `{other}`")),
            };
            let value =
                p.get("value").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).ok_or("missing parameter `value`")?;
            let args = ["write".to_owned(), need_str(p, "domain")?.to_owned(), need_str(p, "key")?.to_owned(), ty.to_owned(), value];
            let (_, stderr) = run_defaults(s.set()?.as_deref(), &s.device(p)?, &args, None)?;
            if stderr.trim().is_empty() || !stderr.contains("rror") { Ok(Value::Null) } else { Err(stderr.trim().to_owned()) }
        }
        "crash_reports" => serde_json::to_value(sim_debug::storage::crash_reports(&s.device(p)?.info().udid)).map_err(err),
        "info" => {
            let d = s.device(p)?;
            let info = d.info();
            // Whether simee's input arrives, or is dropped since the device switched to dtuhidd (#1177).
            let input = (info.state == DeviceState::Booted).then(|| {
                let active = d.notification_state(sim_core::dtuhidd::ACTIVE).ok().map(sim_core::dtuhidd::is_active);
                sim_core::dtuhidd::status(active)
            });
            Ok(json!({"device": info, "data_path": d.data_path(), "runtime_root": d.runtime_root().ok(), "input": input}))
        }
        "network_shape" => {
            let d = s.device(p)?;
            let udid = d.info().udid;
            let profile = crate::params::shape_profile(p, sim_netshape::read_profile(&udid))?;
            let use_proxy = p.get("proxy").and_then(Value::as_bool).unwrap_or(true);
            // inject: false | true (launchd setenv: new processes) | "boot" (reboot: every process).
            let inject_mode = match p.get("inject") {
                Some(Value::Bool(true)) => "launchd",
                Some(Value::String(m)) if m == "boot" || m == "launchd" => m.as_str(),
                Some(Value::String(m)) if m == "none" => "none",
                None | Some(Value::Bool(false)) => "none",
                Some(other) => return Err(format!("inject must be true, false, \"launchd\" or \"boot\", not {other}")),
            };
            let inject = inject_mode != "none";
            let (mut path, mut port) = (std::path::PathBuf::new(), None);
            for step in shape_steps(inject_mode, use_proxy, d.state() == DeviceState::Booted) {
                match step {
                    ShapeStep::Preflight => shaper_loads(&d, &shaper_env(&d)?)?,
                    ShapeStep::WriteProfile => path = sim_netshape::write_profile(&udid, &profile)?,
                    ShapeStep::Proxy => {
                        let started = with_proxies(|m| -> Result<u16, String> {
                            if let Some(px) = m.get(&udid) {
                                return Ok(px.port);
                            }
                            let px = sim_netshape::proxy::Proxy::start(path.clone()).map_err(err)?;
                            let port = px.port;
                            m.insert(udid.clone(), px);
                            Ok(port)
                        })?;
                        // Offline points the device at a closed port: clients then fail exactly as
                        // with no network ("could not connect to the server"), not a proxy error.
                        let target = if profile.offline { closed_port()? } else { started };
                        device_proxy(&d, &["set", "127.0.0.1", &target.to_string()])?;
                        // Shaping owns it now: turning inspection off leaves it running.
                        crate::inspect::set_owned(&udid, false);
                        port = Some(started);
                    }
                    ShapeStep::Inject if inject_mode == "boot" => boot_inject(&d)?,
                    ShapeStep::Inject => device_inject(&d, true)?,
                }
            }
            Ok(json!({"profile": profile, "proxy_port": port, "injected": inject, "inject_mode": inject_mode, "profile_path": path}))
        }
        "network_state" => {
            let udid = s.device(p)?.info().udid;
            let port = with_proxies(|m| m.get(&udid).map(|px| px.port));
            let device = s.device(p)?;
            // One service call (~1 ms); the in-device `launchctl` (hundreds of ms) only when the
            // host's service lacks it.
            let inject = sim_core::device_getenv::injected(
                || device.getenv("DYLD_INSERT_LIBRARIES").ok(),
                || {
                    let args = ["getenv".to_owned(), "DYLD_INSERT_LIBRARIES".to_owned()];
                    crate::launchctl_helper::run(&device, &args, &[], crate::launchd_env::TIMEOUT)
                        .map(|(stdout, _)| sim_core::device_getenv::shaper_inserted(&stdout))
                        .unwrap_or(false)
                },
            );
            let mut out = json!({"profile": sim_netshape::read_profile(&udid), "proxy_port": port, "injected": inject, "boot_injected": boot_injected(&s.device(p)?)});
            if let (Some(o), Value::Object(i)) = (out.as_object_mut(), inspect_state(&s.device(p)?, &udid)) {
                o.extend(i);
            }
            Ok(out)
        }
        "network_flows" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::attribute(&udid, || device_tree(&udid).ok().map(|t| connections_in(&t, false)));
            crate::inspect::flows(&udid, p, "no shaping proxy for this device; call network_shape or network_inspect")
        }
        "network_replay" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::replay(&udid, p, "no shaping proxy for this device; call network_shape or network_inspect")
        }
        "network_har" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::har(&udid, &udid, p, "no shaping proxy for this device; call network_shape or network_inspect")
        }
        "network_mock" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::mock(&udid, p, "no shaping proxy for this device; call network_inspect {on: true}")
        }
        "network_mocks" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::mocks(&udid, "no shaping proxy for this device; call network_inspect {on: true}")
        }
        "network_breakpoints" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::breakpoints(&udid, p, "no shaping proxy for this device; call network_inspect {on: true}")
        }
        "network_paused" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::paused(&udid, "no shaping proxy for this device; call network_inspect {on: true}")
        }
        "network_release" => {
            let udid = s.device(p)?.info().udid;
            crate::inspect::release(&udid, p, "no shaping proxy for this device; call network_inspect {on: true}")
        }
        "network_inspect" => {
            let d = s.device(p)?;
            if need_bool(p, "on")? { inspect_on(&d, p) } else { inspect_off(&d) }
        }
        "certs" => stock_tools::certs(s, p),
        "cert_install" => cert_install(&s.device(p)?, p),
        "cert_remove" => stock_tools::cert_remove(s, p),
        "network_clear" => {
            let d = s.device(p)?;
            let udid = d.info().udid;
            // Inspection ends with the proxy, and the device stops trusting the CA: this
            // process's, or what a record left by one that exited says.
            let inspection = if crate::inspect::state(&udid).0 || crate::inspect::read_record(&udid).is_some() {
                inspect_off(&d).map(|_| ())
            } else {
                Ok(())
            };
            sim_netshape::write_profile(&udid, &sim_netshape::Profile::default())?;
            let proxy = device_proxy(&d, &["clear"]);
            let inject = device_inject(&d, false);
            with_proxies(|m| m.remove(&udid));
            crate::inspect::set_owned(&udid, false);
            inspection.and(proxy).and(inject).map(|()| Value::Null)
        }
        "audio_state" => {
            let d = s.device(p)?;
            let settings = sim_audio::settings(Path::new(&d.data_path())).unwrap_or(Value::Null);
            let udid = d.info().udid;
            let muted = with_captures(|m| m.contains_key(&format!("mute-{udid}")));
            Ok(json!({"settings": settings, "muted": muted, "host_devices": sim_audio::host_devices().unwrap_or(Value::Null)}))
        }
        "audio_volume" => {
            let level = crate::params::volume_level(p)?;
            sim_audio::set_volume(Path::new(&s.device(p)?.data_path()), level).map(|()| Value::Null)
        }
        "audio_route" => {
            let output = match need_str(p, "scope")? {
                "output" => true,
                "input" => false,
                other => return Err(format!("scope must be input or output, not `{other}`")),
            };
            sim_audio::set_route(Path::new(&s.device(p)?.data_path()), output, need_str(p, "uid")?).map(|()| Value::Null)
        }
        "audio_capture_start" => {
            let udid = s.device(p)?.info().udid;
            let pid = launchd_sim(&udid)?;
            let path = str_param(p, "path").map(std::path::PathBuf::from);
            let mute = p.get("mute").and_then(Value::as_bool).unwrap_or(false);
            let cap = sim_audio::Capture::start(pid, path.as_deref(), mute)?;
            let id = format!("cap-{}", NEXT_CAPTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            let started = cap.started.clone();
            with_captures(|m| m.insert(id.clone(), cap));
            Ok(json!({"capture_id": id, "started": started}))
        }
        "audio_capture_stop" => {
            let id = need_str(p, "capture_id")?;
            let cap = with_captures(|m| m.remove(id)).ok_or_else(|| format!("no capture `{id}`"))?;
            cap.stop()
        }
        "audio_mute" => {
            let udid = s.device(p)?.info().udid;
            let key = format!("mute-{udid}");
            if need_bool(p, "on")? {
                if with_captures(|m| m.contains_key(&key)) {
                    return Ok(json!({"muted": true}));
                }
                let pid = launchd_sim(&udid)?;
                let cap = sim_audio::Capture::start(pid, None, true)?;
                with_captures(|m| m.insert(key, cap));
            } else if let Some(cap) = with_captures(|m| m.remove(&key)) {
                cap.stop()?;
            }
            Ok(json!({"muted": with_captures(|m| m.contains_key(&format!("mute-{udid}")))}))
        }
        "mic_source" => {
            let d = s.device(p)?;
            let (bundle, source) = crate::app_shim::mic_params(p)?;
            // Built before anything is set, so a device the shim can't be built for says so now.
            if source != sim_audio::mic::Source::Off {
                app_shim(&d)?;
            }
            crate::app_shim::set_mic(Path::new(&d.data_path()), bundle, &source)
        }
        "network_env" => {
            Ok(shaper_env(&s.device(p)?)?.into_iter().map(|(k, v)| (k, Value::String(v))).collect::<serde_json::Map<_, _>>().into())
        }
        other => Err(format!("unknown method `{other}`; call `help`")),
    }
}

/// `logs`: the device's unified log for the window `last`, as `log show --style compact` prints it.
///
/// With `stream`, the first call starts one in-device `log stream --style compact` for the
/// device's boot and later calls answer from what it has read ([`LogStreams`]), without spawning:
/// a window that reaches back before the stream started (or past what its ring still holds), a
/// `last` other than `<n>s|m|h|d`, a `predicate` the stream doesn't carry and a device whose boots
/// can't be told apart are answered by `log show`, as without `stream`. When every recent reader
/// asks for the same `predicate`, the stream carries it (`log stream --predicate`), so the device
/// filters. `stop_stream: true` stops the device's kept stream and answers `{stream_stopped:
/// true, lines}`. Windows are cut at each line's own timestamp, as `log show` cuts them. The stream
/// doesn't carry everything `log show` does (iOS 27.2): launchd_sim's lines (0 of 271 over an app
/// launch and terminate; 48 of 396 lines, 12%, in 28 s of a settled device), signpost state dumps
/// (`Sd`) and `Last log repeated` lines (with launchd_sim's, 195 of 18,476 lines, 1%, in 12 s of a
/// just-booted device); and its timestamps are often 1 ms later (within ±1 ms on 99% of lines).
fn logs(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (last, predicate, stream) = log_options(p)?;
    let re = sim_core::log_query::parse_regex(p)?;
    let routed = crate::ios_logs::routed(p, stream)?;
    let device = s.device(p)?;
    if routed.routed {
        // `since` or `backend` (#2477): one `log show`, CoreSimulator's spawn (native) or `simctl
        // spawn` (stock), the same arguments and the same result.
        let args = crate::ios_logs::show_args(last, routed.since_ms, predicate);
        return crate::backend::run(
            "logs",
            sim_core::platform::Platform::Ios,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| Ok(()),
                |_: &mut (), ()| {
                    let out = device.exec("log", &args, &[]).map_err(err)?;
                    Ok(crate::ios_logs::result(out.stdout.lines().map(str::to_owned).collect(), re.as_ref()))
                },
            ),
            (
                |_: &mut ()| simctl_found(),
                |_: &mut (), ()| {
                    let mut cmd = simctl_for(&device);
                    cmd.args(["spawn", &device.info().udid, "log"]).args(&args);
                    let out = crate::memtools::run_command(cmd, "simctl spawn log show", LOG_SHOW_STOCK_LIMIT)?;
                    if out.code != Some(0) {
                        return Err(format!("simctl spawn log show: {}", out.stderr.trim()));
                    }
                    Ok(crate::ios_logs::result(out.stdout.lines().map(str::to_owned).collect(), re.as_ref()))
                },
            ),
        );
    }
    let source = DeviceLog(&device);
    // `stop_stream: true` stops this device's kept stream (#139); the read then goes to `log show`.
    let stopped = crate::ios_logs::stops_stream(opt_bool(p, "stop_stream")?) && LOG_STREAMS.stop(&device.udid());
    let streamed = if stream && !stopped {
        let key = BootKey::of(device.state() == DeviceState::Booted, None, device.last_booted_at());
        LOG_STREAMS.window(&device.udid(), key, last, predicate, &source)
    } else {
        None
    };
    let lines = match streamed {
        Some(lines) => lines,
        None => source.show(last, predicate)?,
    };
    Ok(crate::ios_logs::answer(sim_core::log_query::matching(lines, re.as_ref()), stopped))
}

/// How long `logs`' stock `simctl spawn log show` may take: a long window of a busy log.
const LOG_SHOW_STOCK_LIMIT: Duration = Duration::from_secs(120);

/// `frame_stats` (#676): the app's frames from Core Animation's commit signposts, read through
/// one `log stream --signpost` in the device (`crate::frames::signposts`). The app is named by
/// `bundle_id` or `pid`; there is no foreground app to default to.
fn frame_stats(s: &mut Session, p: &Value) -> Result<Value, String> {
    let device = s.device(p)?;
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted", device.info().name));
    }
    let window = match p.get("window_s") {
        None | Some(Value::Null) => crate::frames::signposts::DEFAULT_WINDOW_S,
        Some(_) => crate::frames::window(p)?,
    };
    let hz = crate::frames::refresh_hz(p)?;
    let udid = device.info().udid;
    let pid = app_pid(&device_tree(&udid)?, p)?;
    let package = str_param(p, "bundle_id").map_or_else(|| format!("pid {pid}"), str::to_owned);
    let pid = u32::try_from(pid).map_err(|_| format!("pid {pid} isn't a process id"))?;
    crate::frames::signposts::frame_stats(&udid, pid, &package, window, hz, || {
        let args: Vec<String> = sim_core::hitches::LOG_ARGS.iter().map(|a| (*a).to_owned()).collect();
        let (log_pid, reader) = device.exec_stream("log", &args, &[]).map_err(err)?;
        // As the kept log streams stop theirs: a signal, only while the output is open (#139).
        let stop = move || {
            let _ = sim_coresim::procs::terminate(log_pid);
        };
        Ok(crate::frames::signposts::Stream { reader: Box::new(reader), stop: Box::new(stop) })
    })
}

/// The bytes of log lines a device's stream keeps (each line's overhead counted,
/// `sim_core::log_stream::entry_cost`): about half a minute of a device that has just booted
/// (~3,000 lines/s), an hour or more of a settled one.
const LOG_RING_BYTES: usize = 16 << 20;

/// How long a log stream nobody reads keeps running.
const LOG_IDLE: Duration = Duration::from_secs(300);

/// Each device's log stream (by UDID), owned by this (long-running) process.
static LOG_STREAMS: std::sync::LazyLock<LogStreams> =
    std::sync::LazyLock::new(|| LogStreams::new(LOG_RING_BYTES, LOG_IDLE, Arc::new(crate::ios_logs::wall_ms)));

/// Stops every device's kept log stream (the shutdown of `simee serve` and `simee mcp`).
pub(crate) fn stop_log_streams() {
    LOG_STREAMS.stop_all();
    crate::frames::signposts::stop_all();
}

/// The log of a device of this host.
struct DeviceLog<'a>(&'a Device);

impl LogSource for DeviceLog<'_> {
    fn stream(&self, predicate: Option<&str>) -> Result<LogPipe, String> {
        let mut args = vec!["stream".to_owned(), "--style".into(), "compact".into()];
        if let Some(pred) = predicate {
            args.extend(["--predicate".to_owned(), pred.to_owned()]);
        }
        let (pid, reader) = self.0.exec_stream("log", &args, &[]).map_err(err)?;
        // The device's programs are host processes; a stopped stream is only signaled while its
        // output is open (it hasn't exited), so the pid is still its own. A signal, not a spawn
        // of `kill`: nothing waits (#139).
        let stop = move || {
            let _ = sim_coresim::procs::terminate(pid);
        };
        Ok(LogPipe { reader: Box::new(reader), stop: Box::new(stop) })
    }

    fn show(&self, last: &str, predicate: Option<&str>) -> Result<Vec<String>, String> {
        let args = crate::ios_logs::show_args(last, None, predicate);
        let out = self.0.exec("log", &args, &[]).map_err(err)?;
        Ok(out.stdout.lines().map(str::to_owned).collect())
    }
}

/// A phone's `displays` for `devices` ([`sim_core::framebuffer::phone_displays`]): its main screen
/// when booted and the CarPlay screen, on once attached (the external port has a surface). `None`
/// for a device CarPlay can't attach to.
pub fn displays_of(s: &mut Session, info: &sim_core::device::DeviceInfo) -> Option<Value> {
    let plan = sim_core::carplay::device_plan(info).ok()?;
    let plan_size = (plan.width, plan.height);
    let (mut main, mut car) = (None, None);
    if info.state == DeviceState::Booted
        && let Ok(device) = s.ctx().and_then(|c| c.device(&info.udid).map_err(err))
    {
        main = device.display().and_then(|d| d.size()).ok().map(|size| (size, device.device_type().ok().map(|t| t.screen_scale)));
        car = device.external_display().and_then(|d| d.size()).ok();
    }
    serde_json::to_value(sim_core::framebuffer::phone_displays(main, car, Some(plan_size))).ok()
}

/// `reset`'s iOS side (#2464): the user's apps, uninstalled through the service; an app's
/// data cleared by stopping it and emptying its data container on the host. No settings.
struct IosResetTarget<'a>(&'a Device);

impl crate::device_reset::Target for IosResetTarget<'_> {
    /// The user's apps: those with a bundle container in the device's data (a system app's
    /// bundle is the runtime's, never uninstalled or cleared).
    fn apps(&self) -> Result<std::collections::BTreeSet<String>, String> {
        let user = crate::device_reset::ios_user_apps(Path::new(&self.0.data_path()));
        Ok(self.0.installed_apps().map_err(err)?.into_iter().filter(|a| user.contains(a)).collect())
    }

    fn namespaces(&self) -> &'static [&'static str] {
        &[]
    }

    fn list(&self, namespace: &str) -> Result<sim_core::device_baseline::Rows, String> {
        Err(format!("iOS has no `{namespace}` settings table"))
    }

    fn uninstall(&self, app: &str) -> Result<(), String> {
        self.0.uninstall(app).map_err(err)
    }

    fn clear(&self, app: &str) -> Result<(), String> {
        // Not running is not an error: the data is cleared either way.
        let _ = self.0.terminate(app);
        crate::device_reset::clear_ios_container(Path::new(&self.0.data_path()), app)
    }

    fn put(&self, namespace: &str, key: &str, _: &str) -> Result<(), String> {
        Err(format!("iOS has no `{namespace}/{key}` setting"))
    }

    fn delete(&self, namespace: &str, key: &str) -> Result<(), String> {
        Err(format!("iOS has no `{namespace}/{key}` setting"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_url_without_a_target_app_names_none_and_never_reads_or_waits() {
        // `route: auto` (or none) has no app to wait for: no app, no read, no pause (the front app
        // right after the open is the previous one, #3135), even if the clock never expires.
        let (mut reads, mut pauses) = (0, 0);
        let app = super::settle_foreground(
            None,
            &mut || {
                reads += 1;
                Some("com.example.same".to_owned())
            },
            &mut || pauses += 1,
            &mut || false,
        );
        assert_eq!((app, reads, pauses), (None, 0, 0));
        // `route: app` polls until the app is in front.
        let mut seq = vec![Some("com.apple.springboard".to_owned()), Some("dev.x".to_owned())].into_iter();
        let mut pauses = 0;
        let app = super::settle_foreground(Some("dev.x"), &mut || seq.next().flatten(), &mut || pauses += 1, &mut || false);
        assert_eq!((app.as_deref(), pauses), (Some("dev.x"), 1));
        // ...and gives up at the deadline, answering what it last saw.
        let app = super::settle_foreground(Some("dev.x"), &mut || Some("other".to_owned()), &mut || {}, &mut || true);
        assert_eq!(app.as_deref(), Some("other"));
    }

    #[test]
    fn simctl_resolution_takes_the_trimmed_path_and_keeps_the_missing_xcode_error() {
        let ok = super::simctl_resolution(Some(0), "/X.app/Contents/Developer/usr/bin/simctl\n");
        assert_eq!(ok.as_deref(), Ok("/X.app/Contents/Developer/usr/bin/simctl"));
        for (code, out) in [(Some(1), ""), (None, "/x/simctl\n"), (Some(0), "  \n")] {
            let e = super::simctl_resolution(code, out).expect_err("no simctl");
            assert!(e.contains("xcrun has no simctl") && e.contains("xcode-select -s"), "{e}");
        }
    }

    #[test]
    fn key_refuses_the_android_only_parameters_on_ios() {
        for name in ["modifiers", "long_press", "hold_ms"] {
            let e = super::refuse_android_key_params(&serde_json::json!({"usage": 4, name: 1})).expect_err(name);
            assert!(e.contains(name) && e.contains("Android only"), "{e}");
        }
        assert!(super::refuse_android_key_params(&serde_json::json!({"usage": 4, "hold_ms": null})).is_ok());
    }

    #[test]
    fn a_helper_start_failure_for_the_runtime_lasts_and_any_other_is_retried_later() {
        // #2744: a runtime the helper isn't built for stays stock; a helper slow to listen on a
        // loaded host, or a device not booted yet, is left alone for a while, then asked again.
        assert!(super::start_failure_lasts("unsupported: iOS 15.0 has no simulator SDK"));
        assert!(super::start_failure_lasts("not_built: the accessibility helper can't be built: clang"));
        assert!(!super::start_failure_lasts("extract: accessibility helper: the helper wasn't listening in 10s"));
        assert!(!super::start_failure_lasts("not_booted: iPhone 17 isn't booted; boot it first"));
        assert!(!super::retries_helper(true, std::time::Duration::from_secs(86_400)));
        assert!(!super::retries_helper(false, std::time::Duration::from_secs(10)));
        assert!(!super::retries_helper(false, super::DEFAULTS_HELPER_RETRY_AFTER - std::time::Duration::from_secs(1)));
        assert!(super::retries_helper(false, super::DEFAULTS_HELPER_RETRY_AFTER));
        // The helper's budget leaves the stock tool most of a locale call's 10 s.
        assert!(super::DEFAULTS_HELPER_WITHIN + super::DEFAULTS_STOCK_AT_LEAST <= std::time::Duration::from_secs(10));
    }

    /// `foreground`'s native path (#2627): one failed read nulls its own fields and the call
    /// answers; only both failing fails it (so `auto` can fall back to stock).
    #[test]
    fn foreground_one_failed_read_nulls_its_fields() {
        use sim_a11y::ios_ax::{Observation, Window, WindowKind};
        use sim_a11y::{A11yNode, Role};
        let app = Window {
            pid: 812,
            bundle_id: Some("com.apple.Preferences".into()),
            kind: WindowKind::Application,
            class: None,
            bounds: None,
            focused: false,
            root: A11yNode::new(Role::Other),
        };
        let o = || Observation {
            windows: vec![app.clone()],
            focus: None,
            errors: vec![],
            enabled_app_accessibility: false,
            automation: None,
            helper_ms: 0.0,
        };
        let failed = || Err::<Observation, String>("the helper didn't start".into());
        let f = super::foreground_native_answer(Ok(0), Some(0), "portrait", Ok(o())).expect("both read");
        assert_eq!(
            (f["bundle_id"].as_str(), f["pid"].as_i64(), f["locked"].as_bool()),
            (Some("com.apple.Preferences"), Some(812), Some(false))
        );
        // The apps failed: their fields are null, the lock state stands.
        let f = super::foreground_native_answer(Ok(1), Some(0), "portrait", failed()).expect("lock state read");
        assert!(f["bundle_id"].is_null() && f["pid"].is_null() && f["app_switcher"].is_null(), "{f}");
        assert_eq!(
            (f["keyguard_showing"].as_bool(), f["locked"].as_bool(), f["screen_on"].as_bool()),
            (Some(true), Some(true), Some(true))
        );
        // The lock state failed: locked and keyguard_showing are null, the front app stands.
        let f = super::foreground_native_answer(Err("notify".into()), None, "portrait", Ok(o())).expect("apps read");
        assert!(f["locked"].is_null() && f["keyguard_showing"].is_null() && f["screen_on"].is_null(), "{f}");
        assert_eq!((f["bundle_id"].as_str(), f["orientation"].as_str()), (Some("com.apple.Preferences"), Some("portrait")));
        // Both failed: the call fails, naming both.
        let e = super::foreground_native_answer(Err("notify".into()), None, "portrait", failed()).expect_err("both failed");
        assert!(e.contains("lock state: notify") && e.contains("didn't start"), "{e}");
    }

    use std::time::Duration;

    #[test]
    fn type_reports_what_a_restore_could_not_put_back() {
        use sim_core::pasteboard::Restore;
        let settle = Duration::from_millis(500);
        let whole = super::restore_report(&Restore::default(), settle);
        assert_eq!(whole["clipboard_restored"], true);
        assert!(whole.get("not_restored").is_none() && whole.get("reason").is_none());
        let mixed = super::restore_report(&Restore { lost: vec!["public.png".into()], reason: None }, settle);
        assert_eq!(mixed["not_restored"], serde_json::json!(["public.png"]));
        let failed = super::restore_report(&Restore { lost: vec![], reason: Some("simctl pbinfo: boom".into()) }, settle);
        assert_eq!(failed["not_restored"], serde_json::json!(["unknown"]));
        assert_eq!(failed["reason"], "simctl pbinfo: boom");
        assert_eq!(failed["clipboard_restored"], true);
    }

    /// The head turned in one worker is still the head when the idle worker is let go and made
    /// again in the same boot (its count of state changes starts over), and a new boot recenters.
    #[test]
    fn vision_keeps_the_head_for_a_worker_made_again_in_the_same_boot() {
        use sim_core::vision::VisionCommand;
        let screen = sim_core::geometry::Size::new(3840.0, 2160.0);
        let boot = super::vision_boot(true, Some(1000.5));
        let key = (None, "vision-same-boot".to_owned());
        let (_, turned) =
            super::vision_state(&key).in_boot(boot).plan(VisionCommand::Look { yaw: 60.0, pitch: 0.0 }, screen, false).expect("look");
        super::keep_vision(key.clone(), turned);
        // A new worker reads the same boot from when it began, not from its own counter.
        let again = super::vision_state(&key).in_boot(super::vision_boot(true, Some(1000.5)));
        assert_eq!(again.head.yaw, 60.0, "the head survives a worker made again");
        let (_, next) = again.plan(VisionCommand::Look { yaw: 10.0, pitch: 0.0 }, screen, false).expect("look");
        assert_eq!(next.head.yaw, 70.0, "turns compose onto the kept head");
        let rebooted = super::vision_state(&key).in_boot(super::vision_boot(true, Some(2000.0)));
        assert_eq!(rebooted.head.yaw, 0.0, "a new boot starts recentered");
        assert_eq!(super::vision_boot(false, Some(1000.5)), None, "not booted: no boot to keep");
    }

    /// A device that shuts down or is deleted takes its `vision` state with it, in every set, and
    /// leaves other devices' alone.
    #[test]
    fn forgetting_a_device_drops_only_its_vision_state() {
        use sim_core::vision::VisionState;
        let gone = |set: Option<&str>| (set.map(str::to_owned), "vision-forget-gone".to_owned());
        let other = (None, "vision-forget-other".to_owned());
        let mut turned = VisionState::default();
        turned.head.yaw = 30.0;
        for key in [gone(None), gone(Some("/set")), other.clone()] {
            super::keep_vision(key, turned);
        }
        super::forget_vision("vision-forget-gone");
        assert_eq!(super::vision_state(&gone(None)).head.yaw, 0.0);
        assert_eq!(super::vision_state(&gone(Some("/set"))).head.yaw, 0.0);
        assert_eq!(super::vision_state(&other).head.yaw, 30.0);
    }

    /// `carplay on` refuses an iPad before it builds or injects the shim its iOS 27 runtime would
    /// need (#1084); `off` still takes a shim out on any iOS 27 device.
    #[test]
    fn carplay_on_an_ipad_is_refused_before_the_shim() {
        use sim_core::device::{DeviceInfo, DeviceState};
        use sim_core::form_factor::FormFactor;
        use sim_core::platform::{AppleOs, Platform, SubPlatform};
        let device = |form_factor, os, runtime: &str| DeviceInfo {
            udid: "U".into(),
            name: "d".into(),
            state: DeviceState::Booted,
            runtime_id: format!("com.apple.CoreSimulator.SimRuntime.{runtime}"),
            device_type_id: String::new(),
            available: true,
            platform: Platform::Ios,
            form_factor: Some(form_factor),
            sub_platform: Some(SubPlatform::Apple(os)),
            runner: None,
            physical: false,
        };
        let ipad = device(FormFactor::Tablet, AppleOs::IpadOs, "iOS-27-2");
        let e = super::carplay_needs_shim(&ipad, true).expect_err("an iPad");
        assert!(e.contains("CarPlay attaches to an iPhone"), "{e}");
        assert_eq!(super::carplay_needs_shim(&ipad, false), Ok(true));
        let iphone = |runtime| device(FormFactor::Phone, AppleOs::Ios, runtime);
        assert_eq!(super::carplay_needs_shim(&iphone("iOS-27-2"), true), Ok(true));
        assert_eq!(super::carplay_needs_shim(&iphone("iOS-26-5"), true), Ok(false));
    }

    #[test]
    fn a_bare_rotate_turns_from_the_devices_own_orientation_not_the_cache() {
        use super::Orientation as O;
        // Turned elsewhere since simee's last turn: the read wins.
        assert_eq!(super::next_step(Some(O::LandscapeRight), Some(O::Portrait)), O::LandscapeRight.clockwise());
        // The read is unavailable: the cache, then portrait.
        assert_eq!(super::next_step(None, Some(O::LandscapeLeft)), O::LandscapeLeft.clockwise());
        assert_eq!(super::next_step(None, None), O::Portrait.clockwise());
    }

    #[test]
    fn two_rotates_of_one_device_take_turns_and_other_devices_don_t_wait() {
        let (a, b) = (super::turn_lock("duo-a"), super::turn_lock("duo-a"));
        assert!(std::sync::Arc::ptr_eq(&a, &b), "one lock per device");
        let held = a.lock().expect("lock");
        assert!(b.try_lock().is_err(), "a second bare rotate waits for the first, then turns from its result");
        assert!(super::turn_lock("duo-b").try_lock().is_ok(), "another device turns meanwhile");
        drop(held);
        assert!(b.try_lock().is_ok());
    }

    #[test]
    fn keys_go_a_gap_apart_and_twenty_characters_type_in_under_a_fifth_of_a_second() {
        let gap = Duration::from_millis(3);
        assert_eq!(super::key_delays(2, gap), [Duration::ZERO, gap, gap], "down at once, up a gap later, then a gap");
        assert_eq!(super::key_delays(0, gap), [Duration::ZERO]);
        let typed =
            |text: &str| super::key_delays(sim_core::hid::key_events(text).expect("keys").len(), super::KEY_GAP).iter().sum::<Duration>();
        assert!(typed("abcdefghijklmnopqrst") <= Duration::from_millis(200), "{:?}", typed("abcdefghijklmnopqrst"));
        // Before: 30 ms a key, 20 more with shift; the same plan at 15 ms a report would be 600 ms.
        assert!(typed("Hello, World! Ok 42?") <= Duration::from_millis(200), "{:?}", typed("Hello, World! Ok 42?"));
    }

    #[test]
    fn only_home_and_lock_hold_the_measured_default_and_only_on_an_iphone_or_ipad() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Button;
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable] {
            for b in [Button::Home, Button::Lock] {
                assert_eq!(super::button_hold(b, Some(f)), super::BUTTON_HOLD, "{b:?} on {f:?}");
            }
            for b in [Button::Side, Button::Siri, Button::ApplePay, Button::Action, Button::VolumeUp] {
                assert_eq!(super::button_hold(b, Some(f)), Duration::from_millis(80), "{b:?} on {f:?}: unmeasured, as before");
            }
        }
        for f in [Some(FormFactor::Tv), Some(FormFactor::Watch), Some(FormFactor::Vision), None] {
            assert_eq!(super::button_hold(Button::Home, f), Duration::from_millis(80), "{f:?}: unmeasured, as before");
        }
        assert!(super::TAP_HOLD <= Duration::from_millis(20) && super::BUTTON_HOLD <= Duration::from_millis(20));
    }

    /// `screen`, `tap`, `swipe`, `touch` and `stylus` take the upright screen's pixels, the
    /// screenshot's (#943): a point seen in a turned device's screenshot lands on the panel pixel
    /// that shows it, an edge on the panel edge shown there; `panel: true` keeps the framebuffer's
    /// own pixels (the desktop and the display stream).
    #[test]
    fn touches_take_the_upright_screens_pixels_as_its_screenshot_shows_them() {
        use sim_core::geometry::{Point, Size};
        use sim_core::gesture::ScreenEdge;
        use sim_core::hid::Orientation;
        use sim_core::rotation::{Rotation, ios_upright};
        let iphone = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
        let raw = (1206, 2622);
        let phone = Some(FormFactor::Phone);
        // Each orientation: the upright size, and where the screenshot's top-left area lands on the
        // panel (normalized), as the frames' turn draws it (the interface's top-left corner).
        let cases = [
            (Orientation::Portrait, (1206.0, 2622.0), (0.0, 0.0)),
            (Orientation::LandscapeRight, (2622.0, 1206.0), (0.0, 1.0)),
            (Orientation::LandscapeLeft, (2622.0, 1206.0), (1.0, 0.0)),
            (Orientation::PortraitUpsideDown, (1206.0, 2622.0), (1.0, 1.0)),
        ];
        for (o, size, corner) in cases {
            let turn = ios_upright(iphone, phone, raw, Some(o), || o);
            let screen = super::Touched { raw, ui: None, id: None, turn, scale: None };
            assert_eq!(screen.size(), Size::new(size.0, size.1), "{o:?}");
            assert_eq!(screen.on_panel(Point::new(0.0, 0.0), None).0, Point::new(corner.0, corner.1), "{o:?}");
            // The panel's own pixels, whatever the orientation.
            let panel = screen.facing(true);
            assert_eq!(panel.size(), Size::new(1206.0, 2622.0), "{o:?} panel");
            assert_eq!(
                panel.on_panel(Point::new(603.0, 1311.0), Some(ScreenEdge::Bottom)),
                (Point::new(0.5, 0.5), Some(ScreenEdge::Bottom))
            );
        }
        // Settings' search field in a landscape-right screenshot (2622x1206), near its top-left:
        // on the panel it is near the left edge, low down.
        let landscape = super::Touched { raw, ui: None, id: None, turn: Rotation::Deg90, scale: None };
        let (at, edge) = landscape.on_panel(Point::new(262.2, 120.6), Some(ScreenEdge::Bottom));
        assert!((at.x - 0.1).abs() < 1e-9 && (at.y - 0.9).abs() < 1e-9, "{at:?}");
        assert_eq!(edge, Some(ScreenEdge::Right), "the upright bottom (home) edge is the panel's right");
        // An iPhone Duo's inner screen is turned even in portrait: the upright screen is 2853x2007.
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        let inner = sim_core::duo::INNER_PX;
        let turn = ios_upright(duo, Some(FormFactor::Foldable), inner, None, || Orientation::Portrait);
        let screen = super::Touched { raw: inner, ui: None, id: Some(2), turn, scale: None };
        assert_eq!(screen.size(), Size::new(2853.0, 2007.0));
        assert_eq!(screen.on_panel(Point::new(0.0, 2007.0), Some(ScreenEdge::Bottom)), (Point::new(1.0, 1.0), Some(ScreenEdge::Right)));
    }

    #[test]
    fn a_second_built_in_screen_is_an_inner_screen_only_on_the_duo() {
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        assert_eq!(super::inner_for(duo, Some(3)), Some(3));
        assert_eq!(super::inner_for(duo, None::<u32>), None);
        assert_eq!(super::inner_for("com.apple.CoreSimulator.SimDeviceType.iPad-Pro", Some(3)), None);
        assert_eq!(super::inner_for("", Some(3)), None);
    }

    use super::*;

    /// A pasteboard holding text in memory; `garble` changes what a set stores, as a wrong locale does.
    struct Board {
        text: std::cell::RefCell<String>,
        garble: bool,
    }

    impl paste::Pasteboard for Board {
        fn get(&self) -> Result<String, String> {
            Ok(self.text.borrow().clone())
        }
        fn set(&self, text: &str) -> Result<(), String> {
            *self.text.borrow_mut() = if self.garble { text.replace('\u{e9}', "\u{c3}\u{a9}") } else { text.to_owned() };
            Ok(())
        }
        fn lost(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn the_clipboard_round_trips_unicode_and_a_garbled_set_is_an_error() {
        let board = Board { text: Default::default(), garble: false };
        let text = "\u{e9}t\u{e9} \u{65e5}\u{672c}\u{8a9e} \u{1f44b}\u{1f3fd}\ntwo  spaces";
        assert_eq!(clipboard_set(&board, text), Ok(Value::Null));
        assert_eq!(clipboard_get(&board), Ok(json!({ "text": text })));
        let garbled = Board { text: Default::default(), garble: true };
        assert!(clipboard_set(&garbled, "\u{e9}t\u{e9}").expect_err("garbled").contains("after setting it to"));
    }

    /// A fake simulator service: it records the device set each connection asks for and refuses
    /// it, so every method stops at its first connection and nothing reaches the real service.
    fn fake_service() -> (Opener, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        let open: Opener = Arc::new(move |set: Option<&str>| {
            record.lock().expect("seen").push(set.map(str::to_owned));
            Err("the fake simulator service refuses every connection".to_owned())
        });
        (open, seen)
    }

    /// Every iOS method on a session whose service is [`fake_service`]: the sets each one opened.
    fn opened_by_every_method(p: &Value, env: Option<&str>) -> Vec<(&'static str, Vec<Option<String>>, String)> {
        let mut opened = Vec::new();
        for (method, ..) in crate::METHODS {
            if !crate::platforms(method).contains(&sim_core::platform::Platform::Ios) {
                continue;
            }
            let (open, seen) = fake_service();
            let mut s = crate::methods::Session {
                ios: Session::with_opener(open),
                fake_env_set: Some(env.map(str::to_owned)),
                ..Default::default()
            };
            let mut p = p.clone();
            // Where a name means something else to one method.
            match *method {
                "stylus" => p["button"] = json!(false),
                // iOS `type` takes `mode` auto only (#2435); the shared `mode` is another method's.
                "type" => p["mode"] = json!("auto"),
                "pointer" => {
                    p["action"] = json!("move");
                    p["button"] = json!("primary");
                    p.as_object_mut().map(|o| (o.remove("to_x"), o.remove("to_y")));
                }
                "contrast_check" => p["appearance"] = json!("both"),
                "watch_gesture" => p["gesture"] = json!("double-tap"),
                "privacy" => p["action"] = json!("grant"),
                "vision" => p["action"] = json!("recenter"),
                // A link joins two devices; `links`' state is a link state's name.
                "link" => p["devices"] = json!(["409409A0-0000-4000-8000-000000000409", "409409A0-0000-4000-8000-000000000410"]),
                "links" => p["state"] = json!("active"),
                // An app's lifecycle (#2442): a state's name and a crash signal's.
                "wait_for_app_state" => p["state"] = json!("running"),
                "crash_app" => p["signal"] = json!("SIGABRT"),
                // A bundle's manifest says whose it is; with none to read, `platform` does.
                "import" => p["platform"] = json!("ios"),
                // The host's tools: a platform they refuse stops them before they scan this host.
                "tooling_inventory" | "tooling_check" | "tooling_stage" | "tooling_apply" | "tooling_cleanup" | "tooling_setup_plan"
                | "tooling_setup" | "tooling_xcode" | "tooling_pin" | "storage" | "reclaim" | "storage_mark" => {
                    p["platform"] = json!("none");
                }
                _ => {}
            }
            let result = crate::methods::call(&mut s, method, &p);
            let seen = seen.lock().expect("seen").clone();
            opened.push((*method, seen, result.err().unwrap_or_default()));
        }
        opened
    }

    // Which methods connect to the service: lists every host checks (`ios_service.rs`, #1612).
    use crate::ios_service::{NO_SERVICE, WHEN_SIMULATORS_RUN};

    /// The parameters every method needs to get as far as its device: a UDID nothing has, so even a
    /// method that reached the real service would find no device.
    fn every_param(set: Option<&str>) -> Value {
        const UDID: &str = "409409A0-0000-4000-8000-000000000409";
        let strings: &[(&str, &str)] = &[
            ("device", UDID),
            ("name", "simee-409"),
            ("device_type", "iPhone 17"),
            ("runtime", "iOS-27-2"),
            ("url", "https://example.com"),
            ("phrase", "what time is it"),
            ("path", "/nonexistent/simee-409"),
            ("bundle_id", "dev.simee.none"),
            ("text", "a"),
            ("key", "a"),
            ("button", "home"),
            ("whip_url", "http://127.0.0.1:9/whip"),
            ("store", "dev.simee.none"),
            ("program", "/usr/bin/true"),
            ("service", "photos"),
            ("orientation", "portrait"),
            ("direction", "up"),
            ("appearance", "light"),
            ("mode", "light"),
            ("language", "en"),
            ("domain", "dev.simee.none"),
            ("gesture", "swipe"),
            ("phase", "down"),
            ("action", "click"),
            ("facing", "back"),
            ("source", "test"),
            ("preset", "wifi"),
            ("inject", "launch"),
            ("capture_id", "c"),
            ("uid", "u"),
            ("admission", "ignore"),
            ("property", "p"),
            ("pattern", "p"),
            ("predicate", "1"),
            ("last", "1s"),
            ("command", "true"),
            ("type", "string"),
            ("scope", "output"),
            ("address", "0x1"),
            ("size", "large"),
            ("label", "mark"),
        ];
        let numbers: &[(&str, i64)] = &[
            ("x", 1),
            ("x1", 1),
            ("y1", 1),
            ("x2", 2),
            ("y2", 2),
            ("usage", 4),
            ("y", 1),
            ("to_x", 2),
            ("to_y", 2),
            ("level", 1),
            ("latitude", 1),
            ("longitude", 1),
            ("timeout_s", 1),
            ("wait_ms", 0),
            ("pid", 1),
            ("signal", 0),
            ("category", 1),
            ("option", 1),
            ("duration_ms", 1),
            ("ticks", 1),
            ("delta", 1),
            ("latency_ms", 0),
            ("value", 1),
            ("state", 1),
            ("scale", 1),
            ("angle", 0),
            ("dx", 0),
            ("dy", 1),
        ];
        let flags: &[(&str, bool)] = &[("on", true), ("settle", false), ("granted", true), ("suppressed", true), ("folded", true)];
        let mut p = serde_json::Map::new();
        p.extend(strings.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
        p.extend(numbers.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
        p.extend(flags.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
        p.insert("devices".into(), json!([UDID]));
        p.insert("region".into(), json!({"x": 0, "y": 0, "width": 1, "height": 1}));
        for empty in ["payload", "env"] {
            p.insert(empty.into(), json!({}));
        }
        for empty in ["ops", "commands", "args"] {
            p.insert(empty.into(), json!([]));
        }
        let mut p = Value::Object(p);
        if let Some(set) = set {
            p["set"] = json!(set);
        }
        p
    }

    /// #409: every iOS method connects on the device set the call names (`set`, over the
    /// environment's), never on the default set, whatever thread it connects on (the session's,
    /// a device's input worker, a boot thread).
    #[test]
    fn every_ios_method_connects_on_the_set_the_call_names() {
        // A writable place: `create` makes the set's directory, and a path under a read-only root
        // (CI's macOS runner) fails that before any connection.
        // Resolved up front: set names are resolved (`/tmp` is `/private/tmp` on macOS) once the
        // directory exists, so the expected name must already be the resolved one.
        let scratch = sim_core::scratch::Scratch::new("simee-409");
        let root = std::fs::canonicalize(&scratch).expect("the scratch directory");
        let set_path = root.join("set");
        let set = set_path.to_str().expect("utf-8").to_owned();
        let set = set.as_str();
        let mut quiet = Vec::new();
        for env in [None, Some("/nonexistent/simee-409/env-set")] {
            for (method, seen, why) in opened_by_every_method(&every_param(Some(set)), env) {
                assert!(seen.iter().all(|s| s.as_deref() == Some(set)), "`{method}` (environment {env:?}) connected on {seen:?}");
                if seen.is_empty() && env.is_none() && !WHEN_SIMULATORS_RUN.contains(&method) {
                    quiet.push((method, why));
                }
            }
        }
        let names: Vec<&str> = quiet.iter().map(|(m, _)| *m).collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            names, NO_SERVICE,
            "these methods connected to no service; is one missing its device set? (Else add it to `ios_service.rs`' NO_SERVICE, in METHODS' order.) {quiet:#?}"
        );
    }

    /// #409: with no `set`, a method connects on the environment's set, and with neither on the
    /// default set, exactly as before device sets.
    #[test]
    fn without_a_set_param_methods_connect_on_the_environment_set_else_the_default() {
        const ENV: &str = "/nonexistent/simee-409/env-set";
        for (method, seen, _) in opened_by_every_method(&every_param(None), Some(ENV)) {
            assert!(seen.iter().all(|s| s.as_deref() == Some(ENV)), "`{method}` connected on {seen:?}, not the environment's set");
        }
        for (method, seen, _) in opened_by_every_method(&every_param(None), None) {
            assert!(seen.iter().all(Option::is_none), "`{method}` connected on {seen:?}, not the default set");
            if !WHEN_SIMULATORS_RUN.contains(&method) {
                assert_eq!(seen.is_empty(), NO_SERVICE.contains(&method), "`{method}` connected {seen:?}");
            }
        }
        // An empty `set` is the default set, whatever the environment says.
        for (method, seen, _) in opened_by_every_method(&every_param(Some("")), Some(ENV)) {
            assert!(seen.iter().all(Option::is_none), "`{method}` connected on {seen:?}, not the default set");
        }
    }

    /// The mutating and read iOS methods `backend::DECLARED` lists, driven through the dispatcher on a
    /// fake service (no device, no host service): each reaches its iOS handler, which opens the device
    /// set the call named, and a refusal comes back as that method's error, not another path's. A
    /// `backend` the method can't take is refused before the service is opened.
    #[test]
    fn declared_ios_methods_dispatch_to_their_handlers_on_a_fake_service() {
        const UDID: &str = "409409A0-0000-4000-8000-000000000409";
        // Absolute and already resolved: the call names a set by its real path (`/tmp` is `/private/tmp`).
        const SET: &str = "/private/tmp/simee-2544-set";
        let dispatch = |method: &str, extra: Value| {
            let (open, seen) = fake_service();
            let mut s = crate::methods::Session { ios: Session::with_opener(open), fake_env_set: Some(None), ..Default::default() };
            let mut p = json!({"set": SET, "device": UDID, "bundle_id": "com.example.app", "platform": "ios"});
            p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            let result = crate::methods::call(&mut s, method, &p);
            let seen = seen.lock().expect("seen").clone();
            (result, seen)
        };
        let ios: Vec<&str> = crate::backend::DECLARED
            .iter()
            .filter(|(m, platform, _, _)| *platform == sim_core::platform::Platform::Ios && crate::backend::mutating(m))
            .map(|(m, ..)| *m)
            .collect();
        for method in ["wake_and_unlock", "foreground", "app_info"] {
            assert!(ios.contains(&method) || !crate::backend::mutating(method), "{method} is declared on iOS");
            let (result, seen) = dispatch(method, json!({}));
            let err = result.expect_err(method);
            assert!(!seen.is_empty() && seen.iter().all(|s| s.as_deref() == Some(SET)), "{method} opened {seen:?}, not the set asked for");
            assert!(err.contains("the fake simulator service refuses"), "{method}: {err}");
        }
        // Native only: a `stock` request is refused by the plan, naming the method and platform, and nothing connects.
        let (result, seen) = dispatch("wake_and_unlock", json!({"backend": "stock"}));
        let err = result.expect_err("no stock path");
        assert!(err.contains("wake_and_unlock on ios"), "{err}");
        assert!(seen.is_empty(), "opened {seen:?}");
        // A value that isn't a backend is refused before any handler runs.
        for method in ["wake_and_unlock", "foreground", "app_info"] {
            let (result, seen) = dispatch(method, json!({"backend": "adb"}));
            assert!(result.expect_err(method).contains("auto|native|stock"), "{method}");
            assert!(seen.is_empty(), "{method} opened {seen:?}");
        }
        // Stock reads a device through the same service: its refusal is the stock path's error.
        let (result, seen) = dispatch("foreground", json!({"backend": "stock"}));
        assert!(result.is_err());
        assert!(seen.iter().all(|s| s.as_deref() == Some(SET)), "{seen:?}");
    }

    /// A set the call can't use (a relative path) fails the methods that connect, with the reason,
    /// and connects nowhere.
    #[test]
    fn a_relative_set_fails_and_connects_nowhere() {
        let (open, seen) = fake_service();
        let mut s = crate::methods::Session { ios: Session::with_opener(open), fake_env_set: Some(None), ..Default::default() };
        let err = crate::methods::call(&mut s, "devices", &json!({"set": "sets/a", "platform": "ios"})).expect_err("relative");
        assert!(err.contains("absolute"), "{err}");
        let err = crate::methods::call(
            &mut s,
            "tap",
            &json!({"set": "sets/a", "device": "409409A0-0000-4000-8000-000000000409", "x": 1, "y": 1}),
        )
        .expect_err("relative");
        assert!(err.contains("absolute"), "{err}");
        assert!(seen.lock().expect("seen").is_empty());
    }

    /// The default set is the one the service has always used: `Context::open(None)` is
    /// `Context::new()`'s set, `~/Library/Developer/CoreSimulator/Devices`, and a set's path is
    /// the one asked for. Opening a set starts nothing (it reads or makes the set's plist).
    #[test]
    fn the_default_set_is_unchanged_and_a_custom_set_is_the_path_asked_for() {
        let Ok(default) = Context::new() else {
            eprintln!("skipped: no simulator service on this host");
            return;
        };
        // CoreSimulator takes the account's home from the user database, not `$HOME`, which CI on a
        // self-hosted runner points at a per-job directory: compare the set's place under a home.
        assert!(
            default.set_path().starts_with("/Users/") && default.set_path().ends_with("/Library/Developer/CoreSimulator/Devices"),
            "{}",
            default.set_path()
        );
        assert_eq!(Context::open(None).expect("default set").set_path(), default.set_path());
        let dir = sim_core::scratch::Scratch::new("simee-409-set");
        std::fs::create_dir_all(&dir).expect("the set's directory (`create` makes it)");
        let custom = Context::open(Some(dir.to_str().expect("utf-8"))).expect("custom set");
        // The service names the set by its resolved path (`/var` is `/private/var` on macOS).
        assert_eq!(std::path::PathBuf::from(custom.set_path()), dir.canonicalize().expect("the set's directory, made"));
        assert!(custom.devices().expect("devices").is_empty(), "a new set has no devices");
        drop(custom);
    }

    /// #409: only `create` makes a device set's directory. Any other method (`devices`, read-only,
    /// among them) refuses a set that doesn't exist, so a mistyped path fails instead of listing
    /// nothing and leaving a directory behind.
    #[test]
    fn only_create_makes_a_device_set() {
        let scratch = sim_core::scratch::Scratch::short("simee-409-missing");
        let root = scratch.join("root");
        let dir = root.join("set");
        let set = dir.display().to_string();
        let err = Context::open(Some(&set)).err().expect("a missing set is refused").to_string();
        assert!(err.contains(&set) && err.contains("doesn't exist") && err.contains("create"), "{err}");
        assert!(!root.exists(), "nothing made");
        let (open, seen) = fake_service();
        // `create` is admitted first: on the host's own memory and load it would be refused under
        // pressure before it made the directory, so the verdict is a fixed one.
        let mut s = crate::methods::Session {
            ios: Session::with_opener(open),
            fake_env_set: Some(None),
            fake_host: Some(crate::methods::tests::fake_host(64, None)),
            ..Default::default()
        };
        let p = json!({"name": "farm-1", "device_type": "iPhone 17", "runtime": "iOS-27-2", "platform": "ios", "set": set});
        crate::methods::call(&mut s, "create", &p).expect_err("the fake service refuses");
        assert!(dir.is_dir(), "create made the set");
        let real = dir.canonicalize().expect("real").display().to_string();
        assert_eq!(*seen.lock().expect("seen"), [Some(real)]);
    }

    /// #409: what a session keeps per device set is bounded: the sets used last stay, the one used
    /// longest ago goes first and is made again when asked for; a failed make keeps nothing.
    #[test]
    fn per_set_keeps_the_sets_used_last() {
        let mut kept = PerSet::default();
        let made = std::cell::Cell::new(0);
        let get = |kept: &mut PerSet<usize>, n: usize| {
            let set = Some(format!("/s/{n}"));
            *kept.get_or_try(&set, || Ok(made.replace(made.get() + 1))).expect("made")
        };
        for n in 0..MAX_SETS {
            get(&mut kept, n);
        }
        // `/s/0` used again: `/s/1` is now the one used longest ago.
        assert_eq!(get(&mut kept, 0), 0, "kept, not made again");
        get(&mut kept, MAX_SETS);
        assert_eq!(kept.len(), MAX_SETS);
        assert_eq!(get(&mut kept, 0), 0, "still kept");
        assert_eq!(get(&mut kept, 1), MAX_SETS + 1, "let go of, so made again");
        assert!(kept.get_or_try(&None, || Err("refused".into())).is_err());
        assert_eq!(kept.len(), MAX_SETS);
    }

    #[test]
    fn park_and_unpark_options_have_their_defaults() {
        assert_eq!(park_options(&json!({})), Ok(false));
        assert_eq!(unpark_options(&json!({})), Ok((true, Duration::from_secs(30))));
        assert!(unpark_options(&json!({"ready_timeout_s": -1})).is_err());
    }

    /// A session connects on the set of the call in hand, not the one of the call before.
    #[test]
    fn a_session_connects_on_each_calls_set() {
        let (open, seen) = fake_service();
        let mut s = Session::with_opener(open);
        s.use_set(Ok(Some("/a".into())));
        assert!(s.ctx().is_err());
        s.use_set(Ok(None));
        assert!(s.ctx().is_err());
        assert_eq!(*seen.lock().expect("seen"), [Some("/a".to_owned()), None]);
    }

    /// `rename` on a real simulator, in a temporary device set of its own (never the default
    /// set, so no existing device is touched): renames, lists the new name, refuses a duplicate,
    /// a reserved word and another device's UDID, then deletes the set.
    /// `SIMEE_E2E_CREATE=1 cargo test -p simee-api rename_in_a_temporary_set -- --ignored --nocapture`.
    #[test]
    #[ignore = "creates and renames simulators in a temporary device set (SIMEE_E2E_CREATE=1)"]
    fn rename_in_a_temporary_set() {
        if std::env::var_os("SIMEE_E2E_CREATE").is_none() {
            return;
        }
        let set = sim_core::scratch::Scratch::new("simee-608-set");
        /// Removes the set's directory however the test ends (its devices go with it).
        struct Spare(std::path::PathBuf);
        impl Drop for Spare {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _spare = Spare(set.to_path_buf());
        let set_path = set.display().to_string();
        // `delete` forgets the device's saved state: this process's, never the user's (#3107).
        crate::isolate_for_tests();
        let mut s = crate::methods::Session::default();
        let ctx = s.ios.ctx().expect("service");
        let ty = ctx.device_types().expect("types").into_iter().find(|t| t.product_family == "iPhone").expect("an iPhone type");
        // One that runs the type: the last-listed iOS runtime can be a device-specific one (#2893).
        let runtimes = ctx.runtimes().expect("runtimes");
        let runtime = sim_core::device::default_runtime(&runtimes, ty.form_factor, Some(&ty.identifier)).expect("an iOS runtime").clone();
        let make = |s: &mut crate::methods::Session, name: &str| {
            let p = json!({"name": name, "device_type": ty.identifier, "runtime": runtime.identifier, "platform": "ios", "set": set_path});
            crate::methods::call(s, "create", &p).expect("create")["udid"].as_str().expect("udid").to_owned()
        };
        let (a, b) = (make(&mut s, "rename-a"), make(&mut s, "rename-b"));
        let rename = |s: &mut crate::methods::Session, udid: &str, name: &str| {
            crate::methods::call(s, "rename", &json!({"device": udid, "name": name, "platform": "ios", "set": set_path}))
        };
        let listed = |s: &mut crate::methods::Session| -> Vec<(String, String)> {
            let all = crate::methods::call(s, "devices", &json!({"platform": "ios", "set": set_path})).expect("devices");
            all.as_array()
                .expect("list")
                .iter()
                .map(|d| (d["udid"].as_str().expect("udid").to_owned(), d["name"].as_str().expect("name").to_owned()))
                .collect()
        };
        let r = rename(&mut s, &a, "  Renamed A ").expect("rename");
        assert_eq!((&r["device"], &r["name"], &r["previous"]), (&json!(a), &json!("Renamed A"), &json!("rename-a")), "{r}");
        let now = listed(&mut s);
        assert!(now.contains(&(a.clone(), "Renamed A".into())) && now.contains(&(b.clone(), "rename-b".into())), "{now:?}");
        // The duplicate (ignoring case), the reserved word, another device's UDID: each refused, with the reason.
        for (bad, why) in [("RENAMED a", "already named"), ("booted", "reserved"), (b.as_str(), "UDID"), ("a\u{200b}b", "invisible")] {
            let e = rename(&mut s, &b, bad).expect_err(bad);
            assert!(e.contains(why), "{bad:?} should fail with `{why}`: {e}");
        }
        assert_eq!(listed(&mut s).into_iter().find(|(u, _)| *u == b).map(|(_, n)| n), Some("rename-b".into()), "refusals change nothing");
        // Its own name in another case is its own business.
        assert_eq!(rename(&mut s, &a, "renamed a").expect("own name")["name"], "renamed a");
        for udid in [&a, &b] {
            crate::methods::call(&mut s, "delete", &json!({"device": udid, "platform": "ios", "set": set_path})).expect("delete");
        }
        assert!(listed(&mut s).is_empty(), "the set is empty again");
    }

    /// A session that stays open (as `simee serve`'s does) finds a device by UDID and name, then
    /// misses it under its old name once another process renames it and under its UDID once that
    /// deletes it: the lookup reads the service's live device set, never a copy of its own.
    /// `SIMEE_E2E_CREATE=1 cargo test -p simee-api renamed_or_deleted -- --ignored --nocapture`.
    #[test]
    #[ignore = "creates, renames and deletes a simulator (SIMEE_E2E_CREATE=1)"]
    fn a_renamed_or_deleted_device_misses_the_session_lookup() {
        if std::env::var_os("SIMEE_E2E_CREATE").is_none() {
            return;
        }
        /// Deletes the test's simulator however the test ends.
        struct Spare(String);
        impl Drop for Spare {
            fn drop(&mut self) {
                let _ = std::process::Command::new("xcrun").args(["simctl", "delete", &self.0]).output();
            }
        }
        let simctl = |args: &[&str]| {
            let out = std::process::Command::new("xcrun").arg("simctl").args(args).output().expect("simctl");
            assert!(out.status.success(), "simctl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        /// How long `ok` held after the change, polling: the service tells this process about
        /// another's change asynchronously.
        fn settles(mut ok: impl FnMut() -> bool) -> Duration {
            let start = std::time::Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(10), "still stale after 10 s");
                std::thread::sleep(Duration::from_millis(5));
            }
            start.elapsed()
        }
        let mut s = Session::default();
        let ctx = s.ctx().expect("service");
        let ty = ctx.device_types().expect("types").into_iter().find(|t| t.product_family == "iPhone").expect("an iPhone type");
        // One that runs the type: the last-listed iOS runtime can be a device-specific one (#2893).
        let runtimes = ctx.runtimes().expect("runtimes");
        let runtime = sim_core::device::default_runtime(&runtimes, ty.form_factor, Some(&ty.identifier)).expect("an iOS runtime").clone();
        let (name, renamed) = (format!("simee-lookup-{}", std::process::id()), format!("simee-lookup-{}-renamed", std::process::id()));
        let udid = ctx.create(&name, &ty.identifier, &runtime.identifier).expect("create").udid();
        let _spare = Spare(udid.clone());
        let lookup = |s: &mut Session, q: &str| s.device(&json!({"device": q})).map(|d| d.info());
        let as_named = |s: &mut Session, q: &str| lookup(s, q).map(|i| (i.udid, i.name));
        assert_eq!(as_named(&mut s, &udid), Ok((udid.clone(), name.clone())));
        assert_eq!(as_named(&mut s, &udid.to_ascii_lowercase()), Ok((udid.clone(), name.clone())), "any case");
        assert_eq!(as_named(&mut s, &name), Ok((udid.clone(), name.clone())));

        simctl(&["rename", &udid, &renamed]);
        let took = settles(|| lookup(&mut s, &name).is_err());
        assert_eq!(lookup(&mut s, &name).map(|i| i.udid), Err(format!("no device matches `{name}`")));
        assert_eq!(as_named(&mut s, &renamed), Ok((udid.clone(), renamed.clone())));
        assert_eq!(as_named(&mut s, &udid), Ok((udid.clone(), renamed.clone())), "by UDID, the new name");
        eprintln!("rename seen after {took:?}");

        simctl(&["delete", &udid]);
        let took = settles(|| lookup(&mut s, &udid).is_err());
        assert_eq!(lookup(&mut s, &udid).map(|i| i.udid), Err(format!("no device matches `{udid}`")));
        assert!(lookup(&mut s, &renamed).is_err());
        eprintln!("delete seen after {took:?}");
    }

    /// `processes`, `connections`, `kill`, `network_state`'s `boot_injected` check and the audio
    /// settings spawn nothing on the host. Measured in a process of its own (every child any test
    /// thread reaps counts), by the summed lifetime of the children it waited for.
    #[test]
    fn device_introspection_spawns_nothing() {
        let out = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["ios::tests::device_introspection_spawns_nothing_here", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env("SIMEE_SPAWN_CHECK", "1")
            .output()
            .expect("run the check");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    #[ignore = "run by device_introspection_spawns_nothing in a process of its own"]
    fn device_introspection_spawns_nothing_here() {
        if std::env::var_os("SIMEE_SPAWN_CHECK").is_none() {
            return;
        }
        let me = std::process::id() as i32;
        let reaped = || sim_coresim::procs::usage(me).expect("own usage").reaped_children_ns;
        let before = reaped();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let port = listener.local_addr().expect("addr").port();
        // This process as a device's tree: it is its root and has no children.
        let tree = sim_coresim::procs::tree(me);
        assert_eq!(tree, vec![me]);

        let rows = processes_in(&tree);
        assert_eq!(rows.len(), 1);
        let exe = std::env::current_exe().expect("exe").canonicalize().expect("canonical");
        assert_eq!((rows[0].pid, rows[0].ppid, Path::new(&rows[0].path)), (me, std::os::unix::process::parent_id() as i32, exe.as_path()));
        assert!(rows[0].rss_kb > 0);
        let conns = connections_in(&tree, false);
        assert!(
            conns.iter().any(|c| c.pid == me && c.protocol == "TCP" && c.local == format!("127.0.0.1:{port}") && c.state == "LISTEN"),
            "{conns:?}"
        );
        assert_eq!(kill_in(&tree, i64::from(me), 0), Ok(Value::Null));
        assert_eq!(kill_in(&tree, 1, 0), Err("pid 1 is not a process of this device".into()));
        assert_eq!(kill_in(&tree, 1 << 40, 0), Err(format!("pid {} is not a process of this device", 1i64 << 40)));
        assert!(kill_in(&tree, i64::from(me), 1 << 40).expect_err("bad signal").starts_with(&format!("kill {me} failed")));
        assert!(!springboard_inserts(&tree, "/x/netshape.dylib"));
        assert!(device_tree("00000000-0000-0000-0000-000000000000").expect_err("no device").contains("is the device booted?"));
        let data = std::env::temp_dir().join(format!("simee-spawn-check-{me}"));
        let settings = sim_audio::settings_path(&data);
        std::fs::create_dir_all(settings.parent().expect("parent")).expect("dir");
        std::fs::write(&settings, "<plist version=\"1.0\"><dict><key>sim_volume</key><integer>60</integer></dict></plist>").expect("write");
        sim_audio::set_volume(&data, 30).expect("volume");
        assert_eq!(sim_audio::settings(&data).expect("read")["sim_volume"], 30);
        std::fs::remove_dir_all(&data).ok();

        assert_eq!(reaped(), before, "a child was spawned and waited for");
        assert!(sim_coresim::procs::children(me).is_empty(), "a child is still running");
        // The check sees a spawn: one short child moves it.
        std::process::Command::new("/usr/bin/true").status().expect("true");
        assert!(reaped() > before);
    }

    /// The kernel's own records, for executable paths of every length mod 8 and an empty argv[0]:
    /// the padding after the path is skipped exactly, so "" stays argv[0] and FOO stays in the
    /// environment.
    #[test]
    fn procargs_of_live_processes_keep_an_empty_argv0() {
        use std::os::unix::process::CommandExt;
        let dir = sim_core::scratch::Scratch::new("simee-procargs");
        std::fs::create_dir_all(&dir).expect("dir");
        for n in 1..=8 {
            let link = dir.join("s".repeat(n));
            std::os::unix::fs::symlink("/bin/sleep", &link).expect("symlink");
            let mut child = std::process::Command::new(&link).arg0("").arg("30").env_clear().env("FOO", "bar").spawn().expect("spawn");
            let pid = child.id() as i32;
            // Read once exec has replaced the forked image (its path is the link's).
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let args = loop {
                let a = sim_coresim::procs::procargs(pid).and_then(|b| sim_debug::process::ProcArgs::parse(&b));
                if a.as_ref().is_some_and(|a| a.exec_path == link.to_str().expect("utf-8")) || std::time::Instant::now() > deadline {
                    break a.expect("procargs");
                }
                sleep(Duration::from_millis(5));
            };
            child.kill().ok();
            child.wait().ok();
            assert_eq!(args.exec_path, link.to_str().expect("utf-8"));
            assert_eq!(args.argv, vec![String::new(), "30".into()], "path of {} bytes", args.exec_path.len());
            assert_eq!(args.var("FOO"), Some("bar"), "{args:?}");
        }
    }

    #[test]
    fn the_tracer_is_inserted_after_what_a_launch_already_inserts() {
        let lib = Path::new("/cache/uitrace-00.dylib");
        let mut env = vec![("A".to_owned(), "b".to_owned())];
        insert_library(&mut env, lib).expect("insert");
        assert_eq!(env[1], ("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/uitrace-00.dylib".to_owned()));
        // With the shaper (`shaped`), both are inserted, the shaper first.
        let mut env = vec![("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib".to_owned())];
        insert_library(&mut env, lib).expect("insert");
        assert_eq!(env, [("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib:/cache/uitrace-00.dylib".to_owned())]);
        let mut env = vec![("DYLD_INSERT_LIBRARIES".to_owned(), String::new())];
        insert_library(&mut env, lib).expect("insert");
        assert_eq!(env[0].1, "/cache/uitrace-00.dylib");
        // dyld would split a path with a colon into two.
        assert!(insert_library(&mut env, Path::new("/a:b/x.dylib")).expect_err("colon").contains("dyld splits"));
    }

    /// A relaunch keeps the app's arguments and its inserted libraries (the shaper), drops an older
    /// tracer and the rest of its environment, and inserts the tracer last.
    #[test]
    fn a_relaunch_keeps_the_arguments_and_the_shaper() {
        let running = sim_debug::process::ProcArgs {
            exec_path: "/data/App.app/App".into(),
            argv: vec!["/data/App.app/App".into(), "-autodrive".into(), "1".into()],
            env: vec![
                "TMPDIR=/data/tmp/".into(),
                "DYLD_INSERT_LIBRARIES=/cache/netshape.dylib:/cache/uitrace-0f.dylib".into(),
                "SIMEE_NETSHAPE=/state/netshape/UDID.json".into(),
                "HOME=/data".into(),
            ],
        };
        let (args, env) = relaunch_launch(&running, Path::new("/cache/uitrace-00.dylib")).expect("launch");
        assert_eq!(args, ["-autodrive", "1"]);
        assert_eq!(
            env,
            [
                ("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib:/cache/uitrace-00.dylib".to_owned()),
                ("SIMEE_NETSHAPE".to_owned(), "/state/netshape/UDID.json".to_owned()),
            ]
        );
        let (args, env) = relaunch_launch(&sim_debug::process::ProcArgs::default(), Path::new("/cache/uitrace-00.dylib")).expect("launch");
        assert!(args.is_empty());
        assert_eq!(env, [("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/uitrace-00.dylib".to_owned())]);
    }

    /// A relaunch of an app launched with a mic source carries the shim's variables, as `launch` set them.
    #[test]
    fn a_relaunch_keeps_the_shim_settings() {
        let running = sim_debug::process::ProcArgs {
            exec_path: "/data/App.app/App".into(),
            argv: vec!["/data/App.app/App".into()],
            env: vec![
                "DYLD_INSERT_LIBRARIES=/cache/app_shim-1.dylib".into(),
                "SIMEE_APP_SHIM_MIC_DIR=/data/mic".into(),
                "SIMEE_APP_SHIM_BUNDLE=com.example.a".into(),
            ],
        };
        let (_, env) = relaunch_launch(&running, Path::new("/cache/uitrace-00.dylib")).expect("launch");
        assert!(env.contains(&("SIMEE_APP_SHIM_MIC_DIR".to_owned(), "/data/mic".to_owned())));
        assert!(env.contains(&("SIMEE_APP_SHIM_BUNDLE".to_owned(), "com.example.a".to_owned())));
    }

    /// `ui_updates` against a booted device: launches `SIMEE_UI_UPDATES_APP` (a SwiftUI app
    /// installed on `SIMEE_UI_UPDATES_UDID`, in the device set `SIMEE_UI_UPDATES_SET` when given)
    /// with the tracer, measures `SIMEE_UI_UPDATES_SECONDS` (2), and prints the result.
    /// `SIMEE_UI_UPDATES_ARGS` are the app's arguments, `SIMEE_UI_UPDATES_SOURCE` the source.
    /// `SIMEE_UI_UPDATES_EXPECT=View:n,…` checks counts (the research note's sample app with
    /// `-autodrive 1` evaluates `CounterLabel` 4 times a second).
    #[test]
    #[ignore = "measures a SwiftUI app on a booted device (SIMEE_UI_UPDATES_UDID, SIMEE_UI_UPDATES_APP)"]
    fn ui_updates_on_a_device() {
        let (Ok(udid), Ok(app)) = (std::env::var("SIMEE_UI_UPDATES_UDID"), std::env::var("SIMEE_UI_UPDATES_APP")) else { return };
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let seconds: f64 = var("SIMEE_UI_UPDATES_SECONDS").map_or(2.0, |s| s.parse().expect("seconds"));
        let source = var("SIMEE_UI_UPDATES_SOURCE").unwrap_or_else(|| "trace".to_owned());
        let args: Vec<String> = var("SIMEE_UI_UPDATES_ARGS").map(|a| a.split(' ').map(str::to_owned).collect()).unwrap_or_default();
        let mut s = Session::default();
        s.use_set(Ok(var("SIMEE_UI_UPDATES_SET")));

        // Not launched with the tracer: refused, with the fix.
        call(&mut s, "launch", &json!({"device": udid, "bundle_id": app, "args": args})).expect("launch");
        std::thread::sleep(std::time::Duration::from_secs(2));
        if source == "trace" {
            let e = call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": 0.2})).expect_err("no tracer");
            assert!(e.contains("ui_trace: true") && e.contains("relaunch: true"), "{e}");
        }

        let launched = call(&mut s, "launch", &json!({"device": udid, "bundle_id": app, "args": args, "ui_trace": true})).expect("launch");
        assert!(launched["pid"].as_i64().is_some_and(|p| p > 0), "{launched}");
        std::thread::sleep(std::time::Duration::from_secs(3));
        let began = Instant::now();
        let r =
            call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": seconds, "source": source})).expect("ui_updates");
        let took = began.elapsed();
        println!("UI_UPDATES {}", serde_json::to_string(&r).expect("json"));
        println!("UI_UPDATES_CALL_MS {}", took.as_millis());
        assert_eq!(
            (r["platform"].as_str(), r["framework"].as_str(), r["source"].as_str()),
            (Some("ios"), Some("swiftui"), Some(source.as_str()))
        );
        let window = r["duration_ms"].as_f64().expect("duration_ms");
        assert!((window - seconds * 1000.0).abs() < 1500.0, "window {window} ms of {seconds} s");
        if let Some(expect) = var("SIMEE_UI_UPDATES_EXPECT") {
            for pair in expect.split(',') {
                let (name, per_second) = pair.split_once(':').expect("View:n");
                let per_second: f64 = per_second.parse().expect("n");
                let got = r["nodes"]
                    .as_array()
                    .expect("nodes")
                    .iter()
                    .find(|n| n["name"] == name)
                    .map_or(0.0, |n| n["updates"].as_f64().expect("updates"));
                let want = per_second * window / 1000.0;
                assert!((got - want).abs() <= 1.0 + want * 0.02, "{name}: {got} updates in {window} ms, {per_second}/s expected ({want})");
            }
        }
        // A second window right away works, and leaves nothing behind.
        let again = call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": 0.3, "source": source})).expect("again");
        assert!(again["duration_ms"].as_u64().is_some());
        call(&mut s, "terminate", &json!({"device": udid, "bundle_id": app})).expect("terminate");
    }

    /// Records sim-debug's libproc fixtures from a booted device: its tree read through libproc
    /// with `ps` (processes), and its sockets with `lsof` (connections), each between two reads
    /// that agree. The user's home and every non-loopback address are rewritten.
    /// `SIMEE_FIXTURE_UDID=<udid> SIMEE_FIXTURE_DIR=crates/sim-debug/fixtures cargo test -p simee-api
    /// record_libproc_fixtures -- --ignored`; with `SIMEE_FIXTURE_INJECTED=1`, SpringBoard's
    /// `KERN_PROCARGS2` record too (on a device booted with `network_shape {inject:"boot"}`).
    #[test]
    #[ignore = "records fixtures from a booted device (SIMEE_FIXTURE_UDID, SIMEE_FIXTURE_DIR)"]
    fn record_libproc_fixtures() {
        let (Ok(udid), Ok(dir)) = (std::env::var("SIMEE_FIXTURE_UDID"), std::env::var("SIMEE_FIXTURE_DIR")) else { return };
        let dir = Path::new(&dir);
        let home = std::env::var("HOME").expect("HOME");
        let private = |s: &str| s.replace(&format!("{home}/"), "/Users/user/");
        let run = |program: &str, args: &[&str]| {
            String::from_utf8(std::process::Command::new(program).args(args).output().expect(program).stdout).expect("utf-8")
        };

        let read = || {
            let tree = device_tree(&udid).expect("tree");
            let samples: Vec<_> = tree.iter().filter_map(|&pid| sample(pid)).collect();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("now").as_secs();
            (now, samples)
        };
        let pids = |s: &[sim_debug::process::Sample]| s.iter().map(|x| x.pid).collect::<std::collections::BTreeSet<_>>();
        let (now, samples, ps) = (0..20)
            .find_map(|_| {
                let (now, a) = read();
                let ps = run("/bin/ps", &["-Ao", "pid=,ppid=,pcpu=,rss=,etime=,comm="]);
                let (_, b) = read();
                (pids(&a) == pids(&b)).then_some((now, a, ps))
            })
            .expect("two reads agreed");
        let tree = pids(&samples);
        let mut tsv = format!("now {now}\n");
        for s in &samples {
            tsv.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\n", s.pid, s.ppid, s.cpu_usage, s.resident_bytes, s.start_s, private(&s.path)));
        }
        let ps: String = ps
            .lines()
            .filter(|l| l.split_whitespace().next().and_then(|p| p.parse().ok()).is_some_and(|p: i32| tree.contains(&p)))
            .map(|l| format!("{}\n", private(l)))
            .collect();
        std::fs::write(dir.join("ios27.2-processes.libproc.tsv"), tsv).expect("write");
        std::fs::write(dir.join("ios27.2-processes.ps.txt"), ps).expect("write");

        let raw = || {
            let tree = device_tree(&udid).expect("tree");
            let mut out = Vec::new();
            for &pid in &tree {
                let name = sim_coresim::procs::name(pid).unwrap_or_default();
                out.extend(sim_coresim::procs::sockets(pid).into_iter().map(|s| (pid, name.clone(), s)));
            }
            (tree, out)
        };
        let (sockets, lsof) = (0..20)
            .find_map(|_| {
                let (tree, a) = raw();
                let list = tree.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
                let lsof = run("/usr/sbin/lsof", &["-nP", "-a", "-i", "-p", &list, "-F", "pcPnT"]);
                let (_, b) = raw();
                (a == b).then_some((a, lsof))
            })
            .expect("two reads agreed");
        // Every address but loopback and unspecified ones, to documentation ranges, the same way
        // in both files.
        let mut map: std::collections::HashMap<std::net::IpAddr, std::net::IpAddr> = std::collections::HashMap::new();
        let mut hide = |ip: std::net::IpAddr| {
            if ip.is_loopback() || ip.is_unspecified() {
                return ip;
            }
            let n = map.len() as u16 + 1;
            *map.entry(ip).or_insert_with(|| match ip {
                std::net::IpAddr::V4(_) => std::net::IpAddr::from([192, 0, 2, n as u8]),
                std::net::IpAddr::V6(_) => std::net::IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, n]),
            })
        };
        let mut hide_addr = |a: std::net::SocketAddr| std::net::SocketAddr::new(hide(a.ip()), a.port());
        let mut tsv = String::new();
        for (pid, name, s) in &sockets {
            let (local, remote) = (hide_addr(s.local), hide_addr(s.remote));
            tsv.push_str(&format!("{pid}\t{name}\t{}\t{}\t{local}\t{remote}\t{}\n", s.fd, s.protocol, s.tcp_state.unwrap_or(-1)));
        }
        let hide_endpoint = |e: &str, map: &std::collections::HashMap<std::net::IpAddr, std::net::IpAddr>| {
            let (host, port) = e.rsplit_once(':').expect("host:port");
            let ip: Option<std::net::IpAddr> = host.trim_start_matches('[').trim_end_matches(']').parse().ok();
            match ip.and_then(|ip| map.get(&ip)) {
                Some(std::net::IpAddr::V6(v6)) => format!("[{v6}]:{port}"),
                Some(v4) => format!("{v4}:{port}"),
                None => e.to_owned(),
            }
        };
        let lsof: String = lsof
            .lines()
            .map(|l| match l.strip_prefix('n') {
                Some(n) => format!("n{}\n", n.split("->").map(|e| hide_endpoint(e, &map)).collect::<Vec<_>>().join("->")),
                None => format!("{l}\n"),
            })
            .collect();
        std::fs::write(dir.join("ios27.2-connections.libproc.tsv"), tsv).expect("write");
        std::fs::write(dir.join("ios27.2-connections.lsof.txt"), lsof).expect("write");

        if std::env::var_os("SIMEE_FIXTURE_INJECTED").is_some() {
            let tree = device_tree(&udid).expect("tree");
            let sb = tree
                .iter()
                .copied()
                .find(|&p| sim_coresim::procs::proc(p).is_some_and(|p| p.name() == "SpringBoard"))
                .expect("SpringBoard");
            let buf = sim_coresim::procs::procargs(sb).expect("procargs");
            let args = sim_debug::process::ProcArgs::parse(&buf).expect("parse");
            // The record's own layout, with only the variables the check reads (and the user's home
            // rewritten): argc, the path, padding, argv, the environment, then apple[] dropped.
            let mut out = (args.argv.len() as i32).to_ne_bytes().to_vec();
            let path = private(&args.exec_path);
            out.extend_from_slice(path.as_bytes());
            // Its NUL and the kernel's padding to a multiple of 8 bytes.
            out.resize(4 + (path.len() + 1).next_multiple_of(8), 0);
            let keep = ["DYLD_INSERT_LIBRARIES=", "SIMEE_NETSHAPE=", "HOME=", "CFFIXED_USER_HOME=", "SIMULATOR_UDID="];
            let env = args.env.iter().filter(|e| keep.iter().any(|k| e.starts_with(k)));
            for s in args.argv.iter().chain(env) {
                out.extend_from_slice(private(s).as_bytes());
                out.push(0);
            }
            out.push(0);
            std::fs::write(dir.join("ios27.2-springboard-injected.procargs"), out).expect("write");
            eprintln!("SpringBoard {sb}: {:?}", args.var("DYLD_INSERT_LIBRARIES"));
        }
        eprintln!("{} processes, {} sockets recorded", samples.len(), sockets.len());
    }

    #[test]
    fn a_terminate_of_an_app_that_isnt_running_is_not_a_failure() {
        assert!(terminate_found_nothing("terminate failed: found nothing to terminate"));
        assert!(terminate_found_nothing("terminate failed: No such process"));
        assert!(!terminate_found_nothing("terminate failed: the device isn't booted"));
        assert!(!terminate_found_nothing(""));
    }

    #[test]
    fn launch_restarts_unless_restart_is_false() {
        assert_eq!(launch_restart(&json!({"bundle_id": "com.example"})), Ok(true));
        assert_eq!(launch_restart(&json!({"restart": null})), Ok(true));
        assert_eq!(launch_restart(&json!({"restart": true})), Ok(true));
        assert_eq!(launch_restart(&json!({"restart": false})), Ok(false));
        assert_eq!(launch_restart(&json!({"restart": "no"})), Err("`restart` must be true or false, not \"no\"".to_owned()));
        assert!(launch_restart(&json!({"restart": 0})).is_err());
    }

    fn being_updated_error() -> sim_coresim::Error {
        sim_coresim::Error::Service {
            op: "launch",
            message: "SpringBoard holds dev.simee.tiny as being updated (LaunchServicesDataMismatch), ... Reboot the device".into(),
        }
    }

    #[test]
    fn a_launch_refused_as_being_updated_fails_at_once_until_the_device_reboots() {
        let mut b = BeingUpdated::default();
        let t0 = Instant::now();
        b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
        let refused = b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(5), || Some(41)).expect("remembered");
        assert!(refused.starts_with("launch failed: SpringBoard holds dev.simee.tiny as being updated"), "{refused}");
        assert!(refused.contains("refused this launch 5 s ago in this boot"), "{refused}");
        assert!(b.refusal("U", "dev.simee.other", t0, || panic!("an app not listed never asks for the boot")).is_none());
        assert!(b.refusal("V", "dev.simee.tiny", t0, || panic!("nor does another device")).is_none());
        assert!(b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(6), || Some(77)).is_none(), "rebooted: ask the device");
        assert!(b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(7), || Some(41)).is_none(), "and forgotten");
    }

    #[test]
    fn a_remembered_refusal_is_asked_again_after_a_minute_or_when_the_device_is_down() {
        let mut b = BeingUpdated::default();
        let t0 = Instant::now();
        b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
        assert!(b.refusal("U", "dev.simee.tiny", t0 + BEING_UPDATED_RECHECK, || Some(41)).is_none());
        b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
        assert!(b.refusal("U", "dev.simee.tiny", t0, || None).is_none(), "shut down");
        b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || None);
        assert!(b.0.is_empty(), "no boot to tie it to: nothing remembered");
    }

    #[test]
    fn only_springboards_being_updated_refusal_is_remembered() {
        let mut b = BeingUpdated::default();
        let t0 = Instant::now();
        let other = sim_coresim::Error::Service { op: "launch", message: "Simulator device failed to launch dev.simee.tiny.".into() };
        b.note("U", "dev.simee.tiny", &other, t0, || panic!("not asked for another error"));
        let install = sim_coresim::Error::Service { op: "install", message: "LaunchServicesDataMismatch".into() };
        b.note("U", "dev.simee.tiny", &install, t0, || Some(41));
        assert!(b.0.is_empty());
        assert!(is_being_updated(&being_updated_error()));
        assert!(!is_being_updated(&sim_coresim::Error::Invalid("LaunchServicesDataMismatch".into())));
    }

    #[test]
    fn the_slim_profile_keeps_what_automobile_needs() {
        let slim = profile("slim").expect("slim");
        let mut seen = std::collections::HashSet::new();
        for label in slim.disabled {
            assert!(seen.insert(label), "{label} twice");
            assert!(label.starts_with("com.apple.") && !label.contains(['\'', ' ', ';']), "{label}");
        }
        for kept in [
            "com.apple.SpringBoard",
            "com.apple.backboardd",
            "com.apple.InputUI",
            "com.apple.AccessibilityUIServer",
            "com.apple.mobile.installd",
            "com.apple.lsd",
            "com.apple.runningboardd",
            "com.apple.tccd",
            "com.apple.locationd",
            "com.apple.sharingd",
            "com.apple.WebBookmarks.webbookmarksd",
            "com.apple.assetsd",
            "com.apple.syslogd",
            "com.apple.usernotificationsd",
        ] {
            assert!(!slim.disabled.contains(&kept), "{kept} is needed");
        }
        assert_eq!(profile("tiny").expect_err("unknown"), "unknown profile `tiny` (slim, automobile)");
    }

    /// The in-device jobs simee's own methods reach (launchd labels of the iOS 27.2 runtime's
    /// LaunchDaemons and LaunchAngels), by method.
    const NEEDED_BY_METHODS: &[(&str, &[&str])] = &[
        ("carplay", &["com.apple.carkitd", "com.apple.CarPlayApp", "com.apple.SpringBoard"]),
        ("location", &["com.apple.locationd"]),
        ("privacy", &["com.apple.tccd"]),
        ("push", &["com.apple.apsd", "com.apple.usernotificationsd", "com.apple.SpringBoard"]),
        ("appearance", &["com.apple.SpringBoard", "com.apple.backboardd", "com.apple.cfprefsd.xpc.daemon"]),
        ("keyboard_language", &["com.apple.TextInput.kbd", "com.apple.InputUI", "com.apple.cfprefsd.xpc.daemon"]),
        ("hardware_keyboard", &["com.apple.InputUI", "com.apple.backboardd"]),
        ("keyboard_layout", &["com.apple.TextInput.kbd", "com.apple.InputUI", "com.apple.cfprefsd.xpc.daemon", "com.apple.notifyd"]),
        ("type", &["com.apple.InputUI", "com.apple.TextInput.kbd", "com.apple.backboardd", "com.apple.pasteboard.pasted"]),
        ("open_url", &["com.apple.lsd", "com.apple.WebBookmarks.webbookmarksd", "com.apple.SpringBoard", "com.apple.swcd"]),
        ("app_links", &["com.apple.swcd"]),
        ("biometric", &["com.apple.notifyd", "com.apple.CoreAuthentication.daemon", "com.apple.SpringBoard"]),
        ("status_bar", &["com.apple.SpringBoard", "com.apple.systemstatusd"]),
        ("clear_status_bar", &["com.apple.SpringBoard", "com.apple.systemstatusd"]),
        ("notify", &["com.apple.notifyd"]),
        ("memory_warning", &["com.apple.notifyd"]),
        ("reset_keychain", &["com.apple.securityd"]),
        ("defaults_read", &["com.apple.cfprefsd.xpc.daemon"]),
        ("defaults_write", &["com.apple.cfprefsd.xpc.daemon"]),
        ("install", &["com.apple.mobile.installd", "com.apple.lsd"]),
        ("launch", &["com.apple.runningboardd", "com.apple.SpringBoard"]),
        ("apps", &["com.apple.mobile.installd", "com.apple.lsd"]),
        ("logs", &["com.apple.syslogd", "com.apple.logd"]),
        ("network_shape", &["com.apple.configd_sim", "com.apple.nsurlsessiond"]),
        ("audio_volume", &["com.apple.audio.systemsoundserver-simd"]),
        ("content_size", &["com.apple.cfprefsd.xpc.daemon", "com.apple.SpringBoard"]),
    ];

    #[test]
    fn the_slim_profile_keeps_what_simee_methods_need() {
        let slim = profile("slim").expect("slim");
        for (method, jobs) in NEEDED_BY_METHODS {
            assert!(crate::methods::METHODS.iter().any(|(m, ..)| m == method), "`{method}` is a method");
            for job in *jobs {
                assert!(!slim.disabled.contains(job), "`{method}` needs {job}");
            }
        }
    }

    #[test]
    fn the_shaper_is_resolved_once_for_the_whole_plan() {
        let calls = std::cell::Cell::new(0);
        let resolve = || {
            calls.set(calls.get() + 1);
            Ok(vec![(sim_netshape::Sdk::Ios, std::path::PathBuf::from("/cache/netshape.dylib"))])
        };
        let plan = boot_plan(&json!({"shaped": true}), 8, true, resolve).expect("plan");
        assert_eq!(calls.get(), 1);
        let ios = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";
        assert_eq!(shaper_for(&plan.shapers, ios), Ok(Path::new("/cache/netshape.dylib")), "every worker uses this path");
        let plan = boot_plan(&json!({}), 1, false, || Err("not built".into())).expect("unshaped plans don't build it");
        assert!(plan.shapers.is_empty());
        assert_eq!(boot_plan(&json!({"shaped": true}), 1, false, || Err("clang failed".into())).expect_err("build error"), "clang failed");
    }

    #[test]
    fn a_mixed_boot_many_gets_one_shaper_per_runtime_sdk() {
        use sim_netshape::Sdk;
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        let (ios, tv, ios18) = (format!("{rt}iOS-26-5"), format!("{rt}tvOS-26-5"), format!("{rt}iOS-18-0"));
        let sdks = shaper_sdks([ios.as_str(), tv.as_str(), ios18.as_str()]).expect("sdks");
        assert_eq!(sdks, [Sdk::Ios, Sdk::Tvos], "each SDK once, the Apple TV's included");
        let shapers: Shapers = sdks.iter().map(|&s| (s, std::path::PathBuf::from(format!("/cache/{s:?}.dylib")))).collect();
        assert_eq!(shaper_for(&shapers, &tv), Ok(Path::new("/cache/Tvos.dylib")), "the Apple TV gets the tvOS build");
        assert_eq!(shaper_for(&shapers, &ios18), Ok(Path::new("/cache/Ios.dylib")));
        // A set with a runtime that has no shaper is refused before anything boots.
        assert!(shaper_sdks([ios.as_str(), &format!("{rt}watchOS-26-5")]).is_err());
        assert!(shaper_for(&shapers[..1], &tv).is_err(), "a device whose SDK wasn't built fails, not given the wrong build");
    }

    #[test]
    fn network_shape_preflights_first_and_only_on_a_booted_device() {
        use ShapeStep::{Inject, Preflight, Proxy, WriteProfile};
        // A shut-down device given inject "boot" is booted with the shaper: nothing runs in it first.
        assert_eq!(shape_steps("boot", false, false), [WriteProfile, Inject]);
        assert_eq!(shape_steps("boot", true, false), [WriteProfile, Proxy, Inject]);
        // On a booted device a shaper that won't load is refused before anything changes.
        assert_eq!(shape_steps("boot", true, true), [Preflight, WriteProfile, Proxy, Inject]);
        assert_eq!(shape_steps("launchd", true, true), [Preflight, WriteProfile, Proxy, Inject]);
        assert_eq!(shape_steps("launchd", false, true), [Preflight, WriteProfile, Inject]);
        // Without injection nothing is preflighted.
        assert_eq!(shape_steps("none", true, true), [WriteProfile, Proxy]);
        assert_eq!(shape_steps("none", false, false), [WriteProfile]);
    }

    #[test]
    fn boot_many_settles_by_default_with_a_timeout_for_its_concurrency() {
        let none = || Err("unused".to_owned());
        let plan = boot_plan(&json!({}), 8, true, none).expect("boot_many");
        assert!(plan.settle.is_some(), "boot_many settles unless told not to");
        assert_eq!(plan.settle_timeout, Duration::from_secs(1200));
        assert!(boot_plan(&json!({"settle": false}), 8, true, none).expect("no settle").settle.is_none());
        let plan = boot_plan(&json!({"timeout_s": 120, "settle": true}), 1, false, none).expect("boot");
        assert_eq!((plan.timeout, plan.settle_timeout), (Duration::from_secs(120), Duration::from_secs(600)), "separate budgets");
        assert_eq!(
            boot_plan(&json!({"settle": true, "settle_timeout_s": 30}), 1, false, none).expect("given").settle_timeout,
            Duration::from_secs(30)
        );
        assert!(boot_plan(&json!({}), 1, false, none).expect("boot").settle.is_none(), "boot settles only when asked");
    }

    #[test]
    fn a_profile_reports_what_launchctl_did() {
        let labels = ["com.apple.a", "com.apple.b", "com.apple.c", "com.apple.gone"];
        // As the iOS 27.2 runtime's launchctl prints them.
        let loaded = "PID\tStatus\tLabel\n12\t0\tcom.apple.a\n-\t0\tcom.apple.b\n13\t0\tcom.apple.c\n";
        let disabled = "\n\tdisabled services = {\n\t\t\"com.apple.a\" => disabled\n\t\t\"com.apple.b\" => enabled\n\
                        \t\t\"com.apple.gone\" => true\n\t\t\"com.apple.other\" => disabled\n\t}\n";
        // b: launchctl refused; c: it said nothing but launchd doesn't list it disabled; gone:
        // disabled (launchctl disables any label), but there was no such job loaded.
        assert_eq!(
            profile_outcome(&labels, loaded, &[], &["com.apple.b"], disabled, false),
            Applied {
                changed: 2,
                failed: vec!["com.apple.b".into(), "com.apple.c".into()],
                not_loaded: vec!["com.apple.gone".into()],
                already: 0,
                kept: vec![]
            }
        );
        // Undone: a label is enabled once launchd no longer lists it disabled.
        let undone = "\t\"com.apple.a\" => enabled\n\t\"com.apple.gone\" => disabled\n";
        let r = profile_outcome(&labels, "", &[], &[], undone, true);
        assert_eq!((r.changed, &r.failed), (3, &vec!["com.apple.gone".to_owned()]));
        assert_eq!(r.to_json(true), json!({"enabled": 3, "failed": ["com.apple.gone"], "kept": []}));
        // No listings from launchctl: judged by what it refused alone.
        let r = profile_outcome(&labels, "", &[], &["com.apple.c"], "", false);
        assert_eq!((r.changed, &r.failed, r.not_loaded.len()), (3, &vec!["com.apple.c".to_owned()], 0));
        assert_eq!(r.to_json(false), json!({"disabled": 3, "failed": ["com.apple.c"], "not_loaded": [], "already": 0}));
        // What the runtime's launchctl prints when disabling a running job: a warning, not a failure.
        assert!(!launchctl_refused(
            "Warning: Please switch to user/foreground/com.apple.translationd service identifier (rdar://78126471)\n"
        ));
        assert!(!launchctl_refused(""));
        assert!(launchctl_refused("Could not find service \"x\" in domain for system\n"));
    }

    #[test]
    fn a_long_input_gets_a_wait_that_follows_its_own_duration() {
        let allow = |v: serde_json::Value| super::input_allowance("tap", &v);
        assert_eq!(allow(serde_json::json!({"x": 1})), Duration::ZERO);
        assert_eq!(allow(serde_json::json!({"hold_ms": 600_000})), Duration::from_secs(600));
        // `clipboard_settle_ms` is waited after every paste run of `text`, not once (default 500).
        assert_eq!(allow(serde_json::json!({"duration_ms": 1000, "clipboard_settle_ms": 500})), Duration::from_millis(1000));
        assert_eq!(allow(serde_json::json!({"text": "é", "clipboard_settle_ms": 700})), Duration::from_millis(50 + 700));
        assert_eq!(allow(serde_json::json!({"text": "é a é", "clipboard_settle_ms": 700})), Duration::from_millis(5 * 50 + 2 * 700));
        assert_eq!(allow(serde_json::json!({"text": "é"})), Duration::from_millis(50 + 500));
        assert_eq!(allow(serde_json::json!({"text": "abcd"})), Duration::from_millis(200));
        assert_eq!(allow(serde_json::json!({"hold_ms": u64::MAX, "duration_ms": 5})), Duration::from_millis(u64::MAX));
        // A dtuhidd repair restarts backboardd and waits up to 30 s for SpringBoard (#1177).
        assert_eq!(allow(serde_json::json!({"repair": true})), Duration::from_secs(45));
        assert_eq!(super::input_allowance("repair_input", &serde_json::json!({})), Duration::from_secs(45));
    }

    #[test]
    fn a_reapplied_profile_touches_only_the_jobs_that_came_back() {
        let labels = ["com.apple.a", "com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.new"];
        // A slimmed device after a reboot (as slim-launchctl-list / print-disabled read on iOS
        // 27.2): a is still off; the companions came back enabled and running; new was never
        // disabled (added to the profile since) and isn't running.
        let loaded = "PID\tStatus\tLabel\n66382\t0\tcom.apple.companionappd\n66387\t0\tcom.apple.NPKCompanionAgent\n\
                      12\t0\tcom.apple.SpringBoard\n";
        let disabled = "\tdisabled services = {\n\t\t\"com.apple.a\" => disabled\n\
                        \t\t\"com.apple.companionappd\" => enabled\n\t\t\"com.apple.NPKCompanionAgent\" => disabled\n\t}\n";
        assert_eq!(
            still_on(&labels, loaded, disabled),
            ["com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.new"],
            "re-enabled, loaded though disabled, and never disabled"
        );
        // A fresh device (nothing disabled) or a listing that couldn't be read: every job.
        assert_eq!(still_on(&labels, loaded, "\tdisabled services = {\n\t}\n"), labels);
        assert_eq!(still_on(&labels, "", disabled), labels);
        assert_eq!(still_on(&labels, loaded, ""), labels);
        // What was left alone counts as disabled and isn't reported as not loaded.
        let after = "\t\"com.apple.a\" => disabled\n\t\"com.apple.companionappd\" => disabled\n\
                     \t\"com.apple.NPKCompanionAgent\" => disabled\n\t\"com.apple.new\" => disabled\n";
        let r = profile_outcome(&labels, loaded, &["com.apple.a"], &[], after, false);
        assert_eq!(r, Applied { changed: 4, failed: vec![], not_loaded: vec!["com.apple.new".into()], already: 1, kept: vec![] });
        assert_eq!(r.to_json(false)["already"], json!(1));
        assert_eq!(r.to_json(true).get("already"), None, "undo touches every job");
    }

    #[test]
    fn the_slim_profile_keeps_sleepd() {
        // Without sleepd, SpringBoard and mobiletimerd spin retrying its mach service on every
        // later boot and the device never settles (docs/farm.md).
        let slim = profile("slim").expect("slim");
        assert!(!slim.disabled.contains(&"com.apple.sleepd"));
        assert_eq!(slim.disabled.len(), 86);
        for companion in ["com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.brook.brookcompaniond"] {
            assert!(slim.disabled.contains(&companion), "{companion} stays in: re-applied on every boot");
        }
    }

    #[test]
    fn the_slim_profile_turns_off_what_a_fresh_clone_still_burns_cpu_on() {
        // Measured per launchd job in a slim clone's first 120 s (iOS 27.2 and 18.6, docs/farm.md):
        // linkd runs donotdisturbd's Focus-filter first-launch task, which starts the Calendar,
        // Safari and Messages App Intents extensions and Calendar itself 13-38 s after the boot,
        // the burst that held the settle window open; the rest are watch, account-sync, fitness
        // and Focus-status daemons with nothing to do on a test device.
        let slim = profile("slim").expect("slim");
        for label in [
            "com.apple.linkd",
            "com.apple.nanotimekitcompaniond",
            "com.apple.nanoprefsyncd.2",
            "com.apple.dataaccess.dataaccessd",
            "com.apple.Safari.passwordbreachd",
            "com.apple.activitysharingd",
            "com.apple.activityawardsd",
            "com.apple.fitcore",
            "com.apple.StatusKitAgent",
            "com.apple.avatarsd",
            "com.apple.modelcatalogd",
            "com.apple.familynotification",
        ] {
            assert!(slim.disabled.contains(&label), "{label}");
        }
        // Heavy too, but app flows reach them: notifications and Focus (push), Live Activities,
        // password AutoFill and passkeys, CallKit, EventKit, assets the keyboard and fonts load,
        // and the log stream `logs` reads.
        for kept in [
            "com.apple.donotdisturbd",
            "com.apple.liveactivitiesd",
            "com.apple.AuthenticationServicesCore.AuthenticationServicesAgent",
            "com.apple.telephonyutilities.callservicesd",
            "com.apple.calaccessd",
            "com.apple.mobileassetd",
            "com.apple.identityservicesd",
            "com.apple.diagnosticd",
        ] {
            assert!(!slim.disabled.contains(&kept), "{kept} is needed");
        }
    }

    #[test]
    fn the_slim_profile_turns_off_what_reenables_the_watch_daemons() {
        // nanoregistrylaunchd enables the 17 NanoLaunchDaemons whenever it runs; without it off,
        // the companions come back one to three minutes after every boot (docs/farm.md).
        let slim = profile("slim").expect("slim");
        for label in
            ["com.apple.nanoregistrylaunchd", "com.apple.addressbooksyncd", "com.apple.bulletindistributord", "com.apple.pairedsyncd"]
        {
            assert!(slim.disabled.contains(&label), "{label}");
        }
        let unique: std::collections::HashSet<_> = slim.disabled.iter().collect();
        assert_eq!(unique.len(), slim.disabled.len(), "no label twice");
    }

    #[test]
    fn a_preset_disables_the_profile_before_boot_and_keeps_other_overrides() {
        let dir = sim_core::scratch::Scratch::new("simee-preset");
        let path = dir.join("com.apple.CoreSimulator.SimDevice.X").join("disabled.plist");
        // A clone's first boot: no directory yet.
        assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(2));
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path.parent().expect("dir")).expect("made").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "as launchd_sim makes it");
        }
        // A later boot: launchd (or nanoregistrylaunchd) enabled `b` and kept its own `c`.
        std::fs::write(&path, sim_core::launchd::render(&[("b".into(), false), ("c".into(), false)], &["a"], true)).expect("write");
        assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(1), "only b is new");
        let back = sim_core::launchd::parse(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(back, [("b".to_owned(), true), ("c".to_owned(), false), ("a".to_owned(), true)]);
        assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(0), "nothing to write");
        // A file simee can't read is left alone.
        std::fs::write(&path, "bplist00").expect("write");
        assert!(preset_disables(&path, "test", &["a"]).is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "bplist00");
    }

    #[test]
    fn create_with_the_automobile_profile_writes_automobiles_three_disables_before_any_boot() {
        let automobile = profile("automobile").expect("automobile");
        assert_eq!(automobile.disabled, ["com.apple.PosterBoard", "com.apple.chronod", "com.apple.liveactivitiesd"]);
        // slim is unchanged by it: Live Activities stay on there.
        assert!(!profile("slim").expect("slim").disabled.contains(&"com.apple.liveactivitiesd"));
        let dir = sim_core::scratch::Scratch::new("simee-created");
        let path = dir.join("com.apple.CoreSimulator.SimDevice.Y").join("disabled.plist");
        let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile);
        assert_eq!(made["preset"], 3);
        assert_eq!(made["path"], path.display().to_string());
        assert_eq!(made["applied"], true, "{made}");
        assert!(made["reason"].as_str().is_some(), "{made}");
        let back = sim_core::launchd::parse(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert!(sim_core::launchd::all_disabled(&back, automobile.disabled));
        // Again (a re-provision): nothing new.
        assert_eq!(created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile)["preset"], 0);
        // A file simee can't read: the device stays made, and the answer says why.
        std::fs::write(&path, "bplist00").expect("write");
        let failed = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile);
        assert_eq!(failed["name"], "automobile");
        assert!(failed["preset_error"].as_str().is_some_and(|e| e.contains("isn't a property list")), "{failed}");
        assert_eq!(failed["applied"], false, "{failed}");
        assert!(failed["reason"].as_str().is_some_and(|e| e.contains("isn't a property list")), "{failed}");
    }

    #[test]
    fn the_temp_file_for_the_disables_is_never_a_planted_symlink() {
        let dir = sim_core::scratch::Scratch::new("simee-write-new");
        std::fs::create_dir_all(&dir).expect("dir");
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").expect("victim");
        let tmp = dir.join("disabled.plist.simee");
        std::os::unix::fs::symlink(&victim, &tmp).expect("plant");
        assert!(write_new(&tmp, &dir, b"x").is_err(), "an existing name, symlink or not, is refused");
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "keep", "not written through the link");
        // A dangling link too (O_EXCL fails on the link itself).
        std::fs::remove_file(&tmp).expect("rm");
        std::os::unix::fs::symlink(dir.join("missing"), &tmp).expect("plant dangling");
        assert!(write_new(&tmp, &dir, b"x").is_err());
        assert!(!dir.join("missing").exists());
        std::fs::remove_file(&tmp).expect("rm");
        // A free name works and has the bytes.
        write_new(&tmp, &dir, b"ok").expect("free name");
        assert_eq!(std::fs::read_to_string(&tmp).expect("read"), "ok");
        // A directory that is itself a symlink is refused, and leaves no file behind.
        let link_dir = sim_core::scratch::Scratch::new("simee-write-new-link");
        let link = link_dir.join("link");
        std::os::unix::fs::symlink(&dir, &link).expect("dir link");
        let via = link.join("new");
        assert!(write_new(&via, &link, b"x").is_err());
        assert!(!dir.join("new").exists());
    }

    #[test]
    fn the_disables_are_not_written_into_another_users_directory() {
        // The sticky, world-writable /private/tmp (macOS) or /tmp is root's: anyone can create a
        // file in it, which is what a hostile directory looks like. Skipped as root (the owner).
        let dir = std::path::Path::new(if std::path::Path::new("/private/tmp").is_dir() { "/private/tmp" } else { "/tmp" });
        let tmp = dir.join(format!("simee-foreign-dir-{}", std::process::id()));
        match write_new(&tmp, dir, b"x") {
            Err(e) => {
                assert!(e.contains("isn't a directory owned by the current user"), "{e}");
                assert!(!tmp.exists(), "nothing left behind");
            }
            Ok(()) => {
                eprintln!("skipped: running as the directory's owner (root), no other uid to test with");
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    /// The two overrides directories of one device under a scratch root: (`/private/var/tmp`'s
    /// file, `/private/tmp`'s file).
    fn overrides_dirs(name: &str) -> (sim_core::scratch::Scratch, std::path::PathBuf, std::path::PathBuf) {
        let root = sim_core::scratch::Scratch::new(&format!("simee-{name}"));
        let var = root.join("var").join("disabled.plist");
        let tmp = root.join("tmp").join("disabled.plist");
        for f in [&var, &tmp] {
            std::fs::create_dir_all(f.parent().expect("dir")).expect("dir");
        }
        (root, var, tmp)
    }

    /// launchd_sim's log beside `plist`, last written `at`.
    fn launchd_log(plist: &Path, at: std::time::SystemTime) {
        let f = std::fs::File::create(plist.with_file_name("launchd.log")).expect("log");
        f.set_modified(at).expect("mtime");
    }

    #[test]
    fn a_boot_whose_launchd_read_every_disable_is_held_without_a_spawn() {
        let (root, var, tmp) = overrides_dirs("held");
        let labels = ["com.apple.a", "com.apple.b"];
        let started = std::time::SystemTime::now() - Duration::from_secs(2);
        let earlier = started - Duration::from_secs(60);
        let file = |entries: &[(&str, bool)]| {
            sim_core::launchd::render(&entries.iter().map(|(l, d)| ((*l).to_owned(), *d)).collect::<Vec<_>>(), &[], true)
        };
        // A runtime that logs in neither directory: the spawns, as before.
        std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", true)])).expect("write");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "no log: can't tell which file launchd read");
        launchd_log(&var, earlier);
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "only an earlier boot's log");
        // iOS 18.6-27.2: launchd logged beside the preset this boot.
        launchd_log(&var, std::time::SystemTime::now());
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), Some(2), "all disabled");
        std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", false), ("com.apple.c", true)])).expect("write");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "some: b enabled (nanoregistrylaunchd)");
        std::fs::write(&var, file(&[("com.apple.a", false)])).expect("write");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "none");
        std::fs::write(&var, "bplist00").expect("write");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "a file simee can't read");
        std::fs::remove_file(&var).expect("rm");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "missing");
        // iOS 18.0: launchd read the boot option's file; an all-disabled preset beside an earlier
        // log is the file it ignored.
        std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", true)])).expect("write");
        launchd_log(&var, earlier);
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "no log this boot, and no option file");
        launchd_log(&tmp, std::time::SystemTime::now());
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "the option's file is missing");
        std::fs::write(&tmp, file(&[("com.apple.b", true), ("com.apple.a", true), ("com.apple.nano", false)])).expect("write");
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), Some(2));
        // Both logged this boot: neither file is trusted.
        launchd_log(&var, std::time::SystemTime::now());
        assert_eq!(preset_held_in(&var, &tmp, &labels, started), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_boot_option_keeps_the_last_boots_overrides_and_disables_the_profile() {
        let (root, _, tmp) = overrides_dirs("boot-jobs");
        // A clone: no file.
        assert_eq!(boot_jobs_from(&tmp, &["a", "b"]), [("a".to_owned(), true), ("b".to_owned(), true)]);
        // An iOS 18.0 reboot: the file launchd wrote, with an `enable` of its own and of a profile label.
        std::fs::write(&tmp, sim_core::launchd::render(&[("nano".into(), false), ("b".into(), false)], &["a"], true)).expect("write");
        assert_eq!(boot_jobs_from(&tmp, &["a", "b"]), [("nano".to_owned(), false), ("b".to_owned(), true), ("a".to_owned(), true)]);
        // Unreadable: the profile alone.
        std::fs::write(&tmp, "bplist00").expect("write");
        assert_eq!(boot_jobs_from(&tmp, &["a"]), [("a".to_owned(), true)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_disabled_job_launchd_loads_anyway_is_left_alone_unless_it_runs() {
        // launchd_sim loads siri.context.service though it's disabled and re-creates it 0.25 s
        // after a bootout (iOS 27.2): stopping it again is two spawns for nothing.
        let labels = ["com.apple.siri.context.service", "com.apple.a"];
        let disabled = "\t\"com.apple.siri.context.service\" => disabled\n\t\"com.apple.a\" => disabled\n";
        let idle = "PID\tStatus\tLabel\n-\t0\tcom.apple.siri.context.service\n-\t0\tcom.apple.a\n12\t0\tcom.apple.SpringBoard\n";
        assert_eq!(still_on(&labels, idle, disabled), ["com.apple.a"], "another loaded job is still stopped");
        let running = "PID\tStatus\tLabel\n77\t0\tcom.apple.siri.context.service\n12\t0\tcom.apple.SpringBoard\n";
        assert_eq!(still_on(&labels, running, disabled), ["com.apple.siri.context.service"], "running: stopped");
        let enabled = "\t\"com.apple.siri.context.service\" => enabled\n\t\"com.apple.a\" => disabled\n";
        assert_eq!(still_on(&labels, idle, enabled), labels, "not disabled yet: disabled");
        let r = profile_outcome(&labels, idle, &["com.apple.siri.context.service"], &[], disabled, false);
        assert_eq!(r, Applied { changed: 2, failed: vec![], not_loaded: vec![], already: 1, kept: vec![] });
    }

    /// `boot {profile: "slim"}` as it was when the profile became a table (#199): the same 74
    /// labels in the same order, then the six the 2026-12-04 research added and the four #2735's footprint ranking added and the three its cut column added, each written disabled before the boot. A change to the profile
    /// changes this pin on purpose, with its evidence in the table.
    const SLIM_AT_199: &str = "com.apple.PosterBoard com.apple.chronod com.apple.assistant_cdmd \
        com.apple.siriactionsd com.apple.siriinferenced com.apple.siriknowledged com.apple.sirittsd com.apple.siri.context.service \
        com.apple.corespeechd com.apple.voicebankingd com.apple.suggestd com.apple.textunderstandingd com.apple.generativeexperiencesd \
        com.apple.spotlightknowledged.updater com.apple.parsecd com.apple.photoanalysisd com.apple.mediaanalysisd com.apple.healthd \
        com.apple.homed com.apple.homeeventsd com.apple.fitnesscoachingd com.apple.fitnessintelligenced com.apple.appstored \
        com.apple.itunesstored com.apple.itunescloudd com.apple.amsengagementd com.apple.ap.adprivacyd com.apple.ap.promotedcontentd \
        com.apple.cloudd com.apple.email.maild com.apple.icloudmailagent com.apple.newsd com.apple.weatherd com.apple.passd \
        com.apple.financed com.apple.gamed com.apple.SafariBookmarksSyncAgent com.apple.followupd com.apple.remindd com.apple.routined \
        com.apple.geoanalyticsd com.apple.navd com.apple.peopled com.apple.sociallayerd com.apple.ScreenTimeAgent \
        com.apple.UsageTrackingAgent com.apple.FamilyControlsAgent com.apple.nanoregistrylaunchd com.apple.addressbooksyncd \
        com.apple.bulletindistributord com.apple.pairedsyncd com.apple.NPKCompanionAgent com.apple.companionappd com.apple.wcd \
        com.apple.brook.brookcompaniond com.apple.findmy.findmylocated com.apple.triald com.apple.mlhostd com.apple.jetpackassetd \
        com.apple.replicatord com.apple.diagnosticextensionsd com.apple.linkd com.apple.nanotimekitcompaniond com.apple.nanoprefsyncd.2 \
        com.apple.dataaccess.dataaccessd com.apple.Safari.passwordbreachd com.apple.activitysharingd com.apple.activityawardsd \
        com.apple.fitcore com.apple.StatusKitAgent com.apple.avatarsd com.apple.modelcatalogd com.apple.familynotification \
        com.apple.remotemanagementd com.apple.AppSSODaemon com.apple.GSSCred com.apple.finhealthd com.apple.healthcontentd \
        com.apple.ScreenTimeSettingsAgent com.apple.searchd com.apple.fileindexerd com.apple.accessibility.axassetsd \
        com.apple.amsaccountsd com.apple.mediaremoted com.apple.mobiletimerd com.apple.biomed";

    #[test]
    fn boot_with_the_slim_profile_is_unchanged() {
        let none = || -> Result<Shapers, String> { Err("unused".into()) };
        let plan = boot_plan(&json!({"profile": "slim"}), 1, false, none).expect("boot");
        let slim = plan.profile.expect("a profile");
        assert_eq!((slim.name, slim.disabled.join(" ")), ("slim", SLIM_AT_199.to_owned()));
        // What the boot of a shut-down device hands CoreSimulator (no earlier overrides): each disabled.
        let dir = sim_core::scratch::Scratch::new("simee-no-such");
        let missing = dir.join("no-such/disabled.plist");
        let jobs = boot_jobs_from(&missing, slim.disabled);
        assert_eq!(jobs.len(), 86);
        assert!(jobs.iter().zip(SLIM_AT_199.split(' ')).all(|((label, off), want)| label == want && *off));
        assert!(boot_plan(&json!({}), 1, false, none).expect("boot").profile.is_none(), "no profile unless named");
        assert_eq!(
            boot_plan(&json!({"profile": "lean"}), 1, false, none).expect_err("unknown"),
            "unknown profile `lean` (slim, automobile)"
        );
        // #871: AutoMobile's defaults are their own profile, booted the same way.
        let automobile = boot_plan(&json!({"profile": "automobile"}), 1, false, none).expect("boot").profile.expect("a profile");
        assert_eq!(automobile.name, "automobile");
        assert!(boot_jobs_from(&missing, automobile.disabled).iter().all(|(_, off)| *off));
    }

    #[test]
    fn the_table_drives_the_slim_profile() {
        let slim = profile("slim").expect("slim");
        let table: Vec<&str> = sim_trace::launchd_profiles::SLIM.iter().map(|j| j.label).collect();
        assert_eq!(slim.disabled, table, "the table's labels, in its order");
        // Every job a simee method reaches is on the keep list the table is checked against.
        for (method, jobs) in NEEDED_BY_METHODS {
            for job in *jobs {
                assert!(sim_trace::launchd_profiles::KEPT.iter().any(|k| k.label == *job), "`{method}` needs {job}: kept");
            }
        }
    }

    /// A device's launchctl as far as a profile uses it: `list`, `print-disabled system`,
    /// `disable`/`enable`/`bootout system/<label>`, with every call recorded.
    struct FakeLaunchctl {
        /// Loaded jobs: label → PID (None: loaded, not running).
        loaded: std::collections::BTreeMap<String, Option<i32>>,
        disabled: std::collections::BTreeMap<String, bool>,
        refuse: Vec<String>,
        calls: Vec<String>,
        /// The size of each batch run at once ([`Launchctl::run_all`]).
        batches: Vec<usize>,
    }

    impl Launchctl for FakeLaunchctl {
        fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
            FakeLaunchctl::run(self, args)
        }

        fn run_all(&mut self, calls: &[Vec<&str>]) -> Vec<Result<sim_coresim::ExecOutput, String>> {
            self.batches.push(calls.len());
            calls.iter().map(|args| FakeLaunchctl::run(self, args)).collect()
        }
    }

    impl FakeLaunchctl {
        fn new(loaded: &[&str]) -> Self {
            let loaded = loaded.iter().enumerate().map(|(i, l)| ((*l).to_owned(), Some(100 + i as i32))).collect();
            Self { loaded, disabled: Default::default(), refuse: Vec::new(), calls: Vec::new(), batches: Vec::new() }
        }

        fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
            self.calls.push(args.join(" "));
            let out = |stdout: String, stderr: &str| Ok(sim_coresim::ExecOutput { pid: 1, stdout, stderr: stderr.to_owned() });
            let label = args.get(1).and_then(|t| t.strip_prefix("system/")).unwrap_or_default().to_owned();
            match args[0] {
                "list" => {
                    let rows: String =
                        self.loaded.iter().map(|(l, pid)| format!("{}\t0\t{l}\n", pid.map_or("-".to_owned(), |p| p.to_string()))).collect();
                    out(format!("PID\tStatus\tLabel\n{rows}"), "")
                }
                "print-disabled" => {
                    let rows: String = self
                        .disabled
                        .iter()
                        .map(|(l, off)| format!("\t\t\"{l}\" => {}\n", if *off { "disabled" } else { "enabled" }))
                        .collect();
                    out(format!("\tdisabled services = {{\n{rows}\t}}\n"), "")
                }
                _ if self.refuse.contains(&label) => out(String::new(), "Could not find service in domain for system\n"),
                "disable" | "enable" => {
                    self.disabled.insert(label, args[0] == "disable");
                    out(String::new(), "")
                }
                "bootout" => {
                    self.loaded.remove(&label);
                    out(String::new(), "Boot-out failed: 5: Input/output error\n")
                }
                other => Err(format!("the fake launchctl has no `{other}`")),
            }
        }

        fn count(&self, verb: &str) -> usize {
            self.calls.iter().filter(|c| c.starts_with(&format!("{verb} "))).count()
        }
    }

    #[test]
    fn a_profile_applies_and_undoes_the_tables_jobs_through_launchctl() {
        let slim = profile("slim").expect("slim");
        // A fresh clone: every job of the table loaded and running, plus SpringBoard.
        let mut loaded = slim.disabled.to_vec();
        loaded.push("com.apple.SpringBoard");
        let mut lc = FakeLaunchctl::new(&loaded);
        let r = apply_jobs(slim.disabled, false, &mut lc).expect("applied").0;
        assert_eq!(r, Applied { changed: 86, failed: vec![], not_loaded: vec![], already: 0, kept: vec![] });
        assert_eq!((lc.count("disable"), lc.count("bootout"), lc.count("enable")), (86, 86, 0));
        assert!(lc.disabled.values().all(|off| *off) && lc.disabled.len() == 86);
        assert_eq!(lc.loaded.keys().collect::<Vec<_>>(), ["com.apple.SpringBoard"], "only the table's jobs were stopped");

        // Applied again on a later boot where nothing came back: two reads, no spawn per job.
        lc.calls.clear();
        let r = apply_jobs(slim.disabled, false, &mut lc).expect("again").0;
        assert_eq!((r.changed, r.already, r.failed.len()), (86, 86, 0));
        assert_eq!(lc.calls, ["list", "print-disabled system"]);

        // Undo enables each of the table's jobs (they run from the next boot) and stops none.
        lc.calls.clear();
        let r = apply_jobs(slim.disabled, true, &mut lc).expect("undone").0;
        assert_eq!(r.to_json(true), json!({"enabled": 86, "failed": [], "kept": []}));
        assert_eq!((lc.count("enable"), lc.count("disable"), lc.count("bootout")), (86, 0, 0));
        assert!(lc.disabled.values().all(|off| !*off));

        // A job launchctl refuses is reported, the rest still applied.
        let mut lc = FakeLaunchctl::new(&loaded);
        lc.refuse.push("com.apple.linkd".to_owned());
        let r = apply_jobs(slim.disabled, false, &mut lc).expect("applied").0;
        assert_eq!((r.changed, r.failed), (85, vec!["com.apple.linkd".to_owned()]));
    }

    #[test]
    fn a_profiles_changes_run_eight_at_a_time_each_batch_disabled_before_it_is_stopped() {
        let slim = profile("slim").expect("slim");
        let n = slim.disabled.len();
        let mut lc = FakeLaunchctl::new(slim.disabled);
        apply_jobs(slim.disabled, false, &mut lc).expect("applied");
        // 86 labels: 11 batches of disables and 11 of bootouts, never more than 8 at once.
        assert_eq!(lc.batches.iter().sum::<usize>(), 2 * n);
        assert!(lc.batches.iter().all(|b| (1..=LAUNCHCTL_POOL).contains(b)), "{:?}", lc.batches);
        assert_eq!(lc.batches.len(), 2 * n.div_ceil(LAUNCHCTL_POOL));
        // The reads stay single, and each batch's disables come before its bootouts.
        assert_eq!(&lc.calls[..2], ["list", "print-disabled system"]);
        let verbs: Vec<&str> = lc.calls[2..lc.calls.len() - 1].iter().map(|c| c.split(' ').next().unwrap_or_default()).collect();
        for (i, chunk) in verbs.chunks(2 * LAUNCHCTL_POOL).enumerate() {
            let k = chunk.len() / 2;
            assert!(chunk[..k].iter().all(|v| *v == "disable") && chunk[k..].iter().all(|v| *v == "bootout"), "batch {i}: {chunk:?}");
        }
        assert_eq!(lc.calls.last().map(String::as_str), Some("print-disabled system"));

        // Undo enables in batches too, and stops nothing.
        lc.batches.clear();
        apply_jobs(slim.disabled, true, &mut lc).expect("undone");
        assert_eq!(lc.batches.len(), n.div_ceil(LAUNCHCTL_POOL));
        assert!(lc.batches.iter().all(|b| (1..=LAUNCHCTL_POOL).contains(b)));
    }

    /// A scratch overrides file `disabled.plist` in a directory of its own (removed first).
    fn scratch_overrides(name: &str) -> (sim_core::scratch::Scratch, std::path::PathBuf) {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-{name}"));
        let path = dir.join("com.apple.CoreSimulator.SimDevice.Z").join("disabled.plist");
        (dir, path)
    }

    fn overrides(path: &Path) -> Vec<(String, bool)> {
        read_overrides(path).expect("readable")
    }

    #[test]
    fn create_on_ios_18_0_reports_the_preset_unapplied_and_writes_nothing() {
        let automobile = profile("automobile").expect("automobile");
        let (dir, path) = scratch_overrides("created-18-0");
        let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-18-0", automobile);
        assert_eq!(made["name"], "automobile");
        assert_eq!(made["applied"], false, "{made}");
        assert!(made.get("preset").is_none(), "{made}");
        assert!(made["reason"].as_str().is_some_and(|r| r.contains("iOS 18.0") && r.contains("boot")), "{made}");
        assert!(!path.exists(), "nothing written that launchd won't read");
        // iOS 26: written, as before.
        let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-26-2", automobile);
        assert_eq!(made["preset"], 3, "{made}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_on_an_unmeasured_runtime_writes_the_preset_and_says_it_is_unverified() {
        let automobile = profile("automobile").expect("automobile");
        for runtime in ["iOS-18-2", "iOS-17-5", "tvOS-18-0", "watchOS-11-0", "xrOS-2-0"] {
            let (dir, path) = scratch_overrides(&format!("created-{runtime}"));
            let made = created_profile_at(&path, &format!("com.apple.CoreSimulator.SimRuntime.{runtime}"), automobile);
            assert!(made["applied"].is_null() && made.get("applied").is_some(), "{runtime}: {made}");
            assert_eq!(made["preset"], 3, "{runtime}: {made}");
            assert!(made["reason"].as_str().is_some_and(|r| r.contains("measured") && r.contains("boot")), "{runtime}: {made}");
            assert!(path.exists(), "{runtime}: still written");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn two_concurrent_applies_keep_both_applied_entries() {
        let (slim, automobile) = (profile("slim").expect("slim"), profile("automobile").expect("automobile"));
        for round in 0..20 {
            let (dir, path) = scratch_overrides(&format!("concurrent-{round}"));
            let gate = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                for p in [slim, automobile] {
                    let (path, gate) = (&path, &gate);
                    s.spawn(move || {
                        gate.wait();
                        preset_disables(path, p.name, p.disabled).expect("applied");
                    });
                }
            });
            let ledger = read_ledger(&path.with_file_name(sim_core::launchd::LEDGER_FILE)).expect("ledger");
            let mut applied = ledger.applied.clone();
            applied.sort();
            assert_eq!(applied, ["automobile", "slim"], "round {round}");
            let all = overrides(&path);
            assert!(sim_core::launchd::all_disabled(&all, slim.disabled) && sim_core::launchd::all_disabled(&all, automobile.disabled));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_shut_down_undo_counts_only_what_it_changed() {
        let automobile = profile("automobile").expect("automobile");
        let (dir, path) = scratch_overrides("undo-count");
        // A device that never had a profile: nothing to change.
        let undone = undo_preset_at(&path, automobile).expect("undone");
        assert_eq!(undone["enabled"], 0, "{undone}");
        assert!(!path.exists(), "nothing written");
        // One label disabled by hand and recorded as applied, the rest never were.
        std::fs::write(&path, sim_core::launchd::render_entries(&[("com.apple.chronod".to_owned(), true)])).expect("write");
        let undone = undo_preset_at(&path, automobile).expect("undone");
        assert_eq!(undone["enabled"], 1, "{undone}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_print_disabled_read_records_unknown_priors_that_undo_leaves_alone() {
        let automobile = profile("automobile").expect("automobile");
        let (dir, path) = scratch_overrides("unread");
        let ledger = path.with_file_name(sim_core::launchd::LEDGER_FILE);
        std::fs::create_dir_all(ledger.parent().expect("dir")).expect("dir");
        // The owner had disabled chronod; the first read of what's disabled fails.
        let mut lc = FakeLaunchctl::new(&[]);
        lc.disabled.insert("com.apple.chronod".to_owned(), true);
        let mut failed_once = false;
        apply_recorded(&ledger, automobile, false, &mut |a: &[&str]| {
            if a[0] == "print-disabled" && !std::mem::replace(&mut failed_once, true) {
                return Err("spawn failed".to_owned());
            }
            lc.run(a)
        })
        .expect("applied");
        let record = read_ledger(&ledger).expect("ledger");
        assert_eq!(record.applied, ["automobile"]);
        assert!(record.prior.iter().all(|(_, p)| *p == sim_core::launchd::Prior::Unknown), "{:?}", record.prior);
        // A later apply with a good read doesn't turn them into guesses.
        apply_recorded(&ledger, automobile, false, &mut lc).expect("again");
        assert!(read_ledger(&ledger).expect("ledger").prior.iter().all(|(_, p)| *p == sim_core::launchd::Prior::Unknown));
        let r = apply_recorded(&ledger, automobile, true, &mut lc).expect("undone");
        assert_eq!(r.to_json(true)["enabled"], 0, "nothing was read, so nothing is enabled");
        assert_eq!(r.kept.len(), 3, "all three are left as they are");
        assert_eq!(lc.disabled.get("com.apple.chronod"), Some(&true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undoing_automobile_before_any_boot_restores_the_plist_from_before_it() {
        let automobile = profile("automobile").expect("automobile");
        let (dir, path) = scratch_overrides("undo-preset");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        // What was there before: an owner's override for chronod (enabled) and one of their own.
        let before = vec![("com.apple.chronod".to_owned(), false), ("com.apple.mine".to_owned(), true)];
        std::fs::write(&path, sim_core::launchd::render_entries(&before)).expect("write");
        assert_eq!(created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-26-2", automobile)["preset"], 3);
        let undone = undo_preset_at(&path, automobile).expect("undone");
        assert_eq!(undone["enabled"], 3, "{undone}");
        assert_eq!(overrides(&path), before, "the plist is the one from before the preset");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undoing_automobile_keeps_what_slim_still_disables() {
        let (slim, automobile) = (profile("slim").expect("slim"), profile("automobile").expect("automobile"));
        // Preset before a boot: slim, then automobile.
        let (dir, path) = scratch_overrides("undo-layered");
        preset_disables(&path, slim.name, slim.disabled).expect("slim");
        preset_disables(&path, automobile.name, automobile.disabled).expect("automobile");
        let undone = undo_preset_at(&path, automobile).expect("undone");
        assert_eq!(undone["kept"], json!(["com.apple.PosterBoard", "com.apple.chronod"]), "{undone}");
        let after = overrides(&path);
        assert!(sim_core::launchd::all_disabled(&after, slim.disabled), "slim's jobs stay off");
        assert!(!after.iter().any(|(l, _)| l == "com.apple.liveactivitiesd"), "automobile's own job is back to no override");

        // On a booted device, through launchctl, in the other order.
        let ledger = dir.join("booted").join(sim_core::launchd::LEDGER_FILE);
        std::fs::create_dir_all(ledger.parent().expect("dir")).expect("dir");
        let mut lc = FakeLaunchctl::new(&[]);
        apply_recorded(&ledger, automobile, false, &mut lc).expect("automobile");
        apply_recorded(&ledger, slim, false, &mut lc).expect("slim");
        lc.calls.clear();
        let r = apply_recorded(&ledger, automobile, true, &mut lc).expect("undone");
        assert_eq!(r.to_json(true), json!({"enabled": 1, "failed": [], "kept": ["com.apple.PosterBoard", "com.apple.chronod"]}));
        assert_eq!(lc.calls, ["enable system/com.apple.liveactivitiesd", "print-disabled system"]);
        assert_eq!(lc.disabled.get("com.apple.PosterBoard"), Some(&true), "slim still holds PosterBoard");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_string_profile_is_refused_on_create_and_boot() {
        let none = || -> Result<Shapers, String> { Err("unused".into()) };
        for bad in [json!({"profile": 3}), json!({"profile": true}), json!({"profile": ["slim"]})] {
            let e = boot_plan(&bad, 1, false, none).expect_err("refused");
            assert!(e.contains("`profile` must be a string"), "{e}");
            assert!(profile_param(&bad).is_err(), "{bad}");
        }
        assert_eq!(profile_param(&json!({})).expect("absent").map(|p| p.name), None);
        assert_eq!(profile_param(&json!({"profile": null})).expect("null").map(|p| p.name), None);
        assert_eq!(profile_param(&json!({"profile": "slim"})).expect("slim").map(|p| p.name), Some("slim"));
    }

    #[test]
    fn automobiles_binary_plist_is_read_and_its_overrides_kept() {
        use crate::prefs::plist::{Plist, encode};
        let automobile = profile("automobile").expect("automobile");
        let (dir, path) = scratch_overrides("binary");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        // As AutoMobile writes it after `simctl create`: PosterBoard off, binary.
        let bin =
            encode(&Plist::Dict(vec![("com.apple.PosterBoard".into(), Plist::Bool(true)), ("com.apple.x".into(), Plist::Bool(false))]))
                .expect("encode");
        std::fs::write(&path, &bin).expect("write");
        assert_eq!(overrides(&path), [("com.apple.PosterBoard".to_owned(), true), ("com.apple.x".to_owned(), false)]);
        assert_eq!(preset_disables(&path, automobile.name, automobile.disabled), Ok(2), "PosterBoard was off already");
        let after = overrides(&path);
        assert!(sim_core::launchd::all_disabled(&after, automobile.disabled));
        assert!(after.contains(&("com.apple.x".to_owned(), false)), "AutoMobile's other overrides kept");
        // The boot option's file and a held check read it too.
        std::fs::write(&path, &bin).expect("write");
        assert_eq!(boot_jobs_from(&path, &["com.apple.chronod"])[0], ("com.apple.PosterBoard".to_owned(), true));
        // A binary plist that isn't a dictionary of booleans is still refused, and left alone.
        let other = encode(&Plist::Dict(vec![("a".into(), Plist::String("x".into()))])).expect("encode");
        std::fs::write(&path, &other).expect("write");
        assert!(preset_disables(&path, automobile.name, automobile.disabled).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_ios_profile_names_are_the_ones_android_knows_of() {
        let names: Vec<&str> = PROFILES.iter().map(|p| p.name).collect();
        assert_eq!(names, sim_trace::launchd_profiles::IOS_PROFILES);
    }

    #[test]
    fn settle_rules_read_their_keys() {
        let none = || -> Result<Shapers, String> { Err("unused".into()) };
        let plan = boot_plan(&json!({"settle": true}), 1, false, none).expect("boot");
        assert_eq!(plan.settle, Some(crate::settle::Rule::default()), "foreground CPU by default");
        let p = json!({"settle": true, "settle_cpu_pct": 5.0, "settle_window_s": 20, "settle_foreground": false});
        let rule = boot_plan(&p, 1, false, none).expect("boot").settle.expect("settle");
        assert_eq!(rule, crate::settle::Rule { cpu_pct: 5.0, window: Duration::from_secs(20), foreground: false });
        let rule = settle_rule(&json!({"cpu_pct": 7.0, "window_s": 3, "foreground": false}), "").expect("settle");
        assert_eq!(rule, crate::settle::Rule { cpu_pct: 7.0, window: Duration::from_secs(3), foreground: false });
        assert!(settle_rule(&json!({"settle_foreground": false}), "").expect("settle").foreground, "settle's own keys have no prefix");
        // A mistyped option is refused, not silently replaced by the default.
        for bad in [
            json!({"settle": true, "settle_foreground": "true"}),
            json!({"settle": true, "settle_foreground": 1}),
            json!({"settle": true, "settle_cpu_pct": "5"}),
            json!({"settle": true, "settle_window_s": -1}),
        ] {
            assert!(boot_plan(&bad, 1, false, none).is_err(), "{bad}");
        }
        assert!(settle_rule(&json!({"foreground": "yes"}), "").is_err());
    }

    #[test]
    fn a_settle_result_reports_background_and_foreground_cpu() {
        let mut settler = crate::settle::Settler::new(crate::settle::Rule::default());
        let tree = |total_s, background_s| crate::settle::Tree {
            cpu: [(1, crate::settle::Cpu { total_s, background_s })].into(),
            springboard: true,
        };
        settler.push(0.0, tree(0.0, 0.0));
        settler.push(10.0, tree(3.0, 2.0));
        let mut r = json!({});
        put_load(&mut r, &settler);
        assert_eq!(
            r,
            json!({"procs": 1, "cpu_pct": 30.0, "background_cpu_pct": 20.0, "foreground_cpu_pct": 10.0, "cpu_s": 3.0,
                   "background_cpu_s": 2.0})
        );
        let rule = crate::settle::Rule { foreground: true, ..Default::default() };
        assert_eq!(
            not_settled(&settler, rule, Duration::from_secs(60)),
            "device did not settle within 60s (10 % of a core in the foreground over the last 10s)"
        );
        assert_eq!(
            not_settled(&settler, crate::settle::Rule { foreground: false, ..Default::default() }, Duration::from_secs(60)),
            "device did not settle within 60s (30 % of a core over the last 10s)"
        );
    }

    #[test]
    fn a_missing_udid_is_reported_as_typed() {
        let lower = "0000aaaa-bbbb-cccc-dddd-eeeeffff0000";
        let upper = lower.to_ascii_uppercase();
        let missing = || format!("no device matches `{upper}`");
        assert_eq!(as_typed(missing(), &json!({"device": lower})), format!("no device matches `{lower}`"));
        assert_eq!(as_typed(missing(), &json!({"device": upper})), missing());
        assert_eq!(as_typed("other".into(), &json!({"device": "booted"})), "other");
        assert_eq!(as_typed(missing(), &json!({})), missing());
    }

    #[test]
    fn a_pid_must_be_an_integer_and_excludes_bundle_id() {
        let tree = [10, 20];
        assert_eq!(app_pid(&tree, &json!({"pid": 20})), Ok(20));
        assert_eq!(app_pid(&tree, &json!({"pid": "20"})), Err("pid must be an integer".into()));
        assert_eq!(app_pid(&tree, &json!({"pid": 2.5})), Err("pid must be an integer".into()));
        assert_eq!(app_pid(&tree, &json!({"bundle_id": "a.b", "pid": "x"})), Err("pid must be an integer".into()));
        assert_eq!(app_pid(&tree, &json!({"bundle_id": "a.b", "pid": 20})), Err("give `bundle_id` or `pid`, not both".into()));
        assert_eq!(app_pid(&tree, &json!({})), Err("give `bundle_id` or `pid`".into()));
    }
}
