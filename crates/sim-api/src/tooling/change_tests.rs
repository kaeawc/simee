//! `tooling_stage`, `tooling_apply` and `tooling_rollback` over local `file://` archives: no
//! network, and an inventory the test controls. They unpack with `unzip`, so Unix only.
#![cfg(unix)]

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use emu_sdk::testing::stored_zip;
use emu_sdk::update::{ChannelFrom, Check, Status};
use emu_sdk::{Download, Sdk, sha1_hex};
use serde_json::{Value, json};

use super::*;
use crate::progress::{CallHooks, with_call_hooks};

const ID: &str = "platform-tools";

fn have_unzip(test: &str) -> bool {
    let on_path = |tool: &str| std::env::var_os("PATH").is_some_and(|dirs| std::env::split_paths(&dirs).any(|d| d.join(tool).is_file()));
    let found = on_path("unzip") && on_path("curl");
    if !found {
        assert!(std::env::var_os("CI").is_none(), "{test}: curl and unzip are missing on a CI host");
        eprintln!("SKIP {test}: curl or unzip missing");
    }
    found
}

fn archive(work: &Path, revision: &str) -> Download {
    let zip = work.join(format!("platform-tools_r{revision}.zip"));
    let props = format!("Pkg.Revision={revision}\n");
    let adb = format!("adb {revision}\n");
    let bytes = stored_zip(&[("platform-tools/source.properties", props.as_bytes()), ("platform-tools/adb", adb.as_bytes())]);
    fs::write(&zip, &bytes).expect("zip");
    Download {
        path: ID.into(),
        revision: revision.parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", zip.display()),
        size: bytes.len() as u64,
        sha1: sha1_hex(&bytes),
    }
}

/// An SDK with platform-tools 36 installed, a state directory, and the work directory.
struct World {
    root: sim_core::scratch::Scratch,
    sdk: Sdk,
    state: PathBuf,
}

impl World {
    fn new(name: &str) -> World {
        let root = sim_core::scratch::Scratch::new(&format!("simee-change-{name}"));
        fs::create_dir_all(&root).expect("root");
        let mut sdk = Sdk::new(root.join("sdk")).expect("sdk");
        sdk.quiet = true;
        sdk.history = root.join("state/tooling/history.jsonl");
        sdk.install(&archive(&root, "36")).expect("install");
        let state = root.join("state");
        World { root, sdk, state }
    }

    fn adb(&self) -> String {
        fs::read_to_string(self.sdk.root().join("platform-tools/adb")).expect("adb")
    }

    /// `view` with `in_use` as the inventory says it, and 100 GB free.
    fn view<'a>(&'a self, inventory: impl Fn() -> Value + 'a) -> HostView<'a> {
        HostView {
            sdk: &self.sdk,
            avd_home: &self.state,
            state: &self.state,
            inventory: Box::new(inventory),
            free: &|_| Some(100_000_000_000),
            minute: Some(12 * 60),
            poll: Duration::from_millis(1),
            terms: |_, _| emu_sdk::license::Terms::android_sdk(),
            env_accepts: false,
        }
    }

    fn set_policy(&self, body: &Value) {
        fs::create_dir_all(&self.state).expect("state");
        fs::write(self.state.join(policy::FILE), body.to_string()).expect("policy");
    }

    fn set_lock(&self, revision: &str) {
        let dir = self.state.join("tooling");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join(policy::LOCK_FILE), json!({"version": 1, "packages": [{"id": ID, "revision": revision}]}).to_string())
            .expect("lock");
    }

    fn history(&self) -> Vec<emu_sdk::stage::HistoryEntry> {
        let mut sdk = self.sdk.clone();
        sdk.history = self.state.join("tooling/history.jsonl");
        sdk.history_entries()
    }
}

fn inventory(in_use: Option<bool>, by: &[&str]) -> Value {
    json!({"items": [{"kind": "platform_tools", "id": ID, "revision": "36", "in_use": in_use, "in_use_by": by, "referenced_by": []}]})
}

fn candidate(status: Status, newest: Option<Download>) -> (Package, Check) {
    let pkg = Package {
        id: ID.into(),
        path: ID.into(),
        kind: "platform_tools".into(),
        revision: Some("36".parse().expect("rev")),
        installed_by: Some("simee".into()),
        channel: None,
    };
    let check = Check {
        status,
        installed: pkg.revision,
        channel: "stable".into(),
        channel_from: ChannelFrom::Setting,
        newest,
        license: None,
        reason: None,
    };
    (pkg, check)
}

fn stage_opts(confirm: bool) -> StageOptions {
    StageOptions { items: None, channel: "stable", confirm, accept_license: true }
}

fn apply_opts(idle: bool, confirm: bool) -> ApplyOptions {
    ApplyOptions { items: None, timing: Timing { idle, wait: Duration::from_secs(5) }, confirm }
}

fn only(r: &Value) -> &Value {
    let results = r["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "{r}");
    &results[0]
}

fn status(r: &Value) -> &str {
    only(r)["status"].as_str().expect("status")
}

#[test]
fn stage_asks_first_and_changes_nothing_installed() {
    if !have_unzip("stage_asks_first_and_changes_nothing_installed") {
        return;
    }
    let w = World::new("stage-asks");
    let d = archive(&w.root, "37.0.3");
    let c = [candidate(Status::Update, Some(d))];
    let h = w.view(|| inventory(Some(false), &[]));

    // The default policy asks: nothing is downloaded.
    let r = stage(&h, &stage_opts(false), &c).expect("stage");
    assert_eq!((status(&r), r["needs_confirmation"].clone()), ("needs_confirmation", json!(true)), "{r}");
    assert!(only(&r)["would"].as_str().is_some_and(|w| w.contains("download")), "{r}");
    assert!(w.sdk.staged().is_empty());

    // A person said yes.
    let r = stage(&h, &stage_opts(true), &c).expect("stage");
    assert_eq!((status(&r), r["done"].clone()), ("staged", json!(1)), "{r}");
    assert_eq!(only(&r)["revision"], "37.0.3");
    assert_eq!(w.sdk.staged().len(), 1);
    assert_eq!(w.adb(), "adb 36\n", "staging touches nothing installed");
}

#[test]
fn staging_without_the_license_accepted_is_refused_naming_it_and_downloads_nothing() {
    let w = World::new("stage-license");
    let d = archive(&w.root, "37.0.3");
    let c = [candidate(Status::Update, Some(d))];
    let h = w.view(|| inventory(Some(false), &[]));
    let o = StageOptions { accept_license: false, ..stage_opts(true) };
    let r = stage(&h, &o, &c).expect("stage");
    assert_eq!(status(&r), "needs_license", "{r}");
    let item = only(&r);
    assert_eq!(item["license"]["name"], "Android Software Development Kit License Agreement");
    assert_eq!(item["license"]["url"], "https://developer.android.com/studio/terms");
    let reason = item["reason"].as_str().expect("reason");
    assert!(reason.contains("accept_android_sdk_license: true") && reason.contains("SIMEE_ACCEPT_ANDROID_SDK_LICENSE"), "{reason}");
    assert!(w.sdk.staged().is_empty(), "nothing was downloaded");
}

#[test]
fn the_variable_or_a_remembered_acceptance_lets_a_stage_go_on() {
    if !have_unzip("the_variable_or_a_remembered_acceptance_lets_a_stage_go_on") {
        return;
    }
    let w = World::new("stage-license-ok");
    let d = archive(&w.root, "37.0.3");
    let c = [candidate(Status::Update, Some(d))];
    let mut h = w.view(|| inventory(Some(false), &[]));
    let o = StageOptions { accept_license: false, ..stage_opts(true) };
    h.env_accepts = true;
    assert_eq!(status(&stage(&h, &o, &c).expect("stage")), "staged");
    // Remembered for this SDK root: the same call without the variable goes on.
    h.env_accepts = false;
    assert_eq!(status(&stage(&h, &o, &c).expect("stage")), "staged");
}

#[test]
fn stage_skips_what_is_not_an_update_and_refuses_a_downgrade_by_name() {
    if !have_unzip("stage_skips_what_is_not_an_update_and_refuses_a_downgrade_by_name") {
        return;
    }
    let w = World::new("stage-skip");
    let h = w.view(|| inventory(Some(false), &[]));
    let ahead = [candidate(Status::Ahead, Some(archive(&w.root, "35")))];
    // Unnamed: nothing to do. Named: said why.
    let r = stage(&h, &stage_opts(true), &ahead).expect("stage");
    assert!(r["results"].as_array().expect("results").is_empty(), "{r}");
    let named = StageOptions { items: Some(vec![ID.into()]), ..stage_opts(true) };
    let r = stage(&h, &named, &ahead).expect("stage");
    assert_eq!(status(&r), "skipped", "{r}");
    assert!(w.sdk.staged().is_empty());
    // The SDK's own emulator package can't be named; neither can what isn't installed.
    let e = stage(&h, &StageOptions { items: Some(vec!["emulator".into()]), ..stage_opts(true) }, &ahead).expect_err("emulator");
    assert!(e.contains("isn't managed"), "{e}");
    let e = stage(&h, &StageOptions { items: Some(vec!["nope".into()]), ..stage_opts(true) }, &ahead).expect_err("unknown");
    assert!(e.contains("isn't an installed package"), "{e}");
}

#[test]
fn stage_refuses_without_room_and_says_the_numbers() {
    if !have_unzip("stage_refuses_without_room_and_says_the_numbers") {
        return;
    }
    let w = World::new("stage-space");
    let c = [candidate(Status::Update, Some(archive(&w.root, "37.0.3")))];
    let mut h = w.view(|| inventory(Some(false), &[]));
    h.free = &|_| Some(1_000);
    let r = stage(&h, &stage_opts(true), &c).expect("stage");
    assert_eq!(status(&r), "refused", "{r}");
    let why = only(&r)["reason"].as_str().expect("reason");
    assert!(why.contains("not enough disk space") && why.contains("1000 bytes is free"), "{why}");
    assert!(w.sdk.staged().is_empty());
}

#[test]
fn a_pin_and_never_refuse_even_with_a_persons_yes() {
    if !have_unzip("a_pin_and_never_refuse_even_with_a_persons_yes") {
        return;
    }
    let w = World::new("pin-never");
    let c = [candidate(Status::Update, Some(archive(&w.root, "37.0.3")))];
    let h = w.view(|| inventory(Some(false), &[]));
    w.set_policy(&json!({"policy": {"download": "never"}}));
    let r = stage(&h, &stage_opts(true), &c).expect("stage");
    assert_eq!(status(&r), "refused", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("`never`")), "{r}");
    w.set_policy(&json!({"pins": [ID]}));
    let r = stage(&h, &stage_opts(true), &c).expect("stage");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("pinned")), "{r}");
    assert!(w.sdk.staged().is_empty());
}

#[test]
fn auto_stages_unasked_only_what_the_lock_names() {
    if !have_unzip("auto_stages_unasked_only_what_the_lock_names") {
        return;
    }
    let w = World::new("auto-lock");
    let c = [candidate(Status::Update, Some(archive(&w.root, "37.0.3")))];
    let h = w.view(|| inventory(Some(false), &[]));
    w.set_policy(&json!({"policy": {"download": "auto"}}));
    // No lock file: it still asks, and says why.
    let r = stage(&h, &stage_opts(false), &c).expect("stage");
    assert_eq!(status(&r), "needs_confirmation", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("lock")), "{r}");
    // A lock naming another revision asks too.
    w.set_lock("36.5");
    assert_eq!(status(&stage(&h, &stage_opts(false), &c).expect("stage")), "needs_confirmation");
    // The lock names this revision: no prompt.
    w.set_lock("37.0.3");
    let r = stage(&h, &stage_opts(false), &c).expect("stage");
    assert_eq!(status(&r), "staged", "{r}");
}

/// Stages 37.0.3 over the installed 36, as a person confirmed.
fn staged_world(name: &str) -> World {
    let w = World::new(name);
    let c = [candidate(Status::Update, Some(archive(&w.root, "37.0.3")))];
    let r = stage(&w.view(|| inventory(Some(false), &[])), &stage_opts(true), &c).expect("stage");
    assert_eq!(status(&r), "staged", "{r}");
    w
}

#[test]
fn apply_asks_then_switches_keeps_the_old_copy_and_rollback_restores_it() {
    if !have_unzip("apply_asks_then_switches_keeps_the_old_copy_and_rollback_restores_it") {
        return;
    }
    let w = staged_world("apply-roll");
    let h = w.view(|| inventory(Some(false), &[]));
    let r = apply(&h, &apply_opts(false, false), None).expect("apply");
    assert_eq!(status(&r), "needs_confirmation", "{r}");
    assert_eq!(w.adb(), "adb 36\n");

    let r = apply(&h, &apply_opts(false, true), None).expect("apply");
    assert_eq!(status(&r), "applied", "{r}");
    assert_eq!((only(&r)["to"].as_str(), only(&r)["by"].as_str()), (Some("37.0.3"), Some("api")));
    assert_eq!(w.adb(), "adb 37.0.3\n");
    assert!(w.sdk.previous(ID).is_some(), "the replaced copy is kept");
    assert!(only(&r)["golden"].is_null(), "platform-tools has no golden");
    let last = w.history().pop().expect("history");
    assert_eq!((last.to.as_deref(), last.who.as_str()), (Some("37.0.3"), "api"));

    // Nothing is staged now.
    let r = apply(&h, &apply_opts(false, true), None).expect("apply");
    assert!(r["results"].as_array().expect("results").is_empty(), "{r}");

    let rb = RollbackOptions { item: ID.into(), timing: Timing { idle: false, wait: Duration::from_secs(1) }, confirm: false };
    assert_eq!(status(&rollback(&h, &rb).expect("rollback")), "needs_confirmation");
    let r = rollback(&h, &RollbackOptions { confirm: true, ..rb.clone() }).expect("rollback");
    assert_eq!(status(&r), "rolled_back", "{r}");
    assert_eq!(w.adb(), "adb 36\n");
    // The rolled-back revision is the rollback copy in turn.
    assert_eq!(w.sdk.previous(ID).expect("copy").meta.revision.as_deref(), Some("37.0.3"));
}

#[test]
fn apply_never_downgrades_and_a_pin_refuses_it() {
    if !have_unzip("apply_never_downgrades_and_a_pin_refuses_it") {
        return;
    }
    let w = World::new("apply-down");
    // A stage older than what is installed (a stale one left from before a newer install).
    w.sdk.stage(&archive(&w.root, "35")).expect("stage 35");
    let h = w.view(|| inventory(Some(false), &[]));
    let r = apply(&h, &apply_opts(false, true), None).expect("apply");
    assert_eq!(status(&r), "skipped", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("never downgrades")), "{r}");
    assert_eq!(w.adb(), "adb 36\n");

    let w = staged_world("apply-pin");
    w.set_policy(&json!({"pins": [ID]}));
    let r = apply(&w.view(|| inventory(Some(false), &[])), &apply_opts(false, true), None).expect("apply");
    assert_eq!(status(&r), "refused", "{r}");
    assert_eq!(w.adb(), "adb 36\n");
}

#[test]
fn a_running_device_blocks_a_switch_and_idle_waits_for_it() {
    if !have_unzip("a_running_device_blocks_a_switch_and_idle_waits_for_it") {
        return;
    }
    let w = staged_world("apply-busy");
    // Busy: refused, naming the device, nothing changed.
    let h = w.view(|| inventory(Some(true), &["emulator-5554"]));
    let r = apply(&h, &apply_opts(false, true), None).expect("apply");
    assert_eq!(status(&r), "busy", "{r}");
    assert_eq!(only(&r)["in_use_by"], json!(["emulator-5554"]));
    assert_eq!(w.adb(), "adb 36\n");

    // `when: idle`: the device stops after a few looks, and the switch goes ahead.
    let looks = Cell::new(0);
    let h = w.view(|| {
        looks.set(looks.get() + 1);
        if looks.get() < 4 { inventory(Some(true), &["emulator-5554"]) } else { inventory(Some(false), &[]) }
    });
    let r = apply(&h, &apply_opts(true, true), None).expect("apply");
    assert_eq!(status(&r), "applied", "{r}");
    assert!(looks.get() >= 4);
    assert_eq!(w.adb(), "adb 37.0.3\n");
}

#[test]
fn unknown_use_switches_now_but_cannot_promise_idle() {
    if !have_unzip("unknown_use_switches_now_but_cannot_promise_idle") {
        return;
    }
    let w = staged_world("apply-unknown");
    let h = w.view(|| inventory(None, &[]));
    let r = apply(&h, &apply_opts(true, true), None).expect("apply");
    assert_eq!(status(&r), "unknown_use", "{r}");
    assert_eq!(w.adb(), "adb 36\n");
    let r = apply(&h, &apply_opts(false, true), None).expect("apply");
    assert_eq!(status(&r), "applied", "{r}");
}

#[test]
fn a_wait_ends_when_the_caller_cancels_or_the_time_is_up() {
    if !have_unzip("a_wait_ends_when_the_caller_cancels_or_the_time_is_up") {
        return;
    }
    let w = staged_world("apply-wait");
    let h = w.view(|| inventory(Some(true), &["emulator-5554"]));
    let hooks = CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let r = with_call_hooks(hooks, || apply(&h, &apply_opts(true, true), None)).expect("apply");
    assert_eq!(status(&r), "canceled", "{r}");
    let short = ApplyOptions { timing: Timing { idle: true, wait: Duration::from_millis(20) }, ..apply_opts(true, true) };
    let r = apply(&h, &short, None).expect("apply");
    assert_eq!(status(&r), "busy", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("still after waiting")), "{r}");
    assert_eq!(w.adb(), "adb 36\n");
}

#[test]
fn auto_applies_unasked_only_to_an_idle_target_a_lock_names() {
    if !have_unzip("auto_applies_unasked_only_to_an_idle_target_a_lock_names") {
        return;
    }
    let w = staged_world("apply-auto");
    w.set_policy(&json!({"policy": {"apply": "auto"}}));
    w.set_lock("37.0.3");
    // Busy: even `auto` doesn't switch what a device uses (and a person's yes can't lift it).
    let r = apply(&w.view(|| inventory(Some(true), &["emulator-5554"])), &apply_opts(false, false), None).expect("apply");
    assert_eq!(status(&r), "needs_confirmation", "{r}");
    // Unknown use: asks too.
    let r = apply(&w.view(|| inventory(None, &[])), &apply_opts(false, false), None).expect("apply");
    assert_eq!(status(&r), "needs_confirmation", "{r}");
    // Idle and locked: no prompt, recorded as the policy's.
    let r = apply(&w.view(|| inventory(Some(false), &[])), &apply_opts(false, false), None).expect("apply");
    assert_eq!((status(&r), only(&r)["by"].as_str()), ("applied", Some("policy")), "{r}");
    assert_eq!(w.history().pop().expect("history").who, "policy");
}

#[test]
fn a_rollback_copy_past_its_seven_days_is_refused_and_pruned() {
    if !have_unzip("a_rollback_copy_past_its_seven_days_is_refused_and_pruned") {
        return;
    }
    let w = staged_world("rollback-aged");
    let h = w.view(|| inventory(Some(false), &[]));
    assert_eq!(status(&apply(&h, &apply_opts(false, true), None).expect("apply")), "applied");
    let rb = RollbackOptions { item: ID.into(), timing: Timing { idle: false, wait: Duration::from_secs(1) }, confirm: true };
    // Eight days later (the record says when it was replaced).
    let prev = w.sdk.previous(ID).expect("copy");
    let meta_path = prev.dir.join(emu_sdk::stage::PREVIOUS_META);
    let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).expect("meta")).expect("json");
    let day = 24 * 3600;
    meta["replaced_at"] = json!(emu_sdk::stage::unix_secs(std::time::SystemTime::now()) - 8 * day);
    fs::write(&meta_path, meta.to_string()).expect("age it");
    let r = rollback(&h, &rb).expect("rollback");
    assert_eq!(status(&r), "no_rollback_copy", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|w| w.contains("older than 7 days")), "{r}");
    assert_eq!(w.adb(), "adb 37.0.3\n", "nothing was restored");
    assert!(w.sdk.previous(ID).is_none(), "the aged copy was pruned");
    // A copy 6 days old still restores.
    let w = staged_world("rollback-fresh");
    let h = w.view(|| inventory(Some(false), &[]));
    apply(&h, &apply_opts(false, true), None).expect("apply");
    let prev = w.sdk.previous(ID).expect("copy");
    let meta_path = prev.dir.join(emu_sdk::stage::PREVIOUS_META);
    let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).expect("meta")).expect("json");
    meta["replaced_at"] = json!(emu_sdk::stage::unix_secs(std::time::SystemTime::now()) - 6 * day);
    fs::write(&meta_path, meta.to_string()).expect("age it");
    assert_eq!(status(&rollback(&h, &rb).expect("rollback")), "rolled_back");
}

#[test]
fn rollback_with_nothing_to_restore_says_so() {
    if !have_unzip("rollback_with_nothing_to_restore_says_so") {
        return;
    }
    let w = World::new("rollback-none");
    let h = w.view(|| inventory(Some(false), &[]));
    let rb = RollbackOptions { item: ID.into(), timing: Timing { idle: false, wait: Duration::from_secs(1) }, confirm: true };
    let r = rollback(&h, &rb).expect("rollback");
    assert_eq!(status(&r), "no_rollback_copy", "{r}");
    let e = rollback(&h, &RollbackOptions { item: "emulator".into(), ..rb }).expect_err("emulator");
    assert!(e.contains("isn't managed"), "{e}");
}

#[test]
fn options_are_checked() {
    assert!(rollback_options(&json!({})).expect_err("item").contains("missing `item`"));
    assert!(apply_options(&json!({"when": "later"})).expect_err("when").contains("`now` or `idle`"));
    assert!(apply_options(&json!({"items": "platform-tools"})).expect_err("items").contains("list"));
    assert!(stage_options(&json!({"platform": "web"})).expect_err("platform").contains("Android"));
    // iOS runtimes are `apple_change`'s (#867), dispatched before these options are read.
    assert!(stage_options(&json!({"platform": "ios"})).expect_err("platform").contains("apple_change"));
    let o = apply_options(&json!({"when": "idle", "wait_secs": 999_999_999, "items": [ID]})).expect("options");
    assert_eq!((o.timing.idle, o.timing.wait, o.items), (true, MAX_WAIT, Some(vec![ID.to_owned()])));
    assert_eq!(apply_options(&json!({})).expect("defaults").timing, Timing { idle: false, wait: DEFAULT_WAIT });
}

#[test]
fn a_switched_image_reports_its_stale_golden_and_the_rebuild() {
    const IMG: &str = "system-images;android-36;google_apis;arm64-v8a";
    let inv = json!({"items": [
        {"kind": "system_image", "id": IMG, "referenced_by": [
            {"kind": "avd", "id": "pixel"}, {"kind": "golden", "id": "g-old", "revision": "2"}, {"kind": "avd", "id": "farm-1"}]},
        {"kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "referenced_by": []}]});
    let g = golden_step(&inv, IMG, "3", Path::new("/avd home"), Path::new("/sdk"));
    assert_eq!(g["status"], "stale", "{g}");
    assert_eq!(g["stale"], json!(["g-old"]));
    let cmd = g["rebuild"].as_str().expect("command");
    assert!(
        cmd.starts_with("ANDROID_AVD_HOME='/avd home' ANDROID_HOME=/sdk ANDROID_SDK_ROOT=/sdk emu -create-avd golden-rebuild-")
            && cmd.contains(" -sysdir system-images/android-36/google_apis/arm64-v8a -require-golden; s=$?; ANDROID_AVD_HOME='/avd home' ")
            && cmd.contains("emu -delete-avd golden-rebuild-")
            && cmd.ends_with("; exit $s"),
        "{cmd}"
    );
    assert!(!cmd.contains("farm-1") && !cmd.contains("pixel"), "never an AVD a person or job uses: {cmd}");
    assert!(g["shape"].as_str().is_some_and(|n| n.contains("default shape only") && n.contains("create")), "{g}");
    assert_eq!(golden_step(&inv, "system-images;android-35;default;arm64-v8a", "3", Path::new("/a"), Path::new("/s"))["status"], "none");
    assert!(golden_step(&inv, ID, "3", Path::new("/a"), Path::new("/s")).is_null(), "only system images have goldens");
}

#[test]
fn each_rebuild_gets_its_own_throwaway_name() {
    let (a, b) = (rebuild_name(), rebuild_name());
    assert_ne!(a, b);
    assert!(a.starts_with("golden-rebuild-") && a.len() > tooling_apply::REBUILD_AVD.len() + 1, "{a}");
}

#[test]
fn after_a_rollback_and_reapply_a_golden_of_the_new_revision_is_current() {
    const IMG: &str = "system-images;android-36;google_apis;arm64-v8a";
    let inv = json!({"items": [{"kind": "system_image", "id": IMG, "referenced_by": [
        {"kind": "golden", "id": "g2", "revision": "2"}, {"kind": "golden", "id": "g3", "revision": "3"}]}]});
    let g = golden_step(&inv, IMG, "3", Path::new("/avd home"), Path::new("/sdk"));
    assert_eq!((g["status"].as_str(), &g["stale"], &g["rebuild"]), (Some("current"), &json!(["g2"]), &Value::Null), "{g}");
}
