//! `tooling_install` (#2374): installing what a device needs and the SDK lacks, from an API
//! call: an Android system image (by API level, tag and ABI), platform-tools and simee's renderer.
//!
//! `tooling_stage` only updates packages that are installed; this is the first install. Each item
//! goes through the policy's `download` class like a stage (a pin or `never` refuses, `ask` needs
//! `confirm: true`, `auto` only for a revision the lock names) and the free-space check, and a
//! package the SDK already has is `have`, never fetched again. Progress goes to the call's hooks.

use std::path::Path;

use emu_sdk::license::{self, Consent, Terms};
use emu_sdk::{Download, Host, Sdk};
use serde_json::{Value, json};
use sim_apple_tooling::tooling_apply::{self, Gate};
use sim_core::tooling_policy::{Action, Class};

use super::change::{Rules, ask_fields, result};
use super::policy::RENDERER_ID;
use crate::params::{opt_bool, str_param};
use crate::progress::{call_canceled, call_step};

/// The item name for the system image `api`, `tag` and `abi` name.
pub const IMAGE: &str = "system-image";
const PLATFORM_TOOLS: &str = emu_sdk::adb::PACKAGE;
const DEFAULT_TAG: &str = "google_apis";

/// The ABI of the images this host boots: arm64 on Apple silicon and arm64 Linux, x86_64 else.
pub const fn host_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" }
}

/// `tooling_install`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOptions {
    /// What to install: [`IMAGE`], `platform-tools`, `simee-renderer`.
    pub items: Vec<String>,
    /// The system image: API level (`36`, or `android-36`), tag and ABI.
    pub api: Option<String>,
    pub tag: String,
    pub abi: String,
    pub channel: &'static str,
    pub confirm: bool,
    pub dry_run: bool,
    /// `accept_android_sdk_license`: the caller accepts the license of what is downloaded (#3029).
    pub accept_license: bool,
}

pub fn options(p: &Value) -> Result<InstallOptions, String> {
    match str_param(p, "platform") {
        Some("ios") => {
            return Err("tooling_install installs Android's packages; an iOS runtime is `tooling_stage` then `tooling_apply` with \
                        `platform: ios`"
                .into());
        }
        Some(other) if other != "android" => return Err(format!("tooling_install installs Android's packages; '{other}' has none")),
        _ => {}
    }
    let api = match p.get("api") {
        None | Some(Value::Null) => None,
        Some(Value::String(a)) => Some(a.trim_start_matches("android-").to_owned()).filter(|a| !a.is_empty()),
        Some(Value::Number(n)) if n.is_u64() => Some(n.to_string()),
        Some(other) => return Err(format!("`api` is an API level such as 36 (a number or a string), not {other}")),
    };
    if let Some(a) = &api
        && !a.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(format!("`api` is an API level such as 36 (or 36.1, 36-ext17), not '{a}'"));
    }
    let tag = word(p, "tag", DEFAULT_TAG)?;
    let abi = word(p, "abi", host_abi())?;
    let items = match super::change::items_param(p)? {
        Some(items) => items,
        // Everything a first boot needs; the image only when one is asked for.
        None => {
            let mut v = Vec::new();
            if api.is_some() {
                v.push(IMAGE.to_owned());
            }
            v.push(PLATFORM_TOOLS.to_owned());
            v.push(RENDERER_ID.to_owned());
            v
        }
    };
    for i in &items {
        if ![IMAGE, PLATFORM_TOOLS, RENDERER_ID].contains(&i.as_str()) {
            return Err(format!(
                "can't install '{i}': `items` are `{IMAGE}` (with `api`), `{PLATFORM_TOOLS}` and `{RENDERER_ID}`; the SDK's own `emulator` is sdkmanager's"
            ));
        }
    }
    if items.iter().any(|i| i == IMAGE) && api.is_none() {
        return Err("a system image needs `api` (the API level, such as 36); `tag` defaults to google_apis and `abi` to this host's".into());
    }
    let channel = match str_param(p, "channel") {
        Some(c) => emu_sdk::update::parse_channel(c).map_err(|e| e.to_string())?,
        None => "stable",
    };
    Ok(InstallOptions {
        items,
        api,
        tag,
        abi,
        channel,
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        dry_run: opt_bool(p, "dry_run")?.unwrap_or(false),
        accept_license: opt_bool(p, "accept_android_sdk_license")?.unwrap_or(false),
    })
}

/// A string parameter that names a package path part (`tag`, `abi`): letters, digits, `_`, `-`, `.`.
fn word(p: &Value, key: &str, default: &str) -> Result<String, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default.to_owned()),
        Some(Value::String(v)) if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) => {
            Ok(v.clone())
        }
        Some(other) => Err(format!("`{key}` is a name such as {default}, not {other}")),
    }
}

/// How an item is installed once its archive is known.
#[derive(Clone, Debug)]
pub enum How {
    /// `Sdk::install`.
    Package,
    /// simee's pinned adb where Google ships none (`Sdk::install_adb`).
    Adb(emu_sdk::adb::Pin),
    /// `Sdk::install_renderer`.
    Renderer,
}

/// What resolving an item finds: its archive and how it installs, or nothing for this host.
pub type Resolved = Result<Option<(Download, How)>, String>;

/// What a call reads from the host and runs on it, so tests give it fakes.
pub struct InstallView<'a> {
    pub sdk: &'a Sdk,
    pub state: &'a Path,
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    pub minute: Option<u32>,
    /// Whether the SDK already has the item (the package's install directory, or any renderer).
    pub have: &'a dyn Fn(&str, &InstallOptions) -> Option<String>,
    /// The archive to fetch for an item: `Ok(None)` when none exists for this host.
    pub resolve: &'a dyn Fn(&str, &InstallOptions) -> Resolved,
    /// The license an archive is under.
    pub terms: &'a dyn Fn(&Download) -> Terms,
    /// Whether `SIMEE_ACCEPT_ANDROID_SDK_LICENSE` says yes.
    pub env_accepts: bool,
}

/// The license gate of a download (#3029), shared by `tooling_install` and `tooling_stage`: how it
/// was accepted, or the `needs_license` result naming the license and the next action. A person is
/// never asked here (an API call has no terminal): the CLI asks and repeats the call.
pub(super) fn license_check(
    root: &Path,
    t: &Terms,
    accept: bool,
    env: bool,
    id: &str,
    package: &str,
    rev: &str,
) -> Result<license::Via, Value> {
    let mut consent = Consent { flag: accept, env, how: "`accept_android_sdk_license: true`", ask: None };
    license::require(root, t, &mut consent).map_err(|e| {
        result(
            id,
            "needs_license",
            json!({"reason": e.to_string(), "package": package, "revision": rev, "license": {"id": t.id, "name": t.name, "url": t.url}}),
        )
    })
}

/// The result of an item the SDK already has.
fn have(id: &str, what: String) -> Value {
    result(id, "have", json!({"reason": format!("already installed ({what})")}))
}

pub fn run(h: &InstallView, o: &InstallOptions) -> Result<Value, String> {
    let rules = Rules::read(h.state);
    let total = o.items.len() as u64;
    let mut results = Vec::new();
    for (n, item) in o.items.iter().enumerate() {
        if call_canceled() {
            results.push(result(item, "canceled", json!({"reason": "the call was canceled before it started this item"})));
            continue;
        }
        call_step("installing", n as u64, total, format!("{item}: checking"));
        results.push(install_one(h, o, &rules, item, (n as u64, total)));
    }
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let mut out = json!({
        "platform": "android",
        "method": "tooling_install",
        "done": count("installed"),
        "needs_confirmation": count("needs_confirmation") > 0,
        "needs_license": count("needs_license") > 0,
        "results": results,
    });
    if count("needs_confirmation") > 0 {
        out["note"] =
            json!("nothing was installed for the items that need confirmation: ask a person, then repeat the call with `confirm: true`");
    }
    if count("needs_license") > 0 {
        out["license_note"] = json!(
            "nothing was downloaded for the items that need a license: read it at the URL each names, then repeat the call with \
             `accept_android_sdk_license: true` (or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 where simee runs)"
        );
    }
    if let Some(p) = &rules.problem {
        out["policy_note"] = json!(p);
    }
    Ok(out)
}

fn install_one(h: &InstallView, o: &InstallOptions, rules: &Rules, item: &str, step: (u64, u64)) -> Value {
    if let Some(what) = (h.have)(item, o) {
        return have(item, what);
    }
    let (d, how) = match (h.resolve)(item, o) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return result(
                item,
                "skipped",
                json!({"reason": format!("Google publishes no {item} for {} and simee has no build of its own for it", Host::current())}),
            );
        }
        Err(e) => return result(item, "failed", json!({"reason": e})),
    };
    // The policy's id for a package is its SDK path (what `tooling_inventory` reports).
    let id = if item == IMAGE { d.path.as_str() } else { item };
    let rev = d.revision.to_string();
    let info = json!({"package": d.path, "revision": rev, "channel": d.channel, "archive_bytes": d.size});
    let action = Action { class: Class::Download, id, revision: Some(&rev), in_use: None, unreferenced: false };
    match tooling_apply::gate(rules.decide(h.minute, &action), o.confirm) {
        Gate::Refused(why) => return result(item, "refused", json!({"reason": why, "package": d.path, "revision": rev})),
        // A dry run installs nothing, so it has nobody to ask: it reports what would run.
        Gate::NeedsPerson(_) if o.dry_run => {}
        Gate::NeedsPerson(why) => {
            let mut fields = ask_fields(why, info);
            fields["would"] = json!(format!("download {} and install {} into the SDK", tooling_apply::size(d.size), d.path));
            return result(item, "needs_confirmation", fields);
        }
        Gate::Go { .. } => {}
    }
    // The pinned adb simee builds is not a Google package: no Google license covers it.
    let terms = (!matches!(how, How::Adb(_))).then(|| (h.terms)(&d));
    let need = tooling_apply::space_needed(d.size);
    if let Err(why) = tooling_apply::check_space((h.free)(h.sdk.root()), need, &format!("{} r{rev}", d.path)) {
        return result(item, "refused", json!({"reason": why, "package": d.path, "revision": rev, "space_needed": need}));
    }
    if o.dry_run {
        let mut fields = json!({"package": d.path, "revision": rev, "archive_bytes": d.size, "url": d.url});
        if let Some(t) = &terms {
            fields["license"] = json!(t.line());
        }
        return result(item, "would_install", fields);
    }
    // The license comes before the first byte: a refusal names it and the next action. A person is
    // never asked here (there is no terminal on an API call), the CLI asks and repeats the call.
    let mut via = None;
    if let Some(t) = &terms {
        match license_check(h.sdk.root(), t, o.accept_license, h.env_accepts, item, &d.path, &rev) {
            Ok(v) => via = Some(v),
            Err(refused) => return refused,
        }
    }
    // The SDK root is made on the first write, not for a dry run or a refusal.
    if let Err(e) = std::fs::create_dir_all(h.sdk.root()) {
        return result(item, "failed", json!({"reason": format!("can't create {}: {e}", h.sdk.root().display()), "revision": rev}));
    }
    let mut sdk = h.sdk.clone();
    let name = item.to_owned();
    sdk.hooks = emu_sdk::Hooks {
        canceled: Some(std::sync::Arc::new(call_canceled)),
        progress: Some(std::sync::Arc::new(move |m| call_step("installing", step.0, step.1, format!("{name}: {m}")))),
    };
    if let (Some(t), Some(v)) = (&terms, via) {
        call_step("installing", step.0, step.1, format!("{item}: license {} (accepted: {})", t.line(), v.name()));
    }
    // The download can take minutes: a package that appeared meanwhile is `have`, never replaced.
    let installed = match &how {
        How::Package => sdk.install_new(&d),
        How::Adb(pin) => sdk.install_adb_new(&d, pin),
        How::Renderer => sdk.install_renderer_new(&d, || (h.have)(item, o).is_some()).map(|i| i.map(|i| i.dir)),
    };
    match installed {
        Ok(None) => have(item, (h.have)(item, o).unwrap_or_else(|| d.path.clone())),
        Ok(Some(dir)) => result(
            item,
            "installed",
            json!({"package": d.path, "revision": rev, "dir": dir, "bytes": d.size,
                   "license": terms.as_ref().map(|t| json!({"id": t.id, "name": t.name, "url": t.url, "accepted": via.map(license::Via::name)})),
                   "next": if item == IMAGE { "`create` with `system_image` makes a device on it" } else { "ready" }}),
        ),
        Err(emu_sdk::Error::Canceled) => {
            result(item, "canceled", json!({"reason": "canceled while installing; a partial download is kept to resume", "revision": rev}))
        }
        Err(e) => result(item, "failed", json!({"reason": e.to_string(), "package": d.path, "revision": rev})),
    }
}

/// The host's real lookups: what the SDK has, and which archive Google (or simee) publishes.
pub fn host_have(sdk: &Sdk, item: &str, o: &InstallOptions) -> Option<String> {
    let root = sdk.root();
    match item {
        IMAGE => {
            let image = emu_sdk::system_image_path(o.api.as_deref()?, &o.tag, &o.abi);
            sdk.is_installed(&emu_sdk::install_dir(&image)).then_some(image)
        }
        PLATFORM_TOOLS => sdk.is_installed(&emu_sdk::install_dir(PLATFORM_TOOLS)).then(|| "platform-tools".to_owned()),
        _ => emu_sdk::renderer::choose_lenient(root).map(|c| c.lib64.display().to_string()),
    }
}

/// The license `d` is under, from the manifest it was resolved from.
pub fn host_terms(sdk: &Sdk, d: &Download) -> Terms {
    sdk.terms_of(d)
}

pub fn host_resolve(sdk: &Sdk, item: &str, o: &InstallOptions) -> Resolved {
    let host = Host::current();
    let e = |e: emu_sdk::Error| e.to_string();
    match item {
        IMAGE => {
            let api = o.api.as_deref().ok_or("a system image needs `api`")?;
            let channels = emu_sdk::channels_up_to(o.channel).unwrap_or(&emu_sdk::CHANNELS[..1]);
            sdk.find_system_image_in(api, &o.tag, &o.abi, host, channels)
                .map(|d| Some((d, How::Package)))
                .map_err(|err| format!("{err} (`emu -list-images -tag {}` shows what is published for this host)", o.tag))
        }
        PLATFORM_TOOLS => {
            let pin = emu_sdk::adb::pin().map_err(e)?;
            let manifest = sdk.manifest(&emu_sdk::repository_url()).map_err(e)?;
            match emu_sdk::adb::resolve(&manifest, host, pin.as_ref(), &emu_sdk::adb::base_url()) {
                Ok(d) => {
                    let simees = pin.filter(|p| emu_sdk::adb::builds_for(host) && d.url.ends_with(&p.asset));
                    Ok(Some((d, simees.map_or(How::Package, How::Adb))))
                }
                Err(emu_sdk::Error::NoArchive(..)) => Ok(None),
                Err(err) => Err(err.to_string()),
            }
        }
        _ => {
            if emu_sdk::renderer::sdk_arch_mismatch(sdk.root()).is_some() {
                return Ok(None);
            }
            match sdk.manifest(&emu_sdk::repository_url()).and_then(|m| m.resolve(emu_sdk::renderer::PACKAGE, emu_sdk::renderer::host())) {
                Ok(d) => Ok(Some((d, How::Renderer))),
                Err(emu_sdk::Error::NoArchive(..)) => Ok(None),
                Err(err) => Err(err.to_string()),
            }
        }
    }
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
