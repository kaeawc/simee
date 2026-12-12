//! `simee tooling ...`: the `tooling_*` methods (docs/api.md, #834). `list` is
//! `tooling_inventory`: one line an item (kind, id, revision, size, use, references), then the AVD
//! homes scanned and the total.

use std::io::Write;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::license_cli as license;

#[derive(Subcommand)]
pub enum ToolingCmd {
    /// What the host's tools take: Android's system images, simee's renderer, the SDK's own
    /// emulator package (listed, never managed), platform-tools, .downloads, and in every known AVD
    /// home its AVDs, orphan .avd directories and goldens; on macOS also the Xcodes, simulator
    /// runtimes, devices in every known device set, and SDKs paired with a runtime that isn't
    /// installed. Each with its size, what references it and whether a running device uses it.
    /// Changes nothing.
    List(ListArgs),
    /// Which installed Android packages (system images, platform-tools, simee's renderer) have a
    /// newer revision in Google's SDK manifests. Compares each with the newest in the channel it
    /// was installed from, never offers a downgrade, and says how old the manifests are. Reads
    /// the day's manifest cache (fetching a manifest older than that, never an archive) and
    /// changes nothing else. `simee serve` runs one a day and reports only. On macOS also each
    /// Xcode and simulator runtime against what `xcodes` lists, and each SDK's runtime pairing.
    Check(CheckArgs),
    /// The approval policy for tooling updates and cleanup: per class (download, apply, delete)
    /// `ask` (a person says yes), `auto` (no prompt, and only with a lock file naming the exact
    /// revisions: without one it still asks) or `never`. With no flags it prints the policy, what
    /// each class does now, the lock's drift from what is installed, and the pins.
    Policy(PolicyArgs),
    /// Hold an installed package back from updates and cleanup (a system image's id,
    /// `platform-tools`, `simee-renderer`); `--unpin` releases it; with no item, lists the pins.
    Pin(PinArgs),
    /// Which Xcode simee uses, and simee's own pin for it (macOS). With no path it prints the pin,
    /// the Xcode in use and why, and the installed Xcodes. A path (an Xcode app or its
    /// `Contents/Developer`) pins it: simee and every process it starts use that Xcode through
    /// `DEVELOPER_DIR`, with no `sudo` and no change to `xcode-select`. An explicit `DEVELOPER_DIR`
    /// still wins. `--unpin` releases the pin.
    Xcode(XcodeArgs),
    /// Install what the SDK lacks, from nothing: a system image (`--api 36`, with `--tag` and
    /// `--abi` defaulting to google_apis and this host's), platform-tools and the renderer. What
    /// is installed is left alone (`stage` and `apply` update it). Goes through the policy's
    /// download class like `stage`, and refuses when the SDK's volume lacks room.
    Install(InstallArgs),
    /// Download and unpack the newest revision of installed packages that have an update (see
    /// `check`), beside the SDK: the installed package isn't touched. Goes through the policy's
    /// download class: `ask` prompts (`--yes` answers it), a pin or `never` refuses, and it refuses
    /// with the numbers when the SDK's volume lacks room. A complete stage is reused and a
    /// partial download resumes.
    Stage(StageArgs),
    /// Switch staged packages in. The installed copy is kept as the package's one rollback copy
    /// (until the next good apply, or 7 days). Never a downgrade. Refused while a running device
    /// uses the package, unless `--when idle`, which waits for it. Goes through the policy's apply
    /// class. Naming `simee-renderer` fetches and switches the renderer in one step.
    Apply(ApplyArgs),
    /// Restore a package's rollback copy: the revision before the last apply comes back, and the
    /// installed one becomes the rollback copy. Same policy and in-use checks as `apply`.
    Rollback(RollbackArgs),
    /// Clean up the Android SDK in two steps. With no `--plan-token` it plans and deletes nothing:
    /// the candidates (unused system images, old renderer revisions, rollback copies past 7 days,
    /// stale partial downloads and stages, goldens of a missing image; `--compact` adds holes
    /// punched in idle images), what is kept and why, and a plan token. `clean --plan-token T`
    /// runs that reviewed plan and no other, checking each item again right before it is touched,
    /// and asks first (`--yes` answers). Devices (AVDs) go only by name
    /// (`--device`), or all at once with `--all-devices --yes-all-devices`. `--platform ios` plans
    /// simulator disk instead: the caches of devices that aren't running and runtimes nothing needs.
    Clean(CleanArgs),
    /// Set up Apple's tools on macOS with the user's own installers (nothing is bundled): plans
    /// from what is here (Homebrew, xcodes, aria2, each Xcode's license and first launch, the
    /// runtimes its SDKs are paired with), prints every command it would run and every license it
    /// would accept, and asks once. Your yes runs the whole plan without further prompts: Homebrew's
    /// installer and `brew install xcodes aria2` when an Xcode is to be installed, `xcodes install`,
    /// `sudo xcodebuild -license accept` and `-runFirstLaunch`, `xcodebuild -downloadPlatform`.
    /// A sudo password or an Apple ID sign-in stops the run and names the command for your
    /// terminal; run it, then `setup` again finishes the plan.
    Setup(SetupArgs),
}

/// `simee tooling setup`'s arguments.
#[derive(clap::Args)]
pub struct SetupArgs {
    /// The Xcode release to set up (`26.4`); default: the one simee uses, or the newest installed.
    #[arg(long)]
    pub xcode: Option<String>,
    /// A simulator runtime to have paired with it: iOS (default), watchOS, tvOS, visionOS; repeat for more.
    #[arg(long = "runtime")]
    pub runtimes: Vec<String>,
    /// Also point xcode-select at that Xcode (sudo).
    #[arg(long)]
    pub select: bool,
    /// Only print the plan and its token (with `--json`, the plan as JSON).
    #[arg(long, conflicts_with = "plan_token")]
    pub plan: bool,
    /// Run the plan this token came from without asking (a plan you reviewed, with the same flags).
    #[arg(long)]
    pub plan_token: Option<String>,
    /// JSON output; only with `--plan` or `--plan-token`, so a yes is never asked for a plan not shown.
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling clean`'s arguments.
#[derive(clap::Args)]
pub struct CleanArgs {
    /// `ios`: simulator device caches (`Library/Caches` and `tmp` in each app) and runtimes nothing
    /// needs, instead of the Android SDK. Not with `--compact` or the device flags.
    #[arg(long)]
    pub platform: Option<String>,
    /// Also plan holes punched in the zero runs of idle images (reads every image once).
    #[arg(long)]
    pub compact: bool,
    /// Offer partial downloads and unapplied stages this old (default 14); with a value, unused
    /// images and devices too only when they are this old.
    #[arg(long)]
    pub older_than_days: Option<u64>,
    /// List AVDs and orphan directories with files in them as candidates (deleted only by name).
    #[arg(long)]
    pub include_devices: bool,
    /// Run the plan this token came from (the same flags as the plan).
    #[arg(long)]
    pub plan_token: Option<String>,
    /// Run only these candidates of the plan (ids or paths); default: all but devices.
    #[arg(long = "only")]
    pub only: Vec<String>,
    /// Delete this device (an AVD); repeat for more. Implies `--include-devices`.
    #[arg(long = "device")]
    pub devices: Vec<String>,
    /// Delete every device the plan lists. Implies `--include-devices`; asks once more.
    #[arg(long)]
    pub all_devices: bool,
    /// Answer the policy's prompt: a person already agreed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Answer the bulk device prompt too (with `--all-devices`).
    #[arg(long)]
    pub yes_all_devices: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling install`'s arguments.
#[derive(clap::Args)]
pub struct InstallArgs {
    /// What to install: `system-image` (needs `--api`), `platform-tools`, `simee-renderer`;
    /// default: all three with `--api`, the last two without.
    pub items: Vec<String>,
    /// The system image's API level, such as 36.
    #[arg(long)]
    pub api: Option<String>,
    /// The system image's tag (default google_apis).
    #[arg(long)]
    pub tag: Option<String>,
    /// The system image's ABI (default: this host's).
    #[arg(long)]
    pub abi: Option<String>,
    /// The channel to take the image from: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// Say what would be downloaded and change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Answer the policy's prompt: a person already agreed. It does not accept a license.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Accept the license of what is downloaded (the Android Software Development Kit License for
    /// most packages). A run with no terminal, or with --yes, downloads nothing without it.
    /// `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` does the same.
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling stage`'s arguments.
#[derive(clap::Args)]
pub struct StageArgs {
    /// Packages to stage (as `list` shows them); default: every one with an update.
    pub items: Vec<String>,
    /// The channel to follow for a package simee didn't install: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// `android` (default): SDK packages. `ios`: simulator runtimes, named by build (`ios:24B8118`).
    #[arg(long, value_parser = ["android", "ios"], default_value = "android")]
    pub platform: String,
    /// Answer the policy's prompt: a person already agreed. It does not accept a license.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Android: accept the license of what is downloaded (see `tooling install`).
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling apply`'s arguments.
#[derive(clap::Args)]
pub struct ApplyArgs {
    /// Packages to apply; default: every staged one.
    pub items: Vec<String>,
    /// `now` (default): refuse a package a running device uses. `idle`: wait for those devices to stop.
    #[arg(long, value_parser = ["now", "idle"])]
    pub when: Option<String>,
    /// How long `--when idle` waits, in seconds (default 3600, at most a day).
    #[arg(long)]
    pub wait_secs: Option<u64>,
    /// `android` (default): SDK packages. `ios`: staged simulator runtimes (`ios:24B8118`).
    #[arg(long, value_parser = ["android", "ios"], default_value = "android")]
    pub platform: String,
    /// iOS: skip building the new runtime's dyld shared cache after the add.
    #[arg(long)]
    pub no_prewarm: bool,
    /// Answer the policy's prompt: a person already agreed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling rollback`'s arguments.
#[derive(clap::Args)]
pub struct RollbackArgs {
    /// The package to roll back (as `list` shows it).
    pub item: String,
    #[arg(long, value_parser = ["now", "idle"])]
    pub when: Option<String>,
    #[arg(long)]
    pub wait_secs: Option<u64>,
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling check`'s arguments.
#[derive(clap::Args)]
pub struct CheckArgs {
    /// The channel to follow for a package simee didn't install: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// Fetch every manifest again instead of using the day's cache.
    #[arg(long, conflicts_with = "offline")]
    pub refresh: bool,
    /// Read the cached manifests only: no network.
    #[arg(long)]
    pub offline: bool,
    /// Only android or ios (default: both; ios only on macOS).
    #[arg(long)]
    pub platform: Option<String>,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling policy`'s arguments.
#[derive(clap::Args)]
pub struct PolicyArgs {
    /// ask, auto or never.
    #[arg(long)]
    pub download: Option<String>,
    #[arg(long)]
    pub apply: Option<String>,
    #[arg(long)]
    pub delete: Option<String>,
    /// The maintenance window for an automatic apply, HH:MM-HH:MM local time; `none` clears it.
    #[arg(long)]
    pub window: Option<String>,
    /// Use this lock file instead of the default one in the state directory.
    #[arg(long)]
    pub lock: Option<String>,
    /// Write the lock file from what is installed now (never over an existing one).
    #[arg(long)]
    pub snapshot_lock: bool,
    /// Don't ask before setting a class to `auto`.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling pin`'s arguments.
#[derive(clap::Args)]
pub struct PinArgs {
    pub item: Option<String>,
    #[arg(long)]
    pub unpin: bool,
    /// Don't ask before unpinning.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling xcode`'s arguments.
#[derive(clap::Args)]
pub struct XcodeArgs {
    /// The Xcode app (`/Applications/Xcode-26.6.app`) or its `Contents/Developer` to pin.
    pub path: Option<String>,
    /// Release the pin.
    #[arg(long, conflicts_with = "path")]
    pub unpin: bool,
    #[arg(long)]
    pub json: bool,
}

/// Asks a person a yes/no question; `None` when nobody can be asked (stdin isn't a terminal).
pub type Ask<'a> = &'a mut dyn FnMut(&str) -> Result<Option<bool>>;

/// `simee tooling list`'s arguments.
#[derive(clap::Args)]
pub struct ListArgs {
    /// Only this kind: system_image, renderer, ffmpeg, sdk_emulator, platform_tools, downloads, avd,
    /// orphan_avd_dir, golden, xcode, sim_runtime, sim_device.
    #[arg(long)]
    pub kind: Option<String>,
    /// Only android or ios (default: both; ios only on macOS).
    #[arg(long)]
    pub platform: Option<String>,
    /// Skip the size walk (faster on a large SDK).
    #[arg(long)]
    pub no_sizes: bool,
    /// List the AVD homes recorded earlier that are gone (by default they fold into one count).
    #[arg(long)]
    pub missing: bool,
    #[arg(long)]
    pub json: bool,
}

pub fn run(command: ToolingCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    match command {
        ToolingCmd::Policy(a) => policy(a, call, out, ask)?,
        ToolingCmd::Check(CheckArgs { channel, refresh, offline, platform, json }) => {
            let mut params = json!({"channel": channel, "refresh": refresh, "offline": offline});
            if let Some(p) = platform {
                params["platform"] = json!(p);
            }
            let r = call("tooling_check", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if r["platform"] == "ios" {
                print_apple_check(&r, out)?;
            } else {
                print_check(&r, out)?;
                if r["apple"].is_object() {
                    print_apple_check(&r["apple"], out)?;
                }
            }
        }
        ToolingCmd::Pin(PinArgs { item, unpin, yes, json }) => {
            if unpin && !yes {
                let what = item.as_deref().unwrap_or("it");
                agree(ask, &format!("Unpin {what}? Updates and cleanup can then reach it."), "unpinning")?;
            }
            let r = call("tooling_pin", json!({"item": item, "unpin": unpin}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                match (item, r["changed"].as_bool()) {
                    (Some(i), Some(true)) => writeln!(out, "{} {i}", if unpin { "unpinned" } else { "pinned" })?,
                    (Some(i), _) => writeln!(out, "{i} was already {}", if unpin { "not pinned" } else { "pinned" })?,
                    (None, _) => {}
                }
                print_pins(&r["pins"], out)?;
            }
        }
        ToolingCmd::Xcode(XcodeArgs { path, unpin, json }) => {
            let r = call("tooling_xcode", json!({"developer_dir": path, "unpin": unpin}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                print_xcode(&r, path.is_some() || unpin, out)?;
            }
        }
        ToolingCmd::Install(InstallArgs { items, api, tag, abi, channel, dry_run, yes, accept_android_sdk_license, json }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "api": api, "tag": tag, "abi": abi, "channel": channel, "dry_run": dry_run});
            license::param(&mut params, accept_android_sdk_license);
            change("tooling_install", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Stage(StageArgs { items, channel, platform, yes, accept_android_sdk_license, json }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "channel": channel});
            if platform == "ios" {
                params["platform"] = json!("ios");
            } else {
                license::param(&mut params, accept_android_sdk_license);
            }
            change("tooling_stage", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Apply(ApplyArgs { items, when, wait_secs, platform, no_prewarm, yes, json }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "when": when, "wait_secs": wait_secs});
            if platform == "ios" {
                params["platform"] = json!("ios");
                if no_prewarm {
                    params["prewarm"] = json!(false);
                }
            } else if no_prewarm {
                return Err(anyhow::anyhow!("--no-prewarm is for iOS runtimes: add --platform ios"));
            }
            change("tooling_apply", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Rollback(RollbackArgs { item, when, wait_secs, yes, json }) => {
            change("tooling_rollback", json!({"item": item, "when": when, "wait_secs": wait_secs}), yes, json, call, out, ask)?;
        }
        ToolingCmd::Clean(a) => clean(a, call, out, ask)?,
        ToolingCmd::Setup(a) => setup(a, call, out, ask)?,
        ToolingCmd::List(ListArgs { kind, platform, no_sizes, json, missing }) => {
            let mut params = json!({"kind": kind, "sizes": !no_sizes});
            if let Some(p) = platform {
                params["platform"] = json!(p);
            }
            let r = call("tooling_inventory", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            if r["platform"] == "ios" {
                print_apple_inventory(&r, out)?;
            } else {
                print_inventory(&r, missing, out)?;
                if r["apple"].is_object() {
                    print_apple_inventory(&r["apple"], out)?;
                }
            }
            if let Some(hint) = sim_api::update_hint() {
                eprintln!("{hint}");
            }
        }
    }
    Ok(())
}

/// `tooling clean`: the plan, or with `--plan-token` that plan's run.
fn clean(a: CleanArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let CleanArgs {
        platform,
        compact,
        older_than_days,
        include_devices,
        plan_token,
        only,
        devices,
        all_devices,
        yes,
        yes_all_devices,
        json,
    } = a;
    let include_devices = include_devices || !devices.is_empty() || all_devices;
    let mut params = json!({"compact": compact, "older_than_days": older_than_days, "include_devices": include_devices});
    if let Some(p) = platform {
        params["platform"] = json!(p);
    }
    let Some(token) = plan_token else {
        let r = call("tooling_cleanup", params)?;
        if json {
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        } else {
            print_plan(&r, out)?;
        }
        return Ok(());
    };
    params["dry_run"] = json!(false);
    params["plan_token"] = json!(token);
    params["only"] = json!((!only.is_empty()).then_some(only));
    params["devices"] = json!((!devices.is_empty()).then_some(devices));
    params["all_devices"] = json!(all_devices);
    params["confirm"] = json!(yes);
    let mut bulk = yes_all_devices;
    if all_devices && !bulk {
        agree(ask, "Delete EVERY device the plan lists, with everything on it?", "deleting all devices")?;
        bulk = true;
    }
    params["confirm_all_devices"] = json!(bulk);
    let mut r = call("tooling_cleanup", params.clone())?;
    let pending: Vec<&Value> = r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == "needs_confirmation").collect();
    if !yes && !pending.is_empty() {
        let lines: Vec<String> =
            pending.iter().map(|i| format!("{} {}: {}", text(&i["kind"]), text(&i["id"]), text(&i["would"]))).collect();
        agree(ask, &format!("{}\nGo ahead?", lines.join("\n")), "this cleanup")?;
        params["confirm"] = json!(true);
        r = call("tooling_cleanup", params)?;
    }
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else if r["status"] == "replanned" {
        writeln!(out, "{}", text(&r["note"]))?;
        print_plan(&r, out)?;
    } else {
        print_clean_results(&r, out)?;
    }
    Ok(())
}

/// `tooling setup`: the plan, one yes for all of it, then the run.
fn setup(a: SetupArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let SetupArgs { xcode, runtimes, select, plan, plan_token, json } = a;
    let mut params = json!({"xcode": xcode, "select": select});
    if !runtimes.is_empty() {
        params["runtimes"] = json!(runtimes);
    }
    // The yes is asked only after the plan is on screen: JSON output either prints the plan
    // (`--plan`) or runs one already reviewed (`--plan-token`), never asks with the plan unseen.
    if json && !plan && plan_token.is_none() {
        anyhow::bail!(
            "`--json` needs `--plan` (print the plan and its token) or `--plan-token` (run a plan you reviewed): without either, the \
             consent would be asked for commands you haven't seen"
        );
    }
    let token = match plan_token {
        Some(t) => t,
        None => {
            let r = call("tooling_setup_plan", params.clone())?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            print_setup_plan(&r, out)?;
            let steps = r["steps"].as_array().map_or(0, Vec::len);
            if plan || steps == 0 || r["blocked"].is_string() {
                return Ok(());
            }
            let licenses: Vec<String> = r["licenses"].as_array().into_iter().flatten().map(|l| text(&l["name"])).collect();
            let accept = if licenses.is_empty() { String::new() } else { format!(" and accept the {}", licenses.join(", ")) };
            let what = if steps == 1 { "this command".to_owned() } else { format!("these {steps} commands") };
            agree(ask, &format!("Run {what}{accept}?"), "this setup")?;
            text(&r["plan_token"])
        }
    };
    params["plan_token"] = json!(token);
    let r = call("tooling_setup", params)?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    if r["status"] == "replanned" {
        writeln!(out, "{}", text(&r["note"]))?;
        return print_setup_plan(&r, out);
    }
    for i in r["results"].as_array().into_iter().flatten() {
        writeln!(out, "{:<14} {}", text(&i["status"]), text(&i["command"]))?;
        if let Some(why) = i["reason"].as_str() {
            writeln!(out, "               {why}")?;
        }
    }
    for l in r["licenses_accepted"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "accepted {} ({}) for {}",
            text(&l["name"]),
            l["license_id"].as_str().unwrap_or("version unknown"),
            text(&l["xcode"])
        )?;
    }
    writeln!(out, "log: {}", text(&r["log"]))?;
    Ok(())
}

fn print_setup_plan(r: &Value, out: &mut dyn Write) -> Result<()> {
    for h in r["detected"]["helpers"].as_array().into_iter().flatten() {
        let found = match (h["path"].as_str(), h["version"].as_str()) {
            (Some(p), Some(v)) => format!("{v} at {p}"),
            (Some(p), None) => p.to_owned(),
            _ => "not installed".to_owned(),
        };
        writeln!(out, "{:<7} {found}  ({})", text(&h["name"]), text(&h["for"]))?;
    }
    if let Some(t) = r["target"].as_object() {
        writeln!(out, "Xcode   {}  ({})", t["app"].as_str().unwrap_or("?"), t["why"].as_str().unwrap_or(""))?;
    }
    if let Some(b) = r["blocked"].as_str() {
        writeln!(out, "blocked: {b}")?;
        return Ok(());
    }
    for (n, s) in r["steps"].as_array().into_iter().flatten().enumerate() {
        writeln!(out, "{}. {}\n   $ {}", n + 1, text(&s["what"]), text(&s["command"]))?;
    }
    for l in r["licenses"].as_array().into_iter().flatten() {
        let version = l["license_id"].as_str().map_or(String::new(), |v| format!(" ({v})"));
        writeln!(out, "accepts {}{version}: {}", text(&l["name"]), text(&l["covers"]))?;
    }
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "note: {}", text(n))?;
    }
    if r["steps"].as_array().is_some_and(|s| !s.is_empty()) {
        writeln!(out, "plan token: {}", text(&r["plan_token"]))?;
    } else {
        writeln!(out, "{}", text(&r["next"]))?;
    }
    Ok(())
}

fn print_plan(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(note) = r["note"].as_str().filter(|_| r["status"] != "replanned") {
        writeln!(out, "{note}")?;
    }
    for c in r["candidates"].as_array().into_iter().flatten() {
        let bytes = c["bytes"].as_u64().map_or(String::new(), |b| format!("  {}", size(b)));
        let device = if c["device"] == true { "  [device: by name only]" } else { "" };
        let verb = match c["step"].as_str() {
            Some("compact") => "compact",
            Some("clear") => "clear  ",
            _ => "delete ",
        };
        writeln!(out, "{verb} {}  {}{bytes}{device}  {}", text(&c["kind"]), text(&c["id"]), text(&c["reason"]))?;
    }
    for k in r["kept"].as_array().into_iter().flatten() {
        writeln!(out, "kept    {}  {}  {}", text(&k["kind"]), text(&k["id"]), text(&k["why"]))?;
    }
    let (freed, compactable) = (r["reclaimable_bytes"].as_u64().unwrap_or(0), r["compactable_bytes"].as_u64().unwrap_or(0));
    writeln!(
        out,
        "would free {}{}",
        size(freed),
        if compactable > 0 { format!(", and about {} more by compacting", size(compactable)) } else { String::new() }
    )?;
    if let Some(d) = r["device_bytes"].as_u64().filter(|d| *d > 0) {
        writeln!(out, "devices listed take {} (deleted only by name: --device NAME)", size(d))?;
    }
    if let Some(n) = r["next"].as_str() {
        writeln!(out, "{n}")?;
    }
    writeln!(
        out,
        "plan token: {}  (simee tooling clean --plan-token {} with the same flags runs it)",
        text(&r["plan_token"]),
        text(&r["plan_token"])
    )?;
    if let Some(p) = r["policy_note"].as_str() {
        writeln!(out, "note: {p}")?;
    }
    Ok(())
}

fn print_clean_results(r: &Value, out: &mut dyn Write) -> Result<()> {
    for i in r["results"].as_array().into_iter().flatten() {
        let freed = i["freed_bytes"].as_u64().map_or(String::new(), |b| format!("  freed {}", size(b)));
        let why = i["reason"].as_str().map_or(String::new(), |w| format!("  {w}"));
        writeln!(out, "{:<19} {} {}{freed}{why}", text(&i["status"]), text(&i["kind"]), text(&i["id"]))?;
    }
    writeln!(out, "freed {}", size(r["freed_bytes"].as_u64().unwrap_or(0)))?;
    Ok(())
}

/// Runs `method` (stage, apply or rollback). Without `--yes` the first call changes nothing the
/// policy asks about; what it says needs a person's yes is shown, asked, and then done with
/// `confirm: true` for just those packages.
fn change(
    method: &str,
    mut params: Value,
    yes: bool,
    json: bool,
    call: &mut dyn FnMut(&str, Value) -> Result<Value>,
    out: &mut dyn Write,
    ask: Ask,
) -> Result<()> {
    params["confirm"] = json!(yes);
    let mut r = call(method, params.clone())?;
    let pending: Vec<&Value> = r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == "needs_confirmation").collect();
    if !yes && !pending.is_empty() {
        let lines: Vec<String> =
            pending.iter().map(|i| format!("{}: {} ({})", text(&i["id"]), text(&i["would"]), text(&i["reason"]))).collect();
        let ids: Vec<Value> = pending.iter().map(|i| i["id"].clone()).collect();
        // What the first call did without asking stays in the output.
        let done: Vec<Value> =
            r["results"].as_array().into_iter().flatten().filter(|i| i["status"] != "needs_confirmation").cloned().collect();
        agree(ask, &format!("{}\nGo ahead?", lines.join("\n")), "this change")?;
        params["confirm"] = json!(true);
        if method != "tooling_rollback" {
            params["items"] = json!(ids);
        }
        r = call(method, params.clone())?;
        if let Some(results) = r["results"].as_array_mut() {
            results.splice(0..0, done);
        }
    }
    if matches!(method, "tooling_install" | "tooling_stage") {
        r = license::accept(method, r, &mut params, yes, call, ask)?;
    }
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        print_change(&r, out)?;
    }
    Ok(())
}

fn print_change(r: &Value, out: &mut dyn Write) -> Result<()> {
    let results = r["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    if results.is_empty() {
        writeln!(out, "{}", r["note"].as_str().unwrap_or("nothing to do"))?;
    }
    for i in results {
        let detail = match i["status"].as_str() {
            Some("staged") => format!("r{} staged ({})", text(&i["revision"]), size(i["bytes"].as_u64().unwrap_or(0))),
            Some("applied" | "rolled_back") => format!("{} -> {}", text(&i["from"]), text(&i["to"])),
            _ => i["reason"].as_str().unwrap_or_default().to_owned(),
        };
        writeln!(out, "{:<19} {}  {detail}", text(&i["status"]), text(&i["id"]))?;
        if let Some(by) = i["in_use_by"].as_array().filter(|b| !b.is_empty()) {
            writeln!(out, "{:<19} in use by {}", "", by.iter().map(text).collect::<Vec<_>>().join(", "))?;
        }
        for n in i["notes"].as_array().into_iter().flatten() {
            writeln!(out, "{:<19} note: {}", "", text(n))?;
        }
        if let Some(hint) = i["hint"].as_str().or_else(|| i["undo"].as_str()).or_else(|| i["next"].as_str()) {
            writeln!(out, "{:<19} {hint}", "")?;
        }
    }
    if let Some(p) = r["policy_note"].as_str() {
        writeln!(out, "note: {p}")?;
    }
    Ok(())
}

/// A person's yes to `question`, or an error saying why not.
fn agree(ask: Ask, question: &str, what: &str) -> Result<()> {
    match ask(question)? {
        Some(true) => Ok(()),
        Some(false) => anyhow::bail!("not changed"),
        None => anyhow::bail!("{what} needs a person's yes: run it in a terminal, or pass --yes"),
    }
}

fn policy(a: PolicyArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let PolicyArgs { download, apply, delete, window, lock, snapshot_lock, yes, json } = a;
    // The server resolves nothing against its own directory: a relative path is this shell's.
    let lock =
        lock.map(|l| std::path::absolute(&l).map(|p| p.display().to_string()).with_context(|| format!("lock path '{l}'"))).transpose()?;
    let params =
        json!({"download": download, "apply": apply, "delete": delete, "window": window, "lock": lock, "snapshot_lock": snapshot_lock});
    if sim_api::policy_loosens(&params) && !yes {
        agree(
            ask,
            "Loosen the approval policy? Anything but `never` per class, a window, a lock file or a snapshot of one lets updates or \
             cleanup run with less asking: with a lock file naming exact revisions, `auto` runs them without asking anyone.",
            "loosening the policy",
        )?;
    }
    let r = call("tooling_policy", params)?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    print_policy(&r, out)
}

fn print_policy(r: &Value, out: &mut dyn Write) -> Result<()> {
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "{}", text(n))?;
    }
    for class in ["download", "apply", "delete"] {
        let (set, now) = (text(&r["policy"][class]), text(&r["effective"][class]));
        if set == now {
            writeln!(out, "{class:<9}{set}")?;
        } else {
            writeln!(out, "{class:<9}{set} (asks: no usable lock file)")?;
        }
    }
    writeln!(out, "{:<9}{}", "window", r["policy"]["window"].as_str().unwrap_or("none"))?;
    let lock = &r["lock"];
    match (lock["packages"].as_u64(), lock["error"].as_str()) {
        (Some(n), _) => writeln!(out, "{:<9}{} ({n} packages)", "lock", text(&lock["path"]))?,
        (None, Some(e)) => writeln!(out, "{:<9}{e}", "lock")?,
        (None, None) => writeln!(out, "{:<9}none at {} (`simee tooling policy --snapshot-lock` writes one)", "lock", text(&lock["path"]))?,
    }
    for d in lock["drift"].as_array().into_iter().flatten() {
        let have = d["installed"].as_str().map_or_else(|| "not installed".to_owned(), |v| format!("installed {v}"));
        writeln!(out, "drift    {}  locked {}  {have}", text(&d["id"]), text(&d["locked"]))?;
    }
    print_pins(&r["pins"], out)?;
    for k in ["state_error", "window_error", "note"] {
        if let Some(n) = r[k].as_str() {
            writeln!(out, "{k}: {n}")?;
        }
    }
    Ok(())
}

/// One line a package: `id  installed -> newest (channel, size)  status`, then what the manifests
/// were and how old.
fn print_check(r: &Value, out: &mut dyn Write) -> Result<()> {
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let (id, have) = (text(&i["id"]), i["installed"].as_str().unwrap_or("unknown revision"));
        let newest = i["newest"]["revision"].as_str();
        let line = match (i["status"].as_str(), newest) {
            (Some("update"), Some(n)) => {
                let bytes = i["newest"]["archive_bytes"].as_u64().map_or(String::new(), |b| format!(", {}", size(b)));
                format!("{id}  {have} -> {n} ({}{bytes})  update available", text(&i["newest"]["channel"]))
            }
            (Some("up_to_date"), _) => format!("{id}  {have}  up to date ({})", text(&i["channel"])),
            (Some("ahead"), Some(n)) => format!("{id}  {have}  newer than {n} in {}: not downgraded", text(&i["channel"])),
            _ => format!("{id}  {have}  unknown: {}", i["reason"].as_str().unwrap_or("no reason given")),
        };
        let pinned = if i["pinned"] == true { "  pinned" } else { "" };
        let from = match i["channel_from"].as_str() {
            Some("install") => "installed from",
            Some(_) => "set by --channel",
            None => "",
        };
        let channel = if from.is_empty() { String::new() } else { format!("  channel: {} ({from})", text(&i["channel"])) };
        writeln!(out, "{line}{channel}{pinned}")?;
    }
    let n = r["updates"].as_u64().unwrap_or(0);
    writeln!(out, "{n} update{} available", if n == 1 { "" } else { "s" })?;
    if r["stale"] == true {
        writeln!(out, "stale: {}", r["stale_reason"].as_str().unwrap_or("the manifests are old"))?;
    }
    for e in r["errors"].as_array().unwrap_or(&empty) {
        writeln!(out, "error: {}", text(e))?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

/// The Apple check: one line an Xcode and an OS's runtimes, then each SDK pairing that isn't the
/// SDK's own build.
fn print_apple_check(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(e) = r["error"].as_str() {
        return Ok(writeln!(out, "apple: {e}")?);
    }
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let (id, have) = (text(&i["id"]), i["installed"].as_str().unwrap_or("?"));
        let newest = i["newest"]["version"].as_str().unwrap_or("?");
        let line = match i["status"].as_str() {
            Some("update") => format!("{id}  {have} -> {newest}  update available"),
            Some("up_to_date") => format!("{id}  {have}  up to date"),
            Some("ahead") => format!("{id}  {have}  newer than {newest}: not downgraded"),
            _ => format!("{id}  {have}  unknown: {}", i["reason"].as_str().unwrap_or("no reason given")),
        };
        writeln!(out, "{line}")?;
    }
    for m in r["matches"].as_array().unwrap_or(&empty).iter().filter(|m| m["status"] != "match") {
        print_match(m, out)?;
    }
    let (n, m) = (r["updates"].as_u64().unwrap_or(0), r["mismatches"].as_u64().unwrap_or(0));
    writeln!(out, "apple: {n} update{} available, {m} SDK{} paired with a missing runtime", plural(n), plural(m))?;
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn print_match(m: &Value, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{} {}  {}: {}", text(&m["xcode"]), text(&m["sdk"]), text(&m["status"]), m["reason"].as_str().unwrap_or(""))?;
    if let Some(fix) = m["fix"].as_str() {
        writeln!(out, "  fix: {fix}")?;
    }
    Ok(())
}

/// The Apple inventory: one line an item, the device sets, the SDK pairings that aren't the SDK's
/// own build, and the total.
fn print_apple_inventory(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(e) = r["error"].as_str() {
        return Ok(writeln!(out, "apple: {e}")?);
    }
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let mut line = item_line(i);
        if i["kind"] == "sim_runtime" {
            line = format!("{line}  {} devices", i["devices"].as_u64().unwrap_or(0));
        } else if i["kind"] == "sim_device" {
            let runtime = text(&i["runtime"]);
            line = format!("{line}  \"{}\" on {}", text(&i["name"]), runtime.rsplit('.').next().unwrap_or(&runtime));
        }
        writeln!(out, "{line}")?;
    }
    for set in r["device_sets"].as_array().unwrap_or(&empty) {
        let state = match (set["exists"].as_bool(), set["devices"].as_u64()) {
            (Some(false), _) => "missing".to_owned(),
            (_, Some(n)) => format!("{n} devices"),
            _ => set["error"].as_str().unwrap_or("not listed").to_owned(),
        };
        writeln!(out, "device set {} ({state})", text(&set["path"]))?;
    }
    for m in r["mismatches"].as_array().unwrap_or(&empty) {
        print_match(m, out)?;
    }
    for h in r["helpers"].as_array().unwrap_or(&empty) {
        let found = match (h["path"].as_str(), h["version"].as_str()) {
            (Some(p), Some(v)) => format!("{v} at {p}"),
            (Some(p), None) => p.to_owned(),
            _ => "not installed (`simee tooling setup` offers it)".to_owned(),
        };
        writeln!(out, "helper {}  {found}  ({})", text(&h["name"]), text(&h["for"]))?;
    }
    for e in r["errors"].as_array().unwrap_or(&empty) {
        writeln!(out, "error: {}", text(e))?;
    }
    if let Some(b) = r["bytes"].as_u64() {
        writeln!(out, "apple total on disk: {}", size(b))?;
    }
    Ok(())
}

fn print_xcode(r: &Value, changed_asked: bool, out: &mut dyn Write) -> Result<()> {
    if changed_asked {
        let verb = if r["pin"].is_object() { "pinned" } else { "unpinned" };
        let what = if r["changed"] == true { verb.to_owned() } else { format!("already {verb}; nothing changed") };
        writeln!(out, "{what}")?;
    }
    match r["pin"]["dir"].as_str() {
        Some(dir) => {
            let state = match (r["pin"]["exists"] == true, r["pin"]["simulator_kit"] == true) {
                (false, _) => " (missing: passed over)",
                (true, false) => " (no SimulatorKit: passed over)",
                _ => "",
            };
            writeln!(out, "pin     {dir}{state}")?;
        }
        None => writeln!(out, "pin     none")?,
    }
    match r["in_use"]["dir"].as_str() {
        Some(dir) => writeln!(out, "in use  {dir} ({})", text(&r["in_use"]["source"]))?,
        None => writeln!(out, "in use  none: {}", text(&r["in_use"]["error"]))?,
    }
    if let Some(reason) = r["in_use"]["reason"].as_str() {
        writeln!(out, "why     {reason}")?;
    }
    for x in r["installed"].as_array().into_iter().flatten() {
        let version = x["version"].as_str().unwrap_or("?");
        let kit = if x["simulator_kit"] == true { "" } else { "  (no SimulatorKit)" };
        writeln!(out, "        {version:<8} {}{kit}", text(&x["dir"]))?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

fn print_pins(pins: &Value, out: &mut dyn Write) -> Result<()> {
    let pins: Vec<String> = pins.as_array().into_iter().flatten().map(text).collect();
    if pins.is_empty() {
        writeln!(out, "no pins")?;
    }
    for p in pins {
        writeln!(out, "pinned   {p}")?;
    }
    Ok(())
}

fn print_inventory(r: &Value, missing: bool, out: &mut dyn Write) -> Result<()> {
    let empty = Vec::new();
    if r["stock_emulators_running"] == true {
        writeln!(out, "a stock emulator is running: images nothing here claims show `use unknown`")?;
    }
    for i in r["items"].as_array().unwrap_or(&empty) {
        writeln!(out, "{}", item_line(i))?;
    }
    let (gone, present): (Vec<&Value>, Vec<&Value>) =
        r["avd_homes"].as_array().unwrap_or(&empty).iter().partition(|h| h["exists"] == false);
    for h in present {
        writeln!(out, "AVD home {}", text(&h["path"]))?;
    }
    if missing {
        for h in &gone {
            writeln!(out, "AVD home {} (missing)", text(&h["path"]))?;
        }
    } else if !gone.is_empty() {
        let n = gone.len();
        let (noun, verb) = if n == 1 { ("home", "is") } else { ("homes", "are") };
        writeln!(out, "{n} AVD {noun} recorded earlier {verb} gone (`simee tooling list --missing` lists them)")?;
    }
    if let Some(sdk) = r["sdk_root"].as_str() {
        writeln!(out, "SDK {sdk}")?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    if let Some(note) = r["registry_note"].as_str() {
        writeln!(out, "registry: {note}")?;
    }
    if let Some(b) = r["bytes"].as_u64() {
        let unreferenced: u64 = r["items"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .filter(|i| matches!(i["kind"].as_str(), Some("system_image" | "orphan_avd_dir")))
            .filter(|i| i["in_use"] == false)
            .filter(|i| i["referenced_by"].as_array().is_none_or(Vec::is_empty))
            .filter_map(|i| i["bytes"].as_u64())
            .sum();
        // Goldens are left out (nothing records what uses one) and so are images of unknown use:
        // the total is what can be reclaimed for sure, not an upper bound.
        writeln!(
            out,
            "total on disk: {}, of which unreferenced {} (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)",
            size(b),
            size(unreferenced)
        )?;
    }
    Ok(())
}

/// `kind  id  rev R  SIZE  in use (who)|idle|use unknown  N refs|unreferenced  [loaded] [not managed]`.
fn item_line(i: &Value) -> String {
    if i["kind"] == "ffmpeg" {
        // The host's own install: found (where, which version) or missing, never in use or managed.
        let state = match (i["found"].as_bool(), i["usable"].as_bool()) {
            (Some(true), Some(true)) => "usable",
            (Some(true), _) => "lacks an encoder",
            _ => "missing (recordings stay H.264)",
        };
        let mut parts = vec!["ffmpeg".to_owned(), state.to_owned()];
        if let Some(rev) = i["revision"].as_str() {
            parts.push(format!("rev {rev}"));
        }
        if let Some(path) = i["path"].as_str().filter(|p| !p.is_empty()) {
            parts.push(path.to_owned());
        }
        return parts.join("  ");
    }
    let mut parts = vec![text(&i["kind"]), text(&i["id"])];
    if let Some(rev) = i["revision"].as_str() {
        parts.push(format!("rev {rev}"));
    }
    if let Some(b) = i["bytes"].as_u64() {
        parts.push(size(b));
    }
    parts.push(match i["in_use"].as_bool() {
        Some(true) => {
            let by: Vec<String> = i["in_use_by"].as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default();
            if by.is_empty() { "in use".into() } else { format!("in use ({})", by.join(", ")) }
        }
        Some(false) => "idle".into(),
        None => "use unknown".into(),
    });
    let refs = i["referenced_by"].as_array().map_or(0, Vec::len);
    if matches!(i["kind"].as_str(), Some("system_image" | "golden")) || refs > 0 {
        parts.push(if refs == 0 { "unreferenced".into() } else { format!("{refs} refs") });
    }
    if i["loaded"] == true {
        parts.push("loaded".into());
    }
    if i["kind"] == "orphan_avd_dir" && i["empty"] == true {
        parts.push("empty".into());
    }
    if i["kind"] == "sdk_emulator" {
        parts.push("not managed".into());
    }
    parts.join("  ")
}

/// Bytes in decimal units, as `du -h --si` and Finder print them.
fn size(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} kB", b as f64 / 1e3),
        b => format!("{b} B"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(cmd: ToolingCmd, reply: Value) -> (String, Vec<(String, Value)>) {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(reply.clone())
            },
            &mut out,
            &mut |_| panic!("nothing here asks"),
        )
        .expect("run");
        (String::from_utf8(out).expect("utf8"), calls)
    }

    fn setup_plan_reply() -> Value {
        json!({"platform": "ios", "plan_token": "0123456789abcdef", "notes": [],
            "detected": {"helpers": [{"name": "brew", "path": "/opt/homebrew/bin/brew", "version": "7.0.18", "for": "Homebrew"}]},
            "target": {"app": "/Applications/Xcode-27.2.0.app", "installed": true, "why": "the Xcode simee uses"},
            "steps": [{"id": "license", "what": "accept it", "command": "sudo /x/xcodebuild -license accept"}],
            "licenses": [{"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002", "covers": "Xcode", "step": "license"}]})
    }

    #[test]
    fn setup_asks_once_with_the_licenses_then_runs_the_plans_token() {
        let mut calls = Vec::new();
        let mut asked = Vec::new();
        let mut out = Vec::new();
        let args = SetupArgs { xcode: None, runtimes: vec!["tvOS".into()], select: false, plan: false, plan_token: None, json: false };
        run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(if m == "tooling_setup_plan" {
                    setup_plan_reply()
                } else {
                    json!({"results": [{"command": "sudo /x/xcodebuild -license accept", "status": "done"}], "log": "/s/setup.jsonl",
                        "licenses_accepted": [{"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002", "xcode": "/Applications/Xcode-27.2.0.app"}]})
                })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked, ["Run this command and accept the Xcode and Apple SDKs Agreement?"]);
        assert_eq!(
            calls[1],
            ("tooling_setup".to_owned(), json!({"xcode": null, "select": false, "runtimes": ["tvOS"], "plan_token": "0123456789abcdef"}))
        );
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("$ sudo /x/xcodebuild -license accept"), "{text}");
        assert!(text.contains("accepted Xcode and Apple SDKs Agreement (EA2002)"), "{text}");
    }

    #[test]
    fn setup_json_without_plan_or_token_is_refused_before_anything_is_asked() {
        let args = SetupArgs { xcode: None, runtimes: Vec::new(), select: false, plan: false, plan_token: None, json: true };
        let e =
            run(ToolingCmd::Setup(args), &mut |m, _| panic!("{m} called"), &mut Vec::new(), &mut |_| panic!("asked")).expect_err("refused");
        assert!(e.to_string().contains("`--json` needs `--plan`"), "{e}");
        // `--json --plan` prints the plan and asks nothing.
        let args = SetupArgs { xcode: None, runtimes: Vec::new(), select: false, plan: true, plan_token: None, json: true };
        let (text, calls) = printed(ToolingCmd::Setup(args), setup_plan_reply());
        assert_eq!(calls.len(), 1);
        assert!(text.contains("\"plan_token\": \"0123456789abcdef\""), "{text}");
    }

    #[test]
    fn setup_without_a_yes_runs_nothing() {
        let mut calls = Vec::new();
        let args = SetupArgs { xcode: None, runtimes: Vec::new(), select: false, plan: false, plan_token: None, json: false };
        let r = run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(setup_plan_reply())
            },
            &mut Vec::new(),
            &mut |_| Ok(None),
        );
        assert!(r.is_err());
        assert_eq!(calls.len(), 1, "only the plan");
    }

    #[test]
    fn check_prints_each_package_and_what_it_cant_say() {
        let reply = json!({"updates": 1, "stale": true, "stale_reason": "the manifests are 50 h old", "errors": ["x isn't cached"],
            "items": [
                {"id": "platform-tools", "installed": "37.0.1", "status": "update", "channel": "stable", "channel_from": "install", "pinned": false,
                    "newest": {"revision": "37.0.3", "channel": "stable", "archive_bytes": 17_000_000}},
                {"id": "system-images;android-34;google-xr;arm64-v8a", "installed": "8", "status": "ahead", "channel": "stable", "channel_from": "setting", "pinned": true,
                    "newest": {"revision": "7", "channel": "stable", "archive_bytes": 1}},
                {"id": "system-images;android-36;default;arm64-v8a", "installed": "2", "status": "unknown", "channel": "stable", "pinned": false,
                    "reason": "no repository manifest lists it"}]});
        let args = CheckArgs { channel: Some("beta".into()), refresh: false, offline: true, platform: None, json: false };
        let (text, calls) = printed(ToolingCmd::Check(args), reply);
        assert_eq!(calls, [("tooling_check".to_owned(), json!({"channel": "beta", "refresh": false, "offline": true}))]);
        assert!(
            text.contains("platform-tools  37.0.1 -> 37.0.3 (stable, 17.0 MB)  update available  channel: stable (installed from)"),
            "{text}"
        );
        assert!(text.contains("channel: stable (set by --channel)"), "{text}");
        assert!(text.contains("8  newer than 7 in stable: not downgraded  channel: stable (set by --channel)  pinned"), "{text}");
        assert!(text.contains("2  unknown: no repository manifest lists it"), "{text}");
        assert!(text.contains("1 update available") && text.contains("stale: the manifests are 50 h old"), "{text}");
        assert!(text.contains("error: x isn't cached"), "{text}");
    }

    fn policy_args() -> PolicyArgs {
        PolicyArgs { download: None, apply: None, delete: None, window: None, lock: None, snapshot_lock: false, yes: false, json: false }
    }

    fn try_policy(a: PolicyArgs, answer: Option<bool>) -> (Result<()>, Vec<String>, Vec<String>) {
        let (mut asked, mut calls, mut out) = (Vec::new(), Vec::new(), Vec::new());
        let r = run(
            ToolingCmd::Policy(a),
            &mut |m, p| {
                calls.push(format!("{m} {p}"));
                Ok(json!({"policy": {"download": "auto", "apply": "ask", "delete": "never", "window": null},
                    "effective": {"download": "ask", "apply": "ask", "delete": "never"},
                    "lock": {"path": "/s/tooling/simee-tooling.lock", "exists": false, "packages": null}, "pins": []}))
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(answer)
            },
        );
        (r, asked, calls)
    }

    #[test]
    fn policy_asks_before_setting_auto_and_not_before_tightening() {
        let a = PolicyArgs { download: Some("auto".into()), delete: Some("never".into()), ..policy_args() };
        let (r, asked, calls) = try_policy(a, Some(true));
        r.expect("agreed");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("Loosen"), "{asked:?}");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("tooling_policy ") && calls[0].contains(r#""download":"auto""#), "{calls:?}");

        let (r, asked, calls) = try_policy(PolicyArgs { download: Some("auto".into()), ..policy_args() }, Some(false));
        assert!(r.expect_err("declined").to_string().contains("not changed"));
        assert_eq!((asked.len(), calls.len()), (1, 0), "a no changes nothing");

        let (r, _, calls) = try_policy(PolicyArgs { download: Some("auto".into()), ..policy_args() }, None);
        assert!(r.expect_err("no terminal").to_string().contains("--yes"));
        assert!(calls.is_empty(), "a script without --yes sets nothing");

        let (r, asked, calls) = try_policy(PolicyArgs { download: Some("auto".into()), yes: true, ..policy_args() }, None);
        r.expect("--yes");
        assert_eq!((asked.len(), calls.len()), (0, 1));

        // Everything else that may loosen asks too: `ask` over a `never`, a window, a lock, a snapshot.
        for a in [
            PolicyArgs { delete: Some("ask".into()), ..policy_args() },
            PolicyArgs { window: Some("00:00-23:59".into()), ..policy_args() },
            PolicyArgs { lock: Some("/farm.lock".into()), ..policy_args() },
            PolicyArgs { snapshot_lock: true, ..policy_args() },
        ] {
            let (r, asked, calls) = try_policy(a, None);
            assert!(r.is_err() && asked.len() == 1 && calls.is_empty(), "loosens without a person's yes");
        }
        let (r, asked, calls) = try_policy(PolicyArgs { apply: Some("never".into()), window: Some("none".into()), ..policy_args() }, None);
        r.expect("tightening");
        assert_eq!((asked.len(), calls.len()), (0, 1));
        let (r, asked, calls) = try_policy(policy_args(), None);
        r.expect("read");
        assert_eq!((asked.len(), calls.len()), (0, 1));
    }

    #[test]
    fn a_relative_lock_path_is_made_absolute_here() {
        let (r, _, calls) = try_policy(PolicyArgs { lock: Some("farm.lock".into()), yes: true, ..policy_args() }, None);
        r.expect("run");
        let sent: Value = serde_json::from_str(calls[0].trim_start_matches("tooling_policy ")).expect("params");
        let lock = sent["lock"].as_str().expect("lock");
        assert!(std::path::Path::new(lock).is_absolute() && lock.ends_with("farm.lock"), "{lock}");
    }

    #[test]
    fn unpinning_asks_and_pinning_does_not() {
        let reply = json!({"item": "platform-tools", "pinned": false, "changed": true, "pins": []});
        let pin = |unpin, yes, answer| {
            let (mut out, mut asked) = (Vec::new(), 0);
            let r = run(
                ToolingCmd::Pin(PinArgs { item: Some("platform-tools".into()), unpin, yes, json: false }),
                &mut |_, _| Ok(reply.clone()),
                &mut out,
                &mut |_| {
                    asked += 1;
                    Ok(answer)
                },
            );
            (r.is_ok(), asked)
        };
        assert_eq!(pin(true, false, None), (false, 1), "no terminal, no --yes");
        assert_eq!(pin(true, false, Some(false)), (false, 1));
        assert_eq!(pin(true, false, Some(true)), (true, 1));
        assert_eq!(pin(true, true, None), (true, 0));
        assert_eq!(pin(false, false, None), (true, 0), "a pin only tightens");
    }

    #[test]
    fn policy_prints_what_each_class_does_now() {
        let (mut out, mut ask) = (Vec::new(), |_: &str| Ok(None));
        let r = json!({"policy": {"download": "auto", "apply": "ask", "delete": "never", "window": "02:00-04:00"},
            "effective": {"download": "ask", "apply": "ask", "delete": "never"},
            "lock": {"path": "/s/l.lock", "exists": true, "packages": 2, "drift": [
                {"id": "platform-tools", "locked": "37.0.3", "installed": null, "kind": "missing"},
                {"id": "system-images;android-36;google_apis;arm64-v8a", "locked": "6", "installed": "7", "kind": "different"}]},
            "pins": ["platform-tools"], "note": "auto needs a lock"});
        run(ToolingCmd::Policy(policy_args()), &mut |_, _| Ok(r.clone()), &mut out, &mut ask).expect("run");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "download auto (asks: no usable lock file)\n\
             apply    ask\n\
             delete   never\n\
             window   02:00-04:00\n\
             lock     /s/l.lock (2 packages)\n\
             drift    platform-tools  locked 37.0.3  not installed\n\
             drift    system-images;android-36;google_apis;arm64-v8a  locked 6  installed 7\n\
             pinned   platform-tools\n\
             note: auto needs a lock\n"
        );
    }

    #[test]
    fn pin_names_what_changed() {
        let reply = json!({"item": "platform-tools", "pinned": true, "changed": true, "pins": ["platform-tools"]});
        let (out, calls) =
            printed(ToolingCmd::Pin(PinArgs { item: Some("platform-tools".into()), unpin: false, yes: false, json: false }), reply);
        assert_eq!(out, "pinned platform-tools\npinned   platform-tools\n");
        assert_eq!(calls, [("tooling_pin".to_owned(), json!({"item": "platform-tools", "unpin": false}))]);
        let (out, _) = printed(ToolingCmd::Pin(PinArgs { item: None, unpin: false, yes: false, json: false }), json!({"pins": []}));
        assert_eq!(out, "no pins\n");
    }

    #[test]
    fn xcode_prints_the_pin_what_is_in_use_and_what_is_installed() {
        let reply = json!({
            "pin": {"dir": "/A/Xcode-26.6.app/Contents/Developer", "exists": true, "simulator_kit": true, "version": "26.6.0"},
            "in_use": {"dir": "/A/Xcode-26.6.app/Contents/Developer", "source": "simee pin", "reason": "simee pin names it"},
            "installed": [{"dir": "/A/Xcode-26.6.app/Contents/Developer", "version": "26.6.0", "simulator_kit": true}],
            "changed": true,
        });
        let cmd = ToolingCmd::Xcode(XcodeArgs { path: Some("/A/Xcode-26.6.app".into()), unpin: false, json: false });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "pinned\npin     /A/Xcode-26.6.app/Contents/Developer\nin use  /A/Xcode-26.6.app/Contents/Developer (simee pin)\n\
             why     simee pin names it\n        26.6.0   /A/Xcode-26.6.app/Contents/Developer\n"
        );
        assert_eq!(calls, [("tooling_xcode".to_owned(), json!({"developer_dir": "/A/Xcode-26.6.app", "unpin": false}))]);
        let reply = json!({"pin": null, "in_use": {"error": "no Xcode"}, "installed": [], "changed": false});
        let (out, _) = printed(ToolingCmd::Xcode(XcodeArgs { path: None, unpin: true, json: false }), reply);
        assert_eq!(out, "already unpinned; nothing changed\npin     none\nin use  none: no Xcode\n");
    }

    #[test]
    fn list_prints_a_line_an_item_then_homes_and_total() {
        let reply = json!({
            "sdk_root": "/sdk",
            "avd_homes": [{"path": "/home/.android/avd", "sources": ["env"], "exists": true}, {"path": "/lane", "sources": ["registry"], "exists": false}],
            "items": [
                {"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "revision": "6", "bytes": 4_300_000_000u64,
                 "in_use": true, "in_use_by": ["emulator-5554"], "referenced_by": [{"kind": "avd", "id": "pixel"}, {"kind": "golden", "id": "g"}]},
                {"kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "revision": "2", "bytes": 2_000_000,
                 "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "system_image", "id": "system-images;android-34;default;arm64-v8a", "bytes": 1_000_000, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "golden", "id": "g", "bytes": 3_000_000, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "sdk_emulator", "id": "emulator", "revision": "37.2.13", "in_use": false, "in_use_by": [], "referenced_by": [], "loaded": true},
                {"kind": "platform_tools", "id": "platform-tools", "revision": "37.0.3", "bytes": 512, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "ffmpeg", "id": "ffmpeg", "path": "/usr/bin/ffmpeg", "revision": "7.1.1", "found": true, "usable": true, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "ffmpeg", "id": "ffmpeg", "path": "", "found": false, "usable": false, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "orphan_avd_dir", "id": "gone.avd", "bytes": 4096, "in_use": false, "in_use_by": [], "referenced_by": [], "empty": true}
            ],
            "bytes": 4_302_004_608u64
        });
        let (out, calls) =
            printed(ToolingCmd::List(ListArgs { kind: None, platform: None, no_sizes: false, json: false, missing: false }), reply);
        assert_eq!(calls, [("tooling_inventory".to_owned(), json!({"kind": null, "sizes": true}))]);
        assert_eq!(
            out,
            "system_image  system-images;android-36;google_apis;arm64-v8a  rev 6  4.3 GB  in use (emulator-5554)  2 refs\n\
             system_image  system-images;android-35;default;arm64-v8a  rev 2  2.0 MB  idle  unreferenced\n\
             system_image  system-images;android-34;default;arm64-v8a  1.0 MB  use unknown  unreferenced\n\
             golden  g  3.0 MB  idle  unreferenced\n\
             sdk_emulator  emulator  rev 37.2.13  idle  loaded  not managed\n\
             platform_tools  platform-tools  rev 37.0.3  512 B  use unknown\n\
             ffmpeg  usable  rev 7.1.1  /usr/bin/ffmpeg\n\
             ffmpeg  missing (recordings stay H.264)\n\
             orphan_avd_dir  gone.avd  4.1 kB  idle  empty\n\
             AVD home /home/.android/avd\n\
             1 AVD home recorded earlier is gone (`simee tooling list --missing` lists them)\n\
             SDK /sdk\n\
             total on disk: 4.3 GB, of which unreferenced 2.0 MB (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)\n"
        );
    }

    #[test]
    fn missing_lists_gone_homes_and_the_stock_note_comes_first() {
        let reply = json!({
            "avd_homes": [{"path": "/a", "exists": false}, {"path": "/b", "exists": false}],
            "items": [{"kind": "platform_tools", "id": "platform-tools", "in_use": null, "referenced_by": []}],
            "stock_emulators_running": true
        });
        let (out, _) =
            printed(ToolingCmd::List(ListArgs { kind: None, platform: None, no_sizes: true, json: false, missing: false }), reply.clone());
        assert!(out.starts_with("a stock emulator is running"), "{out}");
        assert!(out.contains("2 AVD homes recorded earlier are gone"), "{out}");
        assert!(!out.contains("(missing)"), "{out}");
        let (out, _) =
            printed(ToolingCmd::List(ListArgs { kind: None, platform: None, no_sizes: true, json: false, missing: true }), reply);
        assert!(out.contains("AVD home /a (missing)\nAVD home /b (missing)\n"), "{out}");
        assert!(!out.contains("recorded earlier"), "{out}");
    }

    #[test]
    fn list_passes_kind_and_no_sizes_and_prints_json() {
        let reply = json!({"items": [], "avd_homes": []});
        let (out, calls) = printed(
            ToolingCmd::List(ListArgs { kind: Some("golden".into()), platform: None, no_sizes: true, json: true, missing: false }),
            reply.clone(),
        );
        assert_eq!(calls[0].1, json!({"kind": "golden", "sizes": false}));
        assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), reply);
    }

    #[test]
    fn list_prints_the_apple_half_and_its_mismatches() {
        let mismatch = json!({"xcode": "Xcode 27.2.0 (27B52)", "sdk": "appletvos27.2", "status": "missing",
            "reason": "the tvOS 27.2 SDK (24K122) is paired with runtime 24K122, which isn't installed",
            "fix": "xcrun simctl runtime match set appletvos27.2 24K150"});
        let reply = json!({"platform": "ios", "items": [
                {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.tvOS-27-2", "revision": "24K150", "bytes": 3_753_865_700_u64,
                 "in_use": false, "in_use_by": [], "referenced_by": [{"kind": "sim_device", "id": "A"}], "devices": 2}],
            "device_sets": [{"path": "/d", "exists": true, "devices": 2}, {"path": "/gone", "exists": false}],
            "mismatches": [mismatch], "bytes": 3_753_865_700_u64});
        let (out, calls) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: Some("ios".into()), no_sizes: false, json: false, missing: false }),
            reply,
        );
        assert_eq!(calls[0].1, json!({"kind": null, "sizes": true, "platform": "ios"}));
        assert!(
            out.contains("sim_runtime  com.apple.CoreSimulator.SimRuntime.tvOS-27-2  rev 24K150  3.8 GB  idle  1 refs  2 devices\n"),
            "{out}"
        );
        assert!(out.contains("device set /d (2 devices)\ndevice set /gone (missing)\n"), "{out}");
        assert!(
            out.contains("appletvos27.2  missing: the tvOS 27.2 SDK") && out.contains("  fix: xcrun simctl runtime match set"),
            "{out}"
        );

        let check = json!({"items": [], "updates": 0, "apple": {"platform": "ios", "updates": 1, "mismatches": 1, "matches": [
            {"xcode": "X", "sdk": "watchos27.2", "status": "match"}, {"xcode": "X", "sdk": "appletvos27.2", "status": "missing", "reason": "r"}],
            "items": [{"kind": "xcode", "id": "Xcode 26.4.0 (17E192)", "installed": "26.4.0", "status": "update", "newest": {"version": "27.2.0"}}]}});
        let args = CheckArgs { channel: None, refresh: false, offline: false, platform: None, json: false };
        let (out, _) = printed(ToolingCmd::Check(args), check);
        assert!(out.contains("Xcode 26.4.0 (17E192)  26.4.0 -> 27.2.0  update available\n"), "{out}");
        assert!(out.contains("X appletvos27.2  missing: r\n") && !out.contains("watchos27.2"), "{out}");
        assert!(out.contains("apple: 1 update available, 1 SDK paired with a missing runtime"), "{out}");
    }

    #[test]
    fn list_prints_the_registry_note_and_the_stock_emulator_warning() {
        let reply = json!({"items": [], "avd_homes": [], "registry_note": "r.json doesn't parse", "stock_emulators_running": true});
        let (out, _) =
            printed(ToolingCmd::List(ListArgs { kind: None, platform: None, no_sizes: true, json: false, missing: false }), reply);
        assert!(out.contains("registry: r.json doesn't parse\n"), "{out}");
        assert!(out.contains("a stock emulator is running"), "{out}");
    }

    /// What a call returns, as the server shapes it.
    fn ask_reply() -> Value {
        json!({"method": "tooling_stage", "needs_confirmation": true, "results": [
            {"id": "platform-tools", "status": "needs_confirmation", "would": "download 17.0 MB", "reason": "the policy asks a person first"}]})
    }

    #[test]
    fn a_stage_that_needs_a_yes_asks_then_repeats_with_confirm_for_just_those_items() {
        let staged = json!({"needs_confirmation": false, "results": [
            {"id": "platform-tools", "status": "staged", "revision": "37.0.3", "bytes": 17_000_000, "next": "`tooling_apply` switches it in"}]});
        let mut calls = Vec::new();
        let mut out = Vec::new();
        let mut asked = Vec::new();
        run(
            ToolingCmd::Stage(StageArgs {
                items: vec![],
                channel: None,
                platform: "android".into(),
                yes: false,
                accept_android_sdk_license: false,
                json: false,
            }),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["confirm"] == true { staged.clone() } else { ask_reply() })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            (calls[0].1["confirm"].clone(), calls[1].1["confirm"].clone(), calls[1].1["items"].clone()),
            (json!(false), json!(true), json!(["platform-tools"]))
        );
        assert!(asked[0].contains("platform-tools: download 17.0 MB") && asked[0].contains("Go ahead?"), "{asked:?}");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("staged") && text.contains("r37.0.3 staged (17.0 MB)"), "{text}");
    }

    #[test]
    fn a_no_changes_nothing_and_yes_never_asks() {
        let mut calls = 0;
        let mut out = Vec::new();
        let e = run(
            ToolingCmd::Stage(StageArgs {
                items: vec![],
                channel: None,
                platform: "android".into(),
                yes: false,
                accept_android_sdk_license: false,
                json: false,
            }),
            &mut |_, _| {
                calls += 1;
                Ok(ask_reply())
            },
            &mut out,
            &mut |_| Ok(Some(false)),
        )
        .expect_err("declined");
        assert_eq!((e.to_string(), calls), ("not changed".to_owned(), 1));
        let mut out = Vec::new();
        run(
            ToolingCmd::Apply(ApplyArgs { items: vec!["platform-tools".into()], when: Some("idle".into()), wait_secs: Some(60), platform: "android".into(), no_prewarm: false, yes: true, json: false }),
            &mut |m, p| {
                assert_eq!(m, "tooling_apply");
                assert_eq!((p["confirm"].clone(), p["when"].clone(), p["wait_secs"].clone()), (json!(true), json!("idle"), json!(60)));
                Ok(json!({"results": [{"id": "platform-tools", "status": "busy", "reason": "in use by emulator-5554", "in_use_by": ["emulator-5554"],
                    "hint": "stop those devices"}]}))
            },
            &mut out,
            &mut |_| panic!("--yes asks nothing"),
        )
        .expect("run");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("busy") && text.contains("in use by emulator-5554") && text.contains("stop those devices"), "{text}");
    }

    #[test]
    fn a_rollback_names_the_item_and_prints_both_revisions() {
        let reply = json!({"results": [{"id": "platform-tools", "status": "rolled_back", "from": "37.0.3", "to": "36"}]});
        let (out, calls) = printed(
            ToolingCmd::Rollback(RollbackArgs { item: "platform-tools".into(), when: None, wait_secs: None, yes: true, json: false }),
            reply,
        );
        assert_eq!(calls[0].0, "tooling_rollback");
        assert_eq!(calls[0].1["item"], "platform-tools");
        assert!(out.contains("rolled_back") && out.contains("37.0.3 -> 36"), "{out}");
    }
    fn clean_args() -> CleanArgs {
        CleanArgs {
            platform: None,
            compact: false,
            older_than_days: None,
            include_devices: false,
            plan_token: None,
            only: vec![],
            devices: vec![],
            all_devices: false,
            yes: false,
            yes_all_devices: false,
            json: false,
        }
    }

    fn plan_reply() -> Value {
        json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 2_000_000, "compactable_bytes": 0, "device_bytes": 5_000_000,
            "candidates": [
                {"step": "delete", "kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "bytes": 2_000_000, "device": false,
                 "reason": "no AVD or golden in the 1 scanned homes uses it"},
                {"step": "delete", "kind": "avd", "id": "tv", "bytes": 5_000_000, "device": true, "reason": "a device, deleted only by name"}],
            "kept": [{"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "why": "referenced by avd pixel"}]})
    }

    #[test]
    fn clean_without_a_token_only_plans_and_prints_the_token() {
        let (out, calls) = printed(ToolingCmd::Clean(clean_args()), plan_reply());
        assert_eq!(calls, [("tooling_cleanup".to_owned(), json!({"compact": false, "older_than_days": null, "include_devices": false}))]);
        assert!(out.contains("delete  system_image  system-images;android-35;default;arm64-v8a  2.0 MB"), "{out}");
        assert!(out.contains("[device: by name only]"), "{out}");
        assert!(out.contains("kept    system_image  system-images;android-36;google_apis;arm64-v8a  referenced by avd pixel"), "{out}");
        assert!(out.contains("would free 2.0 MB"), "{out}");
        assert!(out.contains("plan token: 0123456789abcdef  (simee tooling clean --plan-token 0123456789abcdef"), "{out}");
    }

    #[test]
    fn clean_for_ios_names_the_platform_and_prints_what_it_clears() {
        let reply = json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 3_000_000, "candidates": [
            {"step": "clear", "kind": "sim_cache", "id": "U1", "bytes": 1_000_000, "device": false, "reason": "caches"},
            {"step": "delete", "kind": "sim_runtime", "id": "rt", "bytes": 2_000_000, "device": false, "reason": "unused"}], "kept": []});
        let args = CleanArgs { platform: Some("ios".into()), ..clean_args() };
        let (out, calls) = printed(ToolingCmd::Clean(args), reply);
        assert_eq!(calls[0].1["platform"], "ios");
        assert!(out.contains("clear   sim_cache  U1  1.0 MB") && out.contains("delete  sim_runtime  rt  2.0 MB"), "{out}");
    }

    #[test]
    fn clean_with_a_token_asks_then_runs_with_confirm() {
        let done = json!({"results": [{"id": "x", "kind": "system_image", "status": "deleted", "freed_bytes": 2_000_000}], "freed_bytes": 2_000_000});
        let pending = json!({"results": [{"id": "x", "kind": "system_image", "status": "needs_confirmation", "would": "delete it"}]});
        let (mut calls, mut out, mut asked) = (Vec::new(), Vec::new(), Vec::new());
        let mut args = clean_args();
        args.plan_token = Some("0123456789abcdef".into());
        run(
            ToolingCmd::Clean(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["confirm"] == true { done.clone() } else { pending.clone() })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].1["dry_run"].clone(), calls[0].1["plan_token"].clone()), (json!(false), json!("0123456789abcdef")));
        assert_eq!((calls[0].1["confirm"].clone(), calls[1].1["confirm"].clone()), (json!(false), json!(true)));
        assert!(asked[0].contains("system_image x: delete it"), "{asked:?}");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("deleted") && text.contains("freed 2.0 MB"), "{text}");
    }

    #[test]
    fn deleting_every_device_is_its_own_question_and_yes_does_not_answer_it() {
        let mut args = clean_args();
        args.plan_token = Some("t".into());
        args.all_devices = true;
        args.yes = true;
        let mut asked = Vec::new();
        let mut sent = Vec::new();
        let mut out = Vec::new();
        run(
            ToolingCmd::Clean(args),
            &mut |_, p| {
                sent.push(p);
                Ok(json!({"results": [], "freed_bytes": 0}))
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].contains("EVERY device"), "{asked:?}");
        assert_eq!(
            (sent[0]["include_devices"].clone(), sent[0]["all_devices"].clone(), sent[0]["confirm_all_devices"].clone()),
            (json!(true), json!(true), json!(true))
        );
    }

    #[test]
    fn a_device_by_name_needs_no_bulk_question_and_a_replanned_run_shows_the_new_plan() {
        let mut args = clean_args();
        args.plan_token = Some("old".into());
        args.devices = vec!["tv".into()];
        args.yes = true;
        let mut replanned = plan_reply();
        replanned["status"] = json!("replanned");
        replanned["note"] = json!("what a cleanup would remove changed");
        let (out, calls) = printed(ToolingCmd::Clean(args), replanned);
        assert_eq!((calls[0].1["devices"].clone(), calls[0].1["confirm_all_devices"].clone()), (json!(["tv"]), json!(false)));
        assert!(out.starts_with("what a cleanup would remove changed\n"), "{out}");
        assert!(out.contains("plan token: 0123456789abcdef"), "{out}");
    }

    #[test]
    fn platform_ios_and_no_prewarm_reach_the_methods_and_android_sends_neither() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            c: ToolingCmd,
        }
        let run_args = |args: &[&str]| {
            let cli = Cli::try_parse_from(std::iter::once("t").chain(args.iter().copied()));
            let Ok(cli) = cli else { return Err(cli.err().map(|e| e.to_string()).unwrap_or_default()) };
            let mut seen = Vec::new();
            let r = run(
                cli.c,
                &mut |m, p| {
                    seen.push((m.to_owned(), p));
                    Ok(json!({"results": []}))
                },
                &mut Vec::new(),
                &mut |_| panic!("--yes asks nothing"),
            );
            r.map(|()| seen).map_err(|e| e.to_string())
        };
        let seen = run_args(&["stage", "--platform", "ios", "ios:24B8118", "-y"]).expect("stage");
        assert_eq!(
            (seen[0].0.as_str(), seen[0].1["platform"].clone(), seen[0].1["items"].clone()),
            ("tooling_stage", json!("ios"), json!(["ios:24B8118"]))
        );
        let seen = run_args(&["apply", "--platform", "ios", "--no-prewarm", "-y"]).expect("apply");
        assert_eq!((seen[0].1["platform"].clone(), seen[0].1["prewarm"].clone()), (json!("ios"), json!(false)));
        let seen = run_args(&["apply", "--platform", "ios", "-y"]).expect("apply");
        assert!(seen[0].1.get("prewarm").is_none());
        let seen = run_args(&["apply", "-y"]).expect("apply");
        assert!(seen[0].1.get("platform").is_none() && seen[0].1.get("prewarm").is_none());
        assert!(run_args(&["apply", "--no-prewarm", "-y"]).expect_err("android").contains("--platform ios"));
        assert!(run_args(&["stage", "--platform", "tvos"]).is_err());
    }
}
