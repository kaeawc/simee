//! `tooling_cleanup` over a temporary SDK and AVD home: the plan, the token, the second step and
//! what each check keeps out. No device, no network; compaction runs on whatever filesystem the
//! temp directory is on.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use emu_sdk::Sdk;
use serde_json::{Value, json};

use super::*;
use crate::tooling::{Home, Scan, inventory};

const REFERENCED: &str = "system-images;android-36;google_apis;arm64-v8a";
const SPARE: &str = "system-images;android-35;default;arm64-v8a";
const SPARE_DIR: &str = "system-images/android-35/default/arm64-v8a";

struct World {
    root: sim_core::scratch::Scratch,
    sdk: Sdk,
    home: PathBuf,
    /// A second AVD home, empty until a test fills it.
    lane: PathBuf,
    state: PathBuf,
}

fn write(path: &Path, body: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, body).expect("write");
}

impl World {
    fn new(name: &str) -> World {
        let root = sim_core::scratch::Scratch::new(&format!("simee-cleanup-{name}"));
        let (sdk_dir, home, state) = (root.join("sdk"), root.join("avd"), root.join("state"));
        // An image an AVD uses, and a spare one nothing uses.
        for dir in ["system-images/android-36/google_apis/arm64-v8a", SPARE_DIR] {
            write(&sdk_dir.join(dir).join("system.img"), b"system");
            write(&sdk_dir.join(dir).join("source.properties"), b"Pkg.Revision=3\n");
        }
        let pixel = home.join("pixel.avd");
        write(&home.join("pixel.ini"), format!("path={}\n", pixel.display()).as_bytes());
        write(&pixel.join("config.ini"), b"image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
        fs::create_dir_all(state.join("tooling")).expect("state");
        let mut sdk = Sdk::new(sdk_dir).expect("sdk");
        sdk.quiet = true;
        let lane = root.join("lane-avd");
        fs::create_dir_all(&lane).expect("lane");
        World { root, sdk, home, lane, state }
    }

    fn scan(&self, sizes: bool) -> Scan {
        Scan {
            sdk_root: Some(self.sdk.root().to_path_buf()),
            homes: vec![
                Home { path: self.home.clone(), sources: vec!["env"] },
                Home { path: self.lane.clone(), sources: vec!["registry"] },
            ],
            running_dir: Some(self.root.join("running")),
            sizes: sizes.into(),
            processes: Some(vec![(1, "launchd".into())]),
            args: |_| None,
            exe: |_| None,
            ffmpeg: sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() },
        }
    }

    fn view(&self) -> CleanView<'_> {
        self.view_with(|| None)
    }

    /// `view`, with the inventory the pre-run check reads edited by `edit` (a device that started
    /// since the plan, say).
    fn view_with<'a>(&'a self, edit: impl Fn() -> Option<Value> + 'a) -> CleanView<'a> {
        let scan = move |sizes| inventory(&self.scan(sizes), None).expect("inventory");
        CleanView {
            host: HostView {
                sdk: &self.sdk,
                avd_home: &self.state,
                state: &self.state,
                inventory: Box::new(move || edit().unwrap_or_else(|| scan(false))),
                free: &|_| Some(100_000_000_000),
                minute: Some(12 * 60),
                poll: Duration::from_millis(1),
                terms: |_, _| emu_sdk::license::Terms::android_sdk(),
                env_accepts: false,
            },
            sized: Box::new(move || scan(true)),
            running_dir: Some(self.root.join("running")),
            args: &|_| None,
            now: SystemTime::now(),
        }
    }

    fn set_state(&self, body: &Value) {
        fs::write(self.state.join(super::super::policy::FILE), body.to_string()).expect("state file");
    }

    fn spare(&self) -> PathBuf {
        self.sdk.root().join(SPARE_DIR)
    }
}

fn opts(p: Value) -> Options {
    options(&p).expect("options")
}

fn ids<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v[key].as_array().expect(key).iter().filter_map(|c| c["id"].as_str()).collect()
}

fn token(v: &Value) -> String {
    v["plan_token"].as_str().expect("token").to_owned()
}

#[test]
fn a_dry_run_plans_the_unreferenced_image_and_deletes_nothing() {
    let w = World::new("dry");
    let out = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(out["dry_run"], true);
    assert_eq!(out["executed"], false);
    assert_eq!(ids(&out, "candidates"), [SPARE]);
    let kept = out["kept"].as_array().expect("kept");
    let referenced = kept.iter().find(|k| k["id"] == REFERENCED).expect("the AVD's image is listed as kept");
    assert!(referenced["why"].as_str().expect("why").contains("referenced by avd pixel"), "{referenced}");
    assert!(w.spare().is_dir(), "nothing was deleted");
    assert!(out["reclaimable_bytes"].as_u64().expect("bytes") > 0);
    assert_eq!(out["candidates"][0]["step"], "delete");
}

#[test]
fn deleting_needs_the_token_of_a_reviewed_plan() {
    let w = World::new("token");
    let err = cleanup(&w.view(), &opts(json!({"dry_run": false, "confirm": true}))).expect_err("no token");
    assert!(err.contains("plan_token"), "{err}");
    assert!(w.spare().is_dir());

    let stale = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": "0000000000000000", "confirm": true}))).expect("replan");
    assert_eq!(stale["status"], "replanned");
    assert_eq!(stale["executed"], false);
    assert!(w.spare().is_dir(), "a token that doesn't match runs nothing");
    assert_ne!(token(&stale), "0000000000000000");
}

#[test]
fn a_run_executes_the_reviewed_candidates_and_never_one_that_appeared_after() {
    let w = World::new("changed");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    // Another image nobody uses shows up after the review.
    let extra = w.sdk.root().join("system-images/android-34/default/arm64-v8a");
    write(&extra.join("system.img"), b"system");
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["done"], 1, "{out:#}");
    assert!(!w.spare().exists(), "what was reviewed ran");
    assert!(extra.is_dir(), "what wasn't reviewed didn't");
    assert_eq!(out["plan_token"], reviewed.as_str(), "the reviewed token, not a new one");
    assert_eq!(ids(&out, "candidates"), [SPARE]);
    assert_eq!(out["new_since_plan"], json!([extra.display().to_string()]), "said, not run");
}

#[test]
fn a_tampered_saved_plan_is_not_believed_and_an_unknown_token_replans() {
    let w = World::new("tamper");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    // A saved plan that no longer hashes to its token (edited to name another path) isn't believed.
    let saved = plans_dir(&w.state).join(format!("{reviewed}.json"));
    let forged = fs::read_to_string(&saved).expect("saved").replace("android-35", "android-36");
    fs::write(&saved, forged).expect("forge");
    // The fresh plan still hashes to the token here, so it is the one that runs...
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["done"], 1);
    assert!(!w.spare().exists() && w.sdk.root().join("system-images/android-36/google_apis/arm64-v8a/system.img").is_file());
    // ...and with nothing left to hash to it, the same token is unknown.
    let again = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("again");
    assert_eq!(again["status"], "replanned", "{again:#}");
    assert_eq!(again["executed"], false);
}

#[test]
fn what_an_auto_class_ran_unasked_is_reported_done_when_the_confirmed_call_repeats() {
    let w = World::new("partial");
    // `delete` is auto, and a lock file (naming something else) lets it be: the unused image goes
    // without asking, the device (never auto) waits for a yes.
    w.set_state(&json!({"policy": {"delete": "auto"}}));
    write(
        &w.state.join("tooling/simee-tooling.lock"),
        json!({"version": 1, "packages": [{"id": "platform-tools", "revision": "36"}]}).to_string().as_bytes(),
    );
    let tv = w.home.join("tv.avd");
    write(&w.home.join("tv.ini"), format!("path={}\n", tv.display()).as_bytes());
    write(&tv.join("config.ini"), b"image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
    let plan = opts(json!({"include_devices": true}));
    let reviewed = token(&cleanup(&w.view(), &plan).expect("plan"));
    let call = |confirm: bool| {
        let o = opts(json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "devices": ["tv"], "confirm": confirm}));
        cleanup(&w.view(), &o).expect("run")
    };
    let first = call(false);
    let status =
        |v: &Value, id: &str| v["results"].as_array().expect("results").iter().find(|r| r["id"] == id).expect(id)["status"].clone();
    assert_eq!(status(&first, SPARE), "deleted", "{first:#}");
    assert_eq!(status(&first, "tv"), "needs_confirmation");
    assert!(!w.spare().exists() && tv.is_dir());
    // The repeat is the same call with the person's yes: the plan on disk changed, the reviewed one didn't.
    let second = call(true);
    assert_eq!(second["status"], Value::Null, "not replanned: {second:#}");
    assert_eq!(status(&second, SPARE), "already_done");
    assert_eq!(status(&second, "tv"), "deleted");
    assert_eq!(second["already_done"], 1);
    assert!(!tv.exists());
}

#[test]
fn a_compaction_waiting_for_a_yes_survives_the_unasked_deletes_before_it() {
    let w = World::new("partial-compact");
    w.set_state(&json!({"policy": {"delete": "auto"}}));
    write(
        &w.state.join("tooling/simee-tooling.lock"),
        json!({"version": 1, "packages": [{"id": "platform-tools", "revision": "36"}]}).to_string().as_bytes(),
    );
    let dir = w.sdk.root().join("system-images/android-36/google_apis/arm64-v8a");
    let mut data = vec![7u8; 8192];
    data.extend(vec![0u8; 4 << 20]);
    write(&dir.join("userdata.img"), &data);
    let reviewed = token(&cleanup(&w.view(), &opts(json!({"compact": true}))).expect("plan"));
    let call = |confirm: bool| {
        cleanup(&w.view(), &opts(json!({"compact": true, "dry_run": false, "plan_token": reviewed, "confirm": confirm}))).expect("run")
    };
    let first = call(false);
    let by =
        |v: &Value, step: &str| v["results"].as_array().expect("results").iter().find(|r| r["step"] == step).expect(step)["status"].clone();
    assert_eq!(by(&first, "delete"), "deleted", "{first:#}");
    assert_eq!(by(&first, "compact"), "needs_confirmation", "compaction is the apply class: it asks");
    let second = call(true);
    assert_eq!(second["status"], Value::Null, "{second:#}");
    assert_eq!(by(&second, "delete"), "already_done");
    assert!(["compacted", "skipped"].contains(&by(&second, "compact").as_str().expect("status")), "{second:#}");
    assert_eq!(fs::read(dir.join("userdata.img")).expect("read"), data);
}

#[test]
fn a_package_lock_held_by_a_stage_or_apply_keeps_an_image_from_being_deleted_or_compacted() {
    let w = World::new("locked");
    let dir = w.sdk.root().join("system-images/android-36/google_apis/arm64-v8a");
    write(&dir.join("userdata.img"), &[vec![7u8; 8192], vec![0u8; 4 << 20]].concat());
    let reviewed = token(&cleanup(&w.view(), &opts(json!({"compact": true}))).expect("plan"));
    let _held = [w.sdk.lock_package(SPARE).expect("lock"), w.sdk.lock_package(REFERENCED).expect("lock")];
    let out = cleanup(&w.view(), &opts(json!({"compact": true, "dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    let statuses: Vec<&str> = out["results"].as_array().expect("results").iter().filter_map(|r| r["status"].as_str()).collect();
    assert_eq!(statuses, ["busy", "busy"], "{out:#}");
    assert!(w.spare().is_dir());
}

#[test]
fn the_default_policy_asks_so_nothing_goes_without_a_yes() {
    let w = World::new("ask");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed}))).expect("run");
    assert_eq!(out["executed"], true);
    assert_eq!(out["needs_confirmation"], true);
    assert_eq!(out["done"], 0);
    assert_eq!(out["results"][0]["status"], "needs_confirmation");
    assert!(w.spare().is_dir());
}

#[test]
fn a_confirmed_run_deletes_the_reviewed_candidates_and_the_empty_parents() {
    let w = World::new("run");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["results"][0]["status"], "deleted", "{out:#}");
    assert_eq!(out["done"], 1);
    assert!(out["freed_bytes"].as_u64().expect("freed") > 0);
    assert!(!w.spare().exists());
    assert!(!w.sdk.root().join("system-images/android-35").exists(), "its empty parents go with it");
    assert!(w.sdk.root().join("system-images/android-36/google_apis/arm64-v8a/system.img").is_file(), "the AVD's image stays");
}

#[test]
fn a_pin_keeps_an_image_out_of_the_plan() {
    let w = World::new("pin");
    w.set_state(&json!({"pins": [SPARE]}));
    let out = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert!(ids(&out, "candidates").is_empty());
    let why =
        out["kept"].as_array().expect("kept").iter().find(|k| k["id"] == SPARE).expect("listed")["why"].as_str().expect("why").to_owned();
    assert!(why.contains("pinned"), "{why}");
}

#[test]
fn the_lock_file_keeps_what_it_names() {
    let w = World::new("lock");
    write(
        &w.state.join("tooling/simee-tooling.lock"),
        json!({"version": 1, "packages": [{"id": SPARE, "revision": "3"}]}).to_string().as_bytes(),
    );
    let out = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert!(ids(&out, "candidates").is_empty(), "{out:#}");
}

#[test]
fn a_device_that_started_since_the_plan_is_not_touched() {
    let w = World::new("busy");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    // The check right before the delete sees the image in use.
    let busy = || {
        let mut inv = inventory(&w.scan(false), None).ok()?;
        for i in inv["items"].as_array_mut()? {
            i["in_use"] = json!(true);
            i["in_use_by"] = json!(["emulator-5554"]);
        }
        Some(inv)
    };
    let out = cleanup(&w.view_with(busy), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["results"][0]["status"], "busy", "{out:#}");
    assert_eq!(out["done"], 0);
    assert!(w.spare().is_dir());
}

#[test]
fn an_image_that_cant_be_checked_is_not_touched() {
    let w = World::new("unknown");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    let spare = w.spare().display().to_string();
    let unknown = move || {
        Some(json!({"items": [{"kind": "system_image", "id": SPARE, "path": spare, "in_use": null, "in_use_by": [], "referenced_by": []}]}))
    };
    let out = cleanup(&w.view_with(unknown), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["results"][0]["status"], "unknown_use");
    assert!(w.spare().is_dir());
}

#[test]
fn devices_are_listed_but_only_deleted_by_name() {
    let w = World::new("devices");
    // A second AVD, so the plan has two devices.
    let tv = w.home.join("tv.avd");
    write(&w.home.join("tv.ini"), format!("path={}\n", tv.display()).as_bytes());
    write(&tv.join("config.ini"), b"image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
    let plan = cleanup(&w.view(), &opts(json!({"include_devices": true}))).expect("plan");
    let devices: Vec<&str> =
        plan["candidates"].as_array().expect("c").iter().filter(|c| c["device"] == true).filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(devices, ["pixel", "tv"]);
    let reviewed = token(&plan);
    // Without a name the devices stay, the spare image goes.
    let run = |extra: Value| {
        let mut p = json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "confirm": true});
        p.as_object_mut().expect("obj").extend(extra.as_object().expect("extra").clone());
        cleanup(&w.view(), &opts(p)).expect("run")
    };
    let first = run(json!({}));
    assert_eq!(first["done"], 1);
    assert!(w.home.join("pixel.avd").is_dir() && tv.is_dir());
    // `devices` and `all_devices` ask for devices the plan has, and the plan's token is for the plan before the image went.
    let again = cleanup(&w.view(), &opts(json!({"include_devices": true}))).expect("plan");
    let reviewed = token(&again);
    let named = cleanup(
        &w.view(),
        &opts(json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "confirm": true, "devices": ["tv"]})),
    )
    .expect("named");
    assert_eq!(named["results"][0]["status"], "deleted", "{named:#}");
    assert!(!tv.exists() && !w.home.join("tv.ini").exists());
    assert!(w.home.join("pixel.avd").is_dir(), "only the named one");
}

#[test]
fn two_devices_sharing_a_name_in_two_homes_are_deleted_one_at_a_time_by_path() {
    let w = World::new("same-name");
    // `pixel` is in the home already; the lane has another AVD of the same name.
    let other = w.lane.join("pixel.avd");
    write(&w.lane.join("pixel.ini"), format!("path={}\n", other.display()).as_bytes());
    write(&other.join("config.ini"), b"image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
    let plan = cleanup(&w.view(), &opts(json!({"include_devices": true}))).expect("plan");
    let paths: Vec<&str> =
        plan["candidates"].as_array().expect("c").iter().filter(|c| c["device"] == true).filter_map(|c| c["path"].as_str()).collect();
    assert_eq!(paths.len(), 2, "both are listed: {plan:#}");
    let reviewed = token(&plan);
    let run = |device: &str| {
        let p =
            json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "confirm": true, "only": [], "devices": [device]});
        cleanup(&w.view(), &opts(p)).expect("run")
    };
    let err = cleanup(
        &w.view(),
        &opts(
            json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "confirm": true, "only": [], "devices": ["pixel"]}),
        ),
    )
    .expect_err("ambiguous");
    assert!(err.contains("by its path") && other.is_dir() && w.home.join("pixel.avd").is_dir(), "a shared name deletes nothing: {err}");
    let out = run(&other.display().to_string());
    let deleted: Vec<&Value> = out["results"].as_array().expect("results").iter().filter(|r| r["status"] == "deleted").collect();
    assert_eq!(deleted.len(), 1, "{out:#}");
    assert!(!other.exists() && !w.lane.join("pixel.ini").exists());
    assert!(w.home.join("pixel.avd").is_dir(), "the other `pixel` is untouched");
}

#[test]
fn deleting_every_device_is_a_bulk_that_needs_its_own_confirmation() {
    let w = World::new("bulk");
    let plan = cleanup(&w.view(), &opts(json!({"include_devices": true, "only": []}))).expect("plan");
    let reviewed = token(&plan);
    let base = json!({"include_devices": true, "dry_run": false, "plan_token": reviewed, "confirm": true, "all_devices": true, "only": []});
    let asked = cleanup(&w.view(), &opts(base.clone())).expect("asked");
    assert_eq!(asked["results"][0]["status"], "needs_confirmation", "{asked:#}");
    assert!(w.home.join("pixel.avd").is_dir());
    let mut sure = base;
    sure["confirm_all_devices"] = json!(true);
    let done = cleanup(&w.view(), &opts(sure)).expect("done");
    assert_eq!(done["results"][0]["status"], "deleted", "{done:#}");
    assert!(!w.home.join("pixel.avd").exists());
    assert!(w.spare().is_dir(), "`only: []` left the image alone");
}

#[test]
fn naming_devices_without_the_flag_that_offers_them_is_an_error() {
    let err = options(&json!({"devices": ["pixel"]})).expect_err("refused");
    assert!(err.contains("include_devices"), "{err}");
    assert!(options(&json!({"platform": "ios"})).expect("ios").ios);
    assert!(options(&json!({"platform": "ios", "compact": true})).expect_err("compact").contains("Android"));
    assert!(options(&json!({"platform": "ios", "devices": ["x"], "include_devices": true})).is_err());
    assert!(options(&json!({"platform": "tvos"})).is_err());
}

#[test]
fn a_name_outside_the_plan_is_refused() {
    let w = World::new("unknown-name");
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    let err = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true, "only": ["system-images;nope"]})))
        .expect_err("unknown");
    assert!(err.contains("not in the plan"), "{err}");
    assert!(w.spare().is_dir());
}

#[test]
fn orphans_and_goldens_follow_their_own_rules() {
    let w = World::new("orphans");
    fs::create_dir_all(w.home.join("empty.avd")).expect("empty");
    write(&w.home.join("full.avd/userdata.img"), b"data");
    let golden = w.home.join(".simee-golden/old_golden");
    write(&golden.join("userdata.img"), b"data");
    write(
        &golden.join("golden.ini"),
        b"disks=userdata.img:4\nimage=i\nshape=s\npackage=system-images;android-21;default;arm64-v8a\nbuilt_unix=100\ncomplete=yes\n",
    );
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    let kinds: Vec<(&str, &str)> =
        plan["candidates"].as_array().expect("c").iter().map(|c| (c["kind"].as_str().expect("k"), c["id"].as_str().expect("i"))).collect();
    assert_eq!(kinds, [("orphan_avd_dir", "empty.avd"), ("golden", "old_golden"), ("system_image", SPARE)], "least destructive first");
    assert!(plan["kept"].as_array().expect("kept").iter().any(|k| k["id"] == "full.avd"), "an orphan with files is kept");
    let with = cleanup(&w.view(), &opts(json!({"include_devices": true}))).expect("plan");
    let full = with["candidates"].as_array().expect("c").iter().find(|c| c["id"] == "full.avd").expect("offered").clone();
    assert_eq!(full["device"], true);
    let reviewed = token(&plan);
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(out["done"], 3, "{out:#}");
    assert!(!w.home.join("empty.avd").exists() && !golden.exists());
    assert!(w.home.join("full.avd").is_dir());
}

#[test]
fn old_partial_downloads_stages_and_rollback_copies_are_offered() {
    let w = World::new("leftovers");
    let sdk = w.sdk.root();
    let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
    let part = sdk.join(".downloads/big.zip.part");
    write(&part, b"half");
    fs::File::options().write(true).open(&part).expect("open").set_modified(old).expect("mtime");
    write(&sdk.join(".downloads/new.zip.part"), b"fresh");
    // A rollback copy replaced long ago, and one replaced just now.
    let prev = |name: &str, replaced_at: u64| {
        let dir = sdk.join("simee/previous/platform-tools").join(name);
        write(&dir.join("package/adb"), b"adb");
        let meta = json!({"package": "platform-tools", "revision": name, "replaced_at": replaced_at, "replaced_by": null});
        write(&dir.join(emu_sdk::stage::PREVIOUS_META), meta.to_string().as_bytes());
    };
    let now = unix(SystemTime::now());
    prev("35", now - 30 * 86_400);
    prev("36", now);
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    let offered: Vec<(&str, &str)> =
        plan["candidates"].as_array().expect("c").iter().map(|c| (c["kind"].as_str().expect("k"), c["id"].as_str().expect("i"))).collect();
    assert!(offered.contains(&("partial_download", "big.zip.part")), "{offered:?}");
    assert!(!offered.iter().any(|(_, id)| *id == "new.zip.part"), "a fresh partial download may be in progress");
    assert!(offered.contains(&("previous", "platform-tools@35")), "{offered:?}");
    assert!(!offered.iter().any(|(_, id)| id.ends_with("@36")), "within retention");
    let reviewed = token(&plan);
    let out = cleanup(
        &w.view(),
        &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true, "only": ["big.zip.part", "platform-tools@35"]})),
    )
    .expect("run");
    assert_eq!(out["done"], 2, "{out:#}");
    assert!(!part.exists());
    assert!(!sdk.join("simee/previous/platform-tools/35").exists());
    assert!(sdk.join("simee/previous/platform-tools/36").is_dir());
}

#[test]
fn a_reviewed_item_that_stopped_being_a_candidate_is_left_alone() {
    let w = World::new("changed-since");
    let sdk = w.sdk.root();
    let part = sdk.join(".downloads/big.zip.part");
    write(&part, b"half");
    let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
    let touch = |at: SystemTime| fs::File::options().write(true).open(&part).expect("open").set_modified(at).expect("mtime");
    touch(old);
    let reviewed = token(&cleanup(&w.view(), &opts(json!({}))).expect("plan"));
    assert!(ids(&cleanup(&w.view(), &opts(json!({}))).expect("again"), "candidates").contains(&"big.zip.part"));
    // The download resumed after the review: it was written to just now.
    touch(SystemTime::now());
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    let by_id = |id: &str| out["results"].as_array().expect("results").iter().find(|r| r["id"] == id).expect(id)["status"].clone();
    assert_eq!(by_id("big.zip.part"), "skipped", "{out:#}");
    assert!(
        out["results"].as_array().expect("r").iter().any(|r| r["reason"].as_str().is_some_and(|w| w.contains("changed since the plan")))
    );
    assert!(part.is_file(), "the resumed download is still there");
    assert_eq!(by_id(SPARE), "deleted", "what is still a candidate ran");
}

#[test]
fn compaction_keeps_every_byte() {
    let w = World::new("compact");
    let dir = w.sdk.root().join("system-images/android-36/google_apis/arm64-v8a");
    let mut data = vec![7u8; 8192];
    data.extend(vec![0u8; 4 << 20]);
    data.extend(vec![9u8; 4096]);
    write(&dir.join("userdata.img"), &data);
    let plan = cleanup(&w.view(), &opts(json!({"compact": true}))).expect("plan");
    let c = plan["candidates"].as_array().expect("c").iter().find(|c| c["step"] == "compact").expect("a compaction is offered").clone();
    assert_eq!(c["id"], REFERENCED, "images a device could use later are compacted too, only idle ones");
    assert!(plan["compactable_bytes"].as_u64().expect("bytes") >= 1 << 20);
    assert!(dir.join("userdata.img").is_file());
    assert_eq!(fs::read(dir.join("userdata.img")).expect("read"), data, "planning changed nothing");
    let reviewed = token(&plan);
    let out = cleanup(
        &w.view(),
        &opts(json!({"compact": true, "dry_run": false, "plan_token": reviewed, "confirm": true, "only": [REFERENCED]})),
    )
    .expect("run");
    let status = out["results"][0]["status"].as_str().expect("status").to_owned();
    assert!(status == "compacted" || status == "skipped", "{out:#}");
    assert_eq!(fs::read(dir.join("userdata.img")).expect("read"), data, "contents are byte-identical");
}

#[test]
fn nothing_outside_the_sdk_is_ever_removed() {
    let w = World::new("escape");
    let outside = w.root.join("keep-me");
    write(&outside.join("file"), b"x");
    let view = w.view();
    let mut c = Candidate {
        step: Step::Delete,
        kind: "system_image".into(),
        id: "evil".into(),
        path: outside.display().to_string(),
        bytes: None,
        reason: "forged".into(),
        device: false,
        policy_id: "evil".into(),
        last_used_unix: None,
        home: None,
    };
    assert_eq!(delete(&view, &c)["status"], "refused");
    // A symlink to something real inside the root is refused too: it would be followed.
    let link = w.sdk.root().join("system-images/link");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    c.path = link.display().to_string();
    assert_eq!(delete(&view, &c)["status"], "refused");
    assert!(outside.join("file").is_file());
}

#[test]
fn a_call_runs_only_when_dry_run_is_false() {
    assert!(!executes(&json!({})));
    assert!(!executes(&json!({"dry_run": true})));
    assert!(executes(&json!({"dry_run": false})));
}
