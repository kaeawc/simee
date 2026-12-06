//! The method table and dispatch. A `device` parameter is resolved across both platforms (or one,
//! with `platform`), then the method runs on that device's backend: `ios.rs` (macOS hosts only) or
//! `android.rs`. A method a platform doesn't offer fails with the platforms it does work on.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::device::{DeviceInfo, DeviceState, DeviceTypeInfo, RuntimeInfo, Selection, select};
use sim_core::form_factor::{FormFactor, Kind, matrix};
use sim_core::platform::Platform;
use sim_host::Verdict;
use sim_host::admission::{Admission, Clock, HostState, Item, Limits, Paced, Step, SystemClock, Wait, admit, pace, verdict_name};

use crate::params::{need_str, opt_bool, opt_form_factor, opt_platform, str_param};
use crate::park::Prior;
use crate::progress::{BootHook, Handoff, call_canceled, call_progress, call_step, has_call_hooks, interruptible, interruptible_watching};

/// (method, parameters, description). `device` is a UDID, a name, or `booted`. [`platforms`]
/// says which platforms' devices each method works on.
pub const METHODS: &[(&str, &str, &str)] = &[
    ("help", "", "List methods with the platforms each supports"),
    (
        "identity",
        "",
        "This process's build, executable and environment (hashed): the CLI forwards a command to a server only when they match its own",
    ),
    (
        "host",
        "",
        "Host health, sampled without forking: load averages and CPU count, memory pressure (macOS: the kernel's level; Linux: available \
         memory and PSI), swap, free disk on the data volume, thermal state (macOS: the system thermal state; Linux: thermal zones, \
         frequency caps, throttle events), power (source, battery, Low Power Mode or platform profile), 1/5/15-minute averages from a \
         1 s ring (with time spent in each thermal state), the load trend, and an admit/hold/backoff verdict with every reason",
    ),
    (
        "devices_usage",
        "iOS: set?",
        "Which running devices load the host, sampled without forking: per device (iOS simulator: its launchd_sim tree; Android: \
         simee's emu or the stock emulator's qemu, with their children) id, name, platform, form factor, CPU % of a core over 1 s and \
         1 min, resident memory and footprint (an emu's with its guest RAM counted once), disk read/write bytes/s, energy (W) where the kernel reports it, and process count, \
         costliest first, each with its device's link ids; simee's own processes; and host totals (busy CPU, the devices' and simee's share of it)",
    ),
    (
        "form_factors",
        "platform?, form_factor?",
        "Every form factor on every platform: sub-platform, inputs and reference profile, or why it's unsupported",
    ),
    (
        "devices",
        "booted?, platform?(android|ios), form_factor?; iOS: set?",
        "List devices with platform, form factor, sub-platform and links",
    ),
    ("runtimes", "platform?; iOS: set?", "List installed runtimes (Android: system images)"),
    (
        "tooling_inventory",
        "platform?(android|ios), kind?(system_image|renderer|ffmpeg|sdk_emulator|platform_tools|downloads|avd|orphan_avd_dir|golden|xcode|\
         sim_runtime|sim_device|ios_golden), sizes?(true)",
        "What the host's tools take, changing nothing. Android: system images, simee's renderer revisions, the SDK's own emulator \
         package (never managed), platform-tools, .downloads, the host's ffmpeg (found or missing, its path, version and the encoders the recording transcode needs; simee never installs it), and in every known AVD home its AVDs, orphan .avd directories and \
         goldens. iOS (macOS; `apple` unless platform is ios): Xcodes, simulator runtimes with their devices, every known device \
         set (goldens `golden_ensure` recorded listed as `ios_golden`, in use while booted or cloned), and `mismatches`, SDKs paired with a \
         runtime build that isn't installed. Each item has its revision, allocated \
         bytes, last use, what references it, whether a running device uses it (null when not detected); sizes false skips the \
         size walk",
    ),
    (
        "tooling_check",
        "platform?(android|ios), channel?(stable|beta|dev|canary), refresh?, offline?",
        "Which installed tools have a newer release, changing nothing but caches. Android: system images, platform-tools and \
         simee's renderer against Google's SDK manifests, each in the channel it was installed from (`channel`, default stable, \
         when unrecorded), never a downgrade (`ahead`); the SDK's own `emulator` is sdkmanager's. Reads the day's manifest cache, \
         fetching older ones (never an archive); `refresh` fetches all, `offline` none; `unknown` is never up to date, `stale` \
         says the manifests are old. iOS (macOS; `apple` unless platform is ios): each Xcode and each OS's newest runtime against \
         what `xcodes` lists (when installed and not offline), and every SDK's runtime pairing (`missing` when its build isn't \
         installed)",
    ),
    (
        "tooling_stage",
        "platform?(android|ios), items?, channel?(stable|beta|dev|canary), confirm?",
        "Download, verify and unpack the newest revision of installed Android packages that have an update (#862, part of #834), \
         beside the SDK; the installed package isn't touched. `items` names packages (ids as `tooling_inventory` and `tooling_check` \
         give them; default: every one with an update), `channel` as in `tooling_check`. Goes through the policy's `download` class \
         (a pin or `never` refuses; `ask` needs `confirm: true`, which the CLI prompt and MCP confirmation supply after a person \
         says yes; `auto` runs only for a revision the lock file names) and refuses with the numbers when the SDK's volume lacks \
         room (the archive, its unpacked copy and a margin). A complete stage is reused and a partial download resumes. Per item \
         `status`: `staged`, `needs_confirmation`, `refused`, `skipped` (not an update, or the renderer, which `tooling_apply` \
         fetches itself), `failed`, `canceled`. The SDK's own `emulator` package isn't managed and can't be named. iOS (macOS, #867): `items` names \
         simulator runtime builds (`tvos:24K122`; default: every SDK pairing the inventory calls `missing` that needs a download), \
         each downloaded with `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath` into `<state dir>/apple-staged/` \
         (retried with `-architectureVariant arm64` on Apple silicon; xcodebuild's own error when both fail), through the same \
         policy and a disk check; nothing is installed. Xcode itself isn't staged: it needs an Apple ID, which simee never handles",
    ),
    (
        "tooling_apply",
        "platform?(android|ios), items?, when?(now|idle), wait_secs?, confirm?, prewarm?(true)",
        "Switch staged Android packages in (#862): the installed copy becomes the package's one rollback copy (kept until the next \
         good apply or 7 days), the stage moves into place, and the switch is recorded in `<state dir>/tooling/history.jsonl`. \
         Never a downgrade: a stage not newer than the installed revision is skipped (`tooling_rollback` restores the rollback \
         copy). Goes through the policy's `apply` class like `tooling_stage`'s `download` (`auto` only while no device uses the \
         target or inside the maintenance window, and only for a revision the lock names). A target a running device uses is \
         refused as `busy`, naming the devices; `when: idle` waits instead, up to `wait_secs` (default 3600, at most a day), for \
         the last of them to stop. A target nothing can be said about (platform-tools) isn't `idle`. `items` defaults to every \
         staged package; naming `simee-renderer` fetches and switches the renderer in one step (it has no staged form), \
         through both the `download` and `apply` classes. Results carry what the switch means for AVDs and goldens. iOS (macOS, \
         #867): adds staged runtimes with `simctl runtime add <dmg> --move` through the `apply` class, refused as `busy` (or waited \
         for with `when: idle`) while a booted device uses a runtime of the same OS and version (any of that OS when the version \
         isn't known); the runtimes installed stay, so there is no rollback copy (`tooling_cleanup` removes one). Then it builds the \
         new runtime's dyld shared cache (`simctl runtime dyld_shared_cache update`; `prewarm: false` skips it), and reports \
         the `simctl runtime match set` an SDK still paired elsewhere needs, without running it",
    ),
    (
        "tooling_rollback",
        "platform?(android), item, when?(now|idle), wait_secs?, confirm?",
        "Restore an Android package's rollback copy (#862): the replaced revision comes back and the installed one becomes the \
         rollback copy in turn, so a rollback can be undone. The same policy (`apply` class, pins) and in-use checks and the \
         same `when: idle` wait as `tooling_apply`; `simee-renderer` repoints the renderer's `current`. `no_rollback_copy` when \
         nothing was replaced or the copy aged out",
    ),
    (
        "tooling_cleanup",
        "platform?(android|ios), dry_run?(true), compact?, older_than_days?, include_devices?, plan_token?, only?, devices?, all_devices?, confirm?, confirm_all_devices?",
        "Clean up the Android SDK in two steps (#864, part of #834). The default is a dry run: it deletes nothing and returns the plan: \
         `candidates` (what, `path`, `bytes`, `reason`; least destructive first), `kept` (what it leaves and why: in use, referenced \
         by an AVD or golden in any scanned home, pinned, named by the lock file, the current renderer), `reclaimable_bytes` and \
         a `plan_token`. Offered: `partial_download`s and unapplied `staged` packages older than `older_than_days` (default 14), \
         rollback copies (`previous`) past their 7 days, empty orphan AVD directories, goldens whose image is gone, `renderer` \
         revisions retention lets go of, and `system_image`s nothing references. `compact: true` adds compactions: holes punched in \
         the zero runs of idle images, nothing lost (`compactable_bytes`; reads every image once). `include_devices: true` lists \
         AVDs (with size and last use) and orphan directories that aren't empty, which run only by name. Running it takes \
         `dry_run: false` with the same options and the `plan_token`: it runs the candidates of that reviewed plan (kept under \
         `<state dir>/tooling/plans/`), never one that appeared since (`new_since_plan` lists them); one an earlier call of the \
         same run already did is `already_done`, so the repeat after a confirmation finishes what the first call left. A token \
         that isn't known any more, or options that differ, run nothing and return a new plan as `status: replanned`. `only` limits a run to some candidates of the plan \
         (ids or paths). Every candidate is checked again right before it is touched (in use, unknown, referenced, pinned, a \
         stage or apply holding its package) and goes through the policy's `delete` class (`apply` for a compaction): `ask` needs \
         `confirm: true`, `auto` runs only for what nothing references or uses and the lock doesn't name. Devices are never \
         deleted by default: `devices` names the ones to delete, each its own confirmation; `all_devices` deletes every one the \
         plan lists and also needs `confirm_all_devices`. Per item `status`: `deleted`, `compacted`, `needs_confirmation`, \
         `refused`, `busy`, `unknown_use`, `skipped`, `gone`, `already_done`, `failed`, `canceled`. The SDK's `emulator` package and \
         `platform-tools` are never offered. \
         `platform: ios` cleans simulator disk instead, with the same two steps, token and policy: `sim_cache` (one per device that isn't running: `Library/Caches` and `tmp` in each of its app, plugin and app-group containers are emptied and kept, status `cleared`; documents and preferences stay) and `sim_runtime` (a runtime disk image no device uses and no installed Xcode's SDK is paired with, removed with `simctl runtime delete`; kept when the inventory can't settle it); `older_than_days` limits both by last use; `compact`, `include_devices`, `devices` and `all_devices` are Android's and refused; macOS only",
    ),
    (
        "storage",
        "platform?(android|ios), kinds?, sizes?(true)",
        "What devices, Android system images, Apple simulator runtimes, goldens (`snapshot`), recordings and caches (renderer \
         revisions, `.downloads`) take on disk, changing nothing (#1495). Each item: platform, kind, its inventory `source`, id, name, \
         path, allocated `bytes`, `last_used_unix` (simctl's lastBootedAt or the AVD's files, a later `boot` or `boot_many` simee \
         recorded, else the directory's mtime: `last_used_from` `inventory`, `simee` or `mtime`), `in_use`, what it depends on and whether that is installed, what uses it, its links, `kept`, \
         `created_by` and, for a broken AVD stub (an .avd directory holding nothing but empty directories and empty lock files, a .ini \
         that leads nowhere the way the emulator resolves it), `broken`; \
         `reclaimable` or the `protected` reason. Largest first, with `totals` by kind (count, bytes, reclaimable bytes) and \
         one-click `suggestions` (a `reclaim` rule each, with what it selects and frees). Sizes are per item: APFS clones share \
         blocks, so totals are an upper bound of what deleting frees. `kinds` filters: device, image, runtime, snapshot, \
         recording, cache. Sizes are walked in parallel, each directory once, only for what is listed (#1546), and the call \
         reports each item measured as it goes; `sizes: false` lists without measuring (no `bytes`, totals count items only, \
         `sizes: false` in the reply)",
    ),
    (
        "reclaim",
        "items?, unused_days?, orphaned?, broken?, created_by?, kinds?, platform?(android|ios), dry_run?(true), plan_token?, confirm?",
        "Free disk by a rule or a list (#1495), in two steps. The default is a dry run: the plan (`selected` with each item's \
         `action`, `kept` with why, `reclaimable_bytes`, a `plan_token`). Rules, all that are given must hold: `unused_days` (last \
         used that long ago; an item with no last use never matches), `orphaned` (an image or runtime no device uses, or a device \
         or golden whose image or runtime is known to be gone; unknown is never orphaned), `broken` (broken AVD stubs), `created_by` (an AVD's `simee.created_by` or a \
         `storage_mark` tag); `kinds` and `platform` narrow; `items` names ids or paths. Never selected: a running device or one \
         whose state is unknown, anything kept (`storage_mark`), a device in a link, an image or runtime something uses. Running it \
         takes `dry_run: false`, `confirm: true` (a person's yes: the CLI asks, the MCP server confirms) and, for a rule, the \
         plan's `plan_token` (a selection that changed since runs nothing: `status: replanned`). Devices go through `delete`, \
         stubs are removed after a fresh check, recordings through `recording_delete`, images, runtimes, goldens and caches \
         through `tooling_cleanup` limited to them (its pins, lock file, Xcode pairings and policy still apply). Per item \
         `status`: `deleted`, `failed`, `kept`, `skipped`, or a `tooling_cleanup` status. A parameter it doesn't take is refused, \
         never ignored (`kind` for `kinds` would widen the rule; so is a `set` other than the default set's, as it reads every \
         set), and `storage`'s suggestions are rules in these keys, so one passed back selects what it counted",
    ),
    (
        "storage_mark",
        "items, keep?, created_by?, platform?(android|ios)",
        "Mark items `storage` lists (#1495): `keep: true` keeps them out of every `reclaim` (any kind: devices, images, \
         recordings, stubs), `created_by` tags who made them (`test`, `lane`: what `reclaim {created_by}` selects; empty clears \
         it). An id `storage` doesn't list (among `platform`'s items when given) is refused and nothing is marked; a mark already \
         there can still be cleared. Kept in `<state dir>/storage/marks.json`",
    ),
    (
        "tooling_setup_plan",
        "platform?(ios), xcode?, runtimes?, select?",
        "Plan a guided Apple setup (#1357; macOS only): reads what the host has (Homebrew, `xcodes` and `aria2c` with their versions and \
         what each is for; every Xcode with its license and first-launch state and the runtimes its SDKs are paired with; the \
         `xcode-select` path) and returns the exact commands that would run, in order, in `steps` (`id`, `what`, `command`, `sudo`, \
         `installs`, `accepts`), every license they accept by name in `licenses` (the Xcode and Apple SDKs Agreement, with its version \
         when known), `notes` and a `plan_token`. Installs, accepts and runs nothing; it saves the plan under its token in \
         `<state dir>/tooling/setup/plans/` (0700; the newest 20, none older than a day), which a run checks its token against. `xcode` names a release to set up (`26.4`; installed with \
         `xcodes install --experimental-unxip --no-superuser`, aria2 when present); without it, the Xcode simee uses, or the newest \
         installed (`blocked` when there is none). Homebrew, xcodes and aria2 are planned only when an Xcode is to be installed: \
         `brew install` of what is missing (homebrew/core only, into the detected brew's prefix), and when brew is missing Homebrew's \
         official installer from the default branch of github.com/Homebrew/install, downloaded first with `curl -fsSL -o` to \
         `<state dir>/tooling/setup/homebrew-install.sh` (a failed download stops the run) and then run with `NONINTERACTIVE=1`. Then `sudo xcodebuild -license accept` and `-runFirstLaunch` where needed, `sudo xcode-select -s` with `select: true`, \
         and `xcodebuild -downloadPlatform` for each of `runtimes` (iOS, watchOS, tvOS, visionOS; default iOS) not paired with an \
         installed runtime. Nothing is bundled: every command is the user's own tool",
    ),
    (
        "tooling_xcode",
        "developer_dir?, unpin?",
        "Which Xcode simee uses, and a pin for it (#866, part of #834; macOS only): with no parameters it reads `pin` (the saved developer directory and whether it still exists and has SimulatorKit, or null), `in_use` (the directory simee and its children use, `source` and `reason`) and `installed` (every `Xcode*.app` in `/Applications` and `~/Applications`). `developer_dir` (an Xcode app or its `Contents/Developer`, absolute, with SimulatorKit) saves it as simee's own pin in `<state dir>/xcode-pin`; `unpin` removes it. The order is `DEVELOPER_DIR` (an explicit environment always wins), the pin, the `xcode-select` selection, then the newest installed Xcode; a pin whose Xcode was removed is passed over and `reason` says so. simee exports the choice as `DEVELOPER_DIR` to every child (`xcrun`, `simctl`, compilers), so nothing system-wide changes: no `sudo`, no `xcode-select -s`. A pin applies to the next call of every process, a running device keeps the Xcode it booted with. Returns `changed` for a set or unpin",
    ),
    (
        "tooling_setup",
        "platform?(ios), xcode?, runtimes?, select?, plan_token",
        "Run a reviewed guided-setup plan (#1357; macOS only): the same options as `tooling_setup_plan` and its `plan_token`, which is \
         the one consent for everything the plan lists, the Homebrew install and the licenses it accepts included. A token that isn't \
         the plan's, or options that differ, run nothing and return the new plan as `status: replanned`; a plan that is a part of the \
         reviewed one (steps done since) runs what is left, the rest `already_done`. Steps run in order without prompts (`HOMEBREW_NO_ASK=1` \
         where `HOMEBREW_ASK` is set); one that needs root runs as `sudo -n`, and when sudo wants a password the run stops with \
         `needs_terminal` and the command to type in your terminal, then repeat the call with the same token. simee never handles an \
         Apple ID: when xcodes has no session the run stops with `needs_sign_in` (run `xcodes signin` in your terminal). One run at \
         a time: a second while one runs is refused. Each step runs in its own process group; a cancelled call sends it SIGINT, then \
         SIGTERM and SIGKILL 5 s apart. Per step `status`: `done`, `already_done`, `needs_terminal`, `needs_sign_in`, `failed`, \
         `cancelled`, `not_run`; `licenses_accepted` (name, `license_id`, Xcode version and build, time) and every step (a failed \
         one with its exit and reason) are logged to `<state dir>/tooling/setup/log.jsonl` (0600)",
    ),
    (
        "tooling_policy",
        "download?(ask|auto|never), apply?(ask|auto|never), delete?(ask|auto|never), window?, lock?, snapshot_lock?",
        "The approval policy for simee's tooling updates and cleanup (#863), per action class (download, apply, delete): `ask` (a \
         person says yes: the CLI prompt or --yes, the MCP confirmation), `auto` (no prompt), `never`. Everything asks by default. \
         `auto` takes effect only with a lock file naming the exact revisions (`snapshot_lock` writes one from what is installed, \
         and never overwrites one; `lock` names another file): without one the class still asks, and `effective` says so. `apply` \
         is auto only while no device uses the target, or inside `window` (HH:MM-HH:MM local; `none` clears), `delete` only for \
         what nothing references or uses and the lock doesn't name; a pinned package is never changed. With no parameters it \
         reads: the policy, what each class does now, the lock's drift from what is installed, and the pins",
    ),
    (
        "tooling_pin",
        "item?, unpin?",
        "Hold an installed package back from updates and cleanup (#863), like a package manager's pin: a system image's id, \
         `platform-tools`, `simee-renderer`, or an iOS runtime build as `<os>:<build>` (`ios:23A343`, also held back from stage and cleanup). The SDK's own `emulator` package isn't managed, so isn't pinned. `unpin` releases it; \
         with no `item` it lists the pins",
    ),
    (
        "device_types",
        "platform?; iOS: set?",
        "List device types. Android: the hardware a new AVD follows (phone and tablet, the foldables pixel_fold and surface_duo, \
         and the SDK definitions for Wear OS, TV, Automotive and Android XR's headset and glasses), each with its screen, the scale \
         its dpi over 160; `create` takes its form factor, and a foldable's identifier as `device`",
    ),
    (
        "create",
        "name, platform?(ios|android), form_factor?, admission?(ignore|refuse), created_by?, companion?, kind?; iOS: device_type, runtime, profile?(slim|automobile), set?; Android: system_image, device?(pixel_fold|surface_duo)",
        "Create a device. form_factor is checked against the device type (iOS) or the system image (Android) and shapes a new AVD. \
         iOS: profile writes that set of daemons off before the first boot (`automobile`: wallpaper, widgets and Live Activities, \
         as AutoMobile provisions a simulator; returned as `profile` with `applied` and `reason` on every runtime: `true` on iOS 18.6 and newer (measured to read the file), \
         `false` when nothing was written (iOS 18.0, whose launchd doesn't read that file, or a failed write, also `preset_error`) and `null` \
         on runtimes not measured (iOS 18.1 to 18.5, iOS 17 and older, tvOS, watchOS, xrOS), where the file is written but `boot` with \
         the profile applies it for certain). \
         created_by tags the new device with who made it (`test`, `lane`: lowercase letters, digits, - and _), what \
         `reclaim {created_by}` selects (#1495): an AVD's `config.ini` `simee.created_by`, a simulator's `storage_mark` tag; \
         returned as `created_by`, and a tag that can't be written deletes the new device again. \
         companion links the new device to that one as `link {devices, kind}` does (kind as there, inferred when left out), \
         returned as `link`; the companion must exist first, and a link that fails deletes the new device again. \
         Returns the device with `admission`, what booting it would do to the host (as `admission_check`); admission refuse fails \
         fast, creating nothing, unless the verdict is admit",
    ),
    (
        "delete",
        "device; iOS: set?",
        "Delete a device. Every link it is in goes first (each peer's copy, CoreSimulator's pair), so none is left broken: \
         returns null, or `unlinked` (the link ids) and `teardown` as `unlink` returns them when it had links; \
         an unlink that fails leaves the device in place",
    ),
    (
        "boot",
        "device, companions?(false), timeout_s?, admission?(ignore|refuse|wait), admission_timeout_s?; iOS: env?, shaped?, settle?, settle_cpu_pct?, settle_window_s?, \
         settle_foreground?(true), settle_timeout_s?, profile?(slim|automobile), set?; Android: audio?(false), camera_back?, camera_front?",
        "Boot and wait until finished. iOS: env (launchd environment), shaped (network shaper), settle (wait for the CPU to \
         settle), profile (daemons left off). Android: audio plays on the host; camera_back and camera_front link a camera first. \
         companions also boots its linked devices, phone first, as one group. Returns `admission`: refuse fails fast unless \
         admitted, wait waits",
    ),
    (
        "boot_many",
        "devices?, concurrency?, timeout_s?, admission?(ignore|refuse|wait), admission_timeout_s?; iOS: clone_from?, count?, env?, shaped?, \
         settle?(default true), settle_cpu_pct?, settle_window_s?, settle_foreground?(true), settle_timeout_s?, profile?(slim|automobile), park_spare?, set?; \
         Android: first_port?(5554)",
        "Boot several devices of one platform, at most `concurrency` at once (default: a quarter of the host's CPUs, at least 2), each as \
         `boot` does (iOS: a slot is held until the device settles, unless settle is false); returns each device's timings or error, \
         failed and unsettled counts, and the time until all were done. iOS: clone_from (a golden, see `golden_ensure`) and count instead of \
         devices make count clones of the golden first (`cloned`: each clone's device, name and clone_s) and boot those; a boot \
         that fails as a whole deletes them again. A golden named in devices is refused. park_spare parks the last n devices of the list once \
         they settle (each entry's `parked`, as `park` returns, or `park_error`; `parked` counts them). Android: each on its own console port from first_port up (within SIMEE_EMU_PORTS when set). \
         Returns `admission` for the devices not running yet (as `admission_check`): admission ignore, the default, only reports it; \
         refuse fails fast unless the verdict is admit; wait paces the boots, starting as many as the host admits and asking again \
         every 5 s, and returns `pacing` (each start and wait); devices not admitted within admission_timeout_s (600) are not \
         started and fail with the reason. Linked devices listed together are one unit, phone first: admitted and paced whole",
    ),
    (
        "park",
        "device, force?(false), set?",
        "Park a booted, settled spare: SIGSTOP every process under its launchd_sim (never launchd_sim), pass after pass until none \
         is new, recorded by pid and start time in simee's state, so it costs the host about nothing. Refused for a device that \
         isn't booted, or doesn't settle within 30 s, unless force, and (busy) while a call on it runs in this process. While \
         parked, a `simee serve` or `simee mcp` stops new processes every 5 s (elsewhere `note` says nothing does); a method that \
         needs the device running unparks it first, info, screen and screenshot answer from the host with parked: true (processes answers as usual), \
         and anything outside simee that talks to the device hangs. Pays off after about 5 minutes (docs/farm.md). Returns \
         stopped, procs, passes, gone and stop_ms",
    ),
    (
        "unpark",
        "device, ready?(true), ready_timeout_s?(30), set?",
        "Unpark a device: SIGCONT each recorded process whose start time still matches, then any process under its launchd_sim still \
         stopped, and drop the record. With ready, wait until none of its processes is stopped, it answers inside (its app list) \
         and its resume burst is over. Returns parked (whether it was), continued, recovered, gone, cont_ms, parked_s, and ready_ms \
         (null without ready) or ready false with ready_error",
    ),
    (
        "admission_check",
        "platform(ios|android), form_factor?(phone), count?(1)",
        "Whether the host can take `count` more devices of a platform and form factor now: each one's predicted cost while booting \
         and idle (CPU % of a core and memory: docs/benchmarks.md's numbers until this process has seen idle devices of the kind \
         running, then this host's), what they would do to memory used and the 1-minute load, and an admit/hold/backoff verdict \
         (the `host` verdict, which still applies, and the prediction: hold at 85% memory used or the host's load limit, back off \
         at 95%) with every reason and how many of them are admissible now. `boot`, `boot_many`, `create` and `clone` return the \
         same as `admission`",
    ),
    (
        "scene_get",
        "",
        "The 3D device view's scene, which this process owns and the desktop draws (#156): `revision` (rises with every change), \
         `camera` (`yaw` and `pitch` in degrees, `zoom` in stops, `pan_x` and `pan_y` in slot heights, `one_to_one` 0 to 1), \
         `devices` (each device turned or with a hinge set: `flip`, `spin` in quarter turns clockwise, `hinge` in degrees), `duration_ms` (how \
         long the last change should take, null for the view's own) and `views` (the names `scene_set` takes)",
    ),
    (
        "scene_set",
        "view?(three_quarter|front|side|back|face), yaw?, pitch?, zoom?, pan_x?, pan_y?, one_to_one?, device?, flip?, spin?, hinge?, duration_ms?, reset?",
        "Changes the 3D device view's scene (#156); what isn't given stays, and a value past its limit lands on it (pitch ±80°, \
         zoom ±2 stops, pan_y ±0.5, pan_x ±2, less in a narrow window). `view` sets a saved view first, then `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y` and \
         `one_to_one` override it. `flip` (turned over) and `spin` (absolute quarter turns clockwise, any whole number) are for \
         the device `device` names (resolved like any method's, and it must exist). `hinge` (degrees, within the device's \
         body's range; a foldable only) draws its hinge at that angle and folds the device there with `fold`, as the window's \
         hinge drag does: the answer carries `fold`'s, or `fold_error` when it didn't fold (a device that isn't running), and \
         the scene keeps the angle either way. `duration_ms` (at most 10000) asks the desktop to take that long to get there (and an iPhone Duo's fold to sweep that long); `reset` returns \
         the default scene first. Returns the scene as `scene_get`; a change that changes nothing keeps the `revision`. The \
         desktop follows the scene, and its own drags and keys write back to it",
    ),
    (
        "scene_play",
        "script?|demo?(phone_tour|foldable_tour|dual_screen|row), device?, devices?, dry_run?, stop?, status?",
        "A scripted run of the 3D scene (#254): a timeline of `scene_set` changes, each with a start and a duration, so a device rotates, \
         flips, folds to hinge angles and flips while it folds, the way a product demo does. `script` is `{name?, device?, steps: [...]}` \
         (or just the steps): a step takes `scene_set`'s `view`, `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y`, `one_to_one`, `flip`, `spin`, \
         `hinge` and `reset`, plus `duration_ms` (default 1000, at most 10000), `at_ms` (when it starts; else when the step before ends), \
         `with_previous` (starts with the step before: a flip while folding), `wait_ms` (a pause) and `device`. `demo` plays a built-in one: \
         `phone_tour`, `foldable_tour` (closed, tabletop, flat and back, flipping mid-fold), `dual_screen` (through the tent and all the \
         way back) or `row` (each of `devices` in turn). A `hinge` step folds the guest as `scene_set` does and the screen reflows; camera, \
         `flip` and `spin` steps are only drawn. The timing is the plan's alone (one clock from the first call), so a run records the same \
         way twice; the desktop follows the scene and eases each change. `dry_run` returns the timeline without playing it; `status` says \
         how far the run is, and `stop` ends it at its next step (the scene stays where it is). One run at a time per process",
    ),
    (
        "scene_describe",
        "device, width?(1280), height?(800), hinge?; iOS: set?",
        "One device's 3D scene as the desktop's 3D view frames it in a slot of `width` x `height` pixels (#156), from the scene \
         `scene_set` keeps: `body` (the type's `id`, `name`, `source` published or generic with its `note`, `size_mm`, \
         `foldable`, `hinge_range`), `finish` (`choice` as `device_finish` saved it, surfaces and colors), `environment` (as \
         `environment` reads it), `camera` and `turn` (as `scene_get`), `placement` (the screen the frame shows on, its face, \
         the body's roll in quarter turns and the hinge angle), `screens` (each screen's pixels, ppi, size and `rect_mm` on the \
         body: left, right, bottom, top, mm from its center, y up) and `projection`: `view_proj` (16 numbers, column-major, world mm \
         to clip space with depth 0 to 1), `eye_mm`, `fovy_deg`, `flat_screen` (where the flat view draws the screen: x, y, w, h) \
         and `screen_corners` (the live screen's corners in the slot, null when it faces away). `hinge` (degrees, within the \
         body's range) draws a foldable's hinge at that angle, else the one `scene_set` keeps for the device. A running device's screen size picks the screen (a folded \
         foldable's cover) and the roll (landscape)",
    ),
    (
        "scene_render",
        "device, width?(1280), height?(800), hinge?, transparent?, frame?(true), path?; iOS: set?",
        "A software render of `scene_describe`'s scene as PNG (#156): the device's body in its finish under the scene's camera \
         and turn, with the device's screenshot on its screen while it runs (`frame` false, or a device that isn't running: dark \
         glass, and `frame_error` says why). On the stage's color, or `transparent`. PNG to `path`, else base64 in `png`, as \
         `screenshot`; returns `body`, `frame` (whether the screen shows the device's) and `scene_revision`. Studio light \
         only: none of `environment`'s glare or weather, and not the desktop's GPU pixels. Needs no window or GPU",
    ),
    (
        "scene_locate",
        "device, x, y, width?(1280), height?(800), hinge?; iOS: set?",
        "Where a point of `scene_render`'s picture lands on the device's drawn screen (#156): `x` and `y` are pixels of the \
         `width` x `height` slot from its top-left, cast as a ray through the drawn body as the desktop's pointer is, so a tilted, \
         turned, spun or half-folded device needs no case of its own. Returns `on_screen`; on it, `uv` (0 to 1 across and down \
         the upright frame), `x` and `y` (the device's pixels, what `tap` takes) and `screen` (its `width`, `height` and \
         `display`). Off the screen, or on one turned away, edge on or behind another part of the body: `on_screen` false",
    ),
    (
        "scene_tap",
        "device, x, y, width?(1280), height?(800), hinge?, hold_ms?; iOS: set?",
        "Taps the device where a point of `scene_render`'s picture lands on its drawn screen (#156): `scene_locate`'s pixel, \
         then `tap` there, held `hold_ms`. Returns what `scene_locate` does. A point that isn't on the screen is refused and \
         taps nothing",
    ),
    (
        "farm_status",
        "iOS: set?",
        "The farm on this host, shared by every simee process: `ceiling` (null: none), `running` and `devices` (every simulator and \
         emulator running, as devices_usage labels them), `queue` (the boots waiting with admission wait, in order: position, pid, \
         method, devices, state waiting or booting, waited_s, booting_s) and `headroom` (per platform, how many more phones the host \
         admits now, ceiling included, and the verdict and reasons for one more)",
    ),
    (
        "farm_ceiling",
        "ceiling?",
        "Read or set the farm's ceiling: at most `ceiling` devices running on this host, for every simee process (0 clears it; none \
         is set by default). Admission applies it: a boot past it is held (admission wait waits, refuse fails) with the reason. \
         Returns ceiling",
    ),
    (
        "settle",
        "device, cpu_pct?, window_s?, foreground?(true), timeout_s?(600); iOS: set?",
        "Wait until a booted device is quiet: its processes under cpu_pct (10) % of a core for window_s (10) s (foreground, the default: \
         only foreground-QoS CPU counts), SpringBoard running; returns settle_s, cpu_pct, foreground_cpu_pct and background_cpu_pct, and cpu_s and background_cpu_s (CPU-seconds used since the first sample). \
         Android: the guest's processes and kernel threads from /proc over adb, once a second on the guest's clock (the probe's own \
         shell left out), all of it foreground (no QoS split: background_cpu_pct is 0), with sys.boot_completed and system_server \
         running in place of SpringBoard",
    ),
    (
        "profile",
        "device, name(slim|automobile; automobile: iOS), undo?; iOS: set?",
        "Turn a named set of daemons off on a booted device (iOS: disabled in its launchd database and stopped; Android: packages \
         disabled for user 0, `pm disable-user`; both stay off across reboots), or with undo back on (iOS: from the next boot, \
         except the jobs another applied profile holds or that were disabled before, returned as `kept`; a shut-down device's \
         `create` preset is undone in its overrides file; Android: at once); returns how many changed, those that failed and \
         those that weren't loaded (Android: not on this image). \
         Android's slim: Device Health Services, Digital Wellbeing, Data Restore Tool and Google Partner Setup (savings not yet measured). \
         iOS's automobile: what AutoMobile turns off in every simulator it creates (PosterBoard, chronod, liveactivitiesd)",
    ),
    (
        "clone",
        "device, name, admission?(ignore|refuse), created_by?; iOS: set?",
        "Create a device as a copy of a shut-down one. iOS: a simulator (data, settings, apps; APFS clones of its files); Android: an AVD \
         from a golden that has booted under simee (copy-on-write clones of its disks). A booted-once template's copies skip the \
         first-boot work. created_by tags the copy as `create`'s does (#1495); the template's own tag never carries over. Returns \
         the copy with `admission`, as `create` does",
    ),
    (
        "golden_ensure",
        "device_type, runtime, name?, rebuild?(false), timeout_s?, settle_cpu_pct?, settle_window_s?, settle_foreground?(true), \
         settle_timeout_s?, set?",
        "The golden of a device type on a runtime in the device set (#1100): the device farm clones are made from (`boot_many \
         {clone_from, count}`). Returns the recorded one while it is valid (`built: false`); otherwise creates it, boots it once \
         until it settles, shuts it down and records it in `<state dir>/ios-goldens.json` with the runtime's identifier and build, \
         the Xcode, the date and its UDID (`built: true`, `build_s`, the boot's timings). A golden whose runtime build changed, or \
         whose device is gone, is stale: deleted and rebuilt (`replaced` says why); rebuild forces that. One build at a time per \
         host; a boot that doesn't settle deletes the device and fails. `devices` labels goldens, `tooling_inventory` lists them \
         as `ios_golden`, `tooling_cleanup` never offers them and `boot_many` never boots one",
    ),
    (
        "golden_list",
        "set?",
        "The goldens recorded for the device set (`golden_ensure`): UDID, name, device type, runtime and build, Xcode, \
         created_unix, and whether each can still be cloned (`valid`, else `stale_reason`)",
    ),
    (
        "rename",
        "device, name; iOS: set?",
        "Rename a device, running or not (iOS: `simctl rename`; Android: the AVD's display name, its id staying). The name is trimmed, \
         at most 100 characters, with no control, format or invisible character, not `booted`, a UDID's shape or any device's id, and unique among the platform's devices ignoring case",
    ),
    (
        "export",
        "device, to; iOS: set?",
        "Pack a shut-down device into a portable bundle at `to` (a .tar file, else a new directory) with no host path in it: \
         manifest.json and content-addressed chunks (1 MiB, BLAKE3, each LZ4-compressed; zero ranges stored as extents). \
         Android: an AVD that has booted under simee (its simee disks, config.ini without host paths, boot.prop) and \
         its system image's identity. iOS: the simulator's data directory (settings, apps and their containers, keychain) \
         as data/, its directories, symlinks and modes in the manifest's tree, without the contents of Library/Caches \
         and tmp (listed in `left_out`) or the symlinks an import refuses and the names holding an ignorable character (a zero-width joiner, a variation selector), which are dropped, a directory with its subtree, each listed in `dropped`, and its device type and runtime \
         (identifier and build); only reads the device, refusing one that is booted or a `to` inside it. Captures disks, \
         not RAM (resume is a cold boot). Records the device's links as hints (`links`: kind, its role, each peer's platform, \
         name, form factor and system image or runtime); the link itself doesn't travel. Returns sizes, the identity and the secrets inventory",
    ),
    (
        "app_export",
        "device, bundle_id, to, include?; iOS: set?; Android: root?",
        "Pack one app into a portable bundle at `to` (a .tar file, else a new directory; the device bundle's format with `app` in \
         its manifest): the parts `include` names (a list of binary, data, prefs, external; default binary and data; `keychain` is \
         refused with the reason). Android (`bundle_id` is the package; `package` is accepted too): binary is the APK set \
         (`pm path`, base and splits), data the app's data directory and external its `sdcard/Android/data` directory, as `tar` \
         with each file's owner and mode in its headers, caches and the `lib` link left out, any link that leaves the app's files \
         and any path a bundle can't hold dropped and listed in `dropped`; prefs only `shared_prefs`. The files are reached with \
         `run-as` for a debuggable app, otherwise as root (adbd's, `su 0`, or `adb root` only with `root: true`); a release app \
         on an image with no root is refused, and the answer's `access` says which way was used. At most 512 MiB a part. iOS: \
         the app's bundle container (the signed .app), data container and the group containers it is entitled to, as the \
         device lays them out, less each container's Library/Caches and tmp contents and its metadata file; prefs is \
         Library/Preferences alone; a system app has no binary to export. Needs no shut-down device; stop the app first for a \
         consistent copy (a file that changes while it is read fails the export). The bundle's `secrets` lists each part that can \
         hold sign-in state, each excludable by leaving it out of `include`. Returns the parts, version, access, sizes and `dropped`",
    ),
    (
        "app_import",
        "device, from; iOS: set?; Android: root?",
        "Put the app a bundle `app_export` wrote into this device, of the same platform: the app is stopped, its binary installed \
         when the bundle has one (Android: `adb install-multiple -r`, so the signature check stands; iOS: `simctl install` on a \
         booted device), its data replaced and its preferences laid over. Android: each part is read back through the same \
         gate as the export (a path or link that leaves the app's files is dropped and listed in `skipped`), the data directory is \
         emptied but for `lib`, the tar unpacked as `run-as` or root, then, as root, every file given the destination's own uid \
         (the uid differs per device) and relabeled with `restorecon`; refuses a device whose API level is older than the \
         export's, and an app that is neither in the bundle nor installed. iOS: finds the destination's own containers by the \
         identifier in their metadata (a container's UUID belongs to its device), starts the app once when it has no data \
         container yet, replaces what is in each, keeps the device's metadata files, and skips a group container the device \
         doesn't have yet (`skipped`); refuses an older iOS than the export's. Returns what was applied, skipped and installed",
    ),
    (
        "import",
        "from, name, created_by?; iOS: set?; Android: allow_mismatch?(false)",
        "Create device `name` from a bundle `export` wrote, on the platform its manifest names (`platform` only checks it). \
         Checks every chunk and file hash and writes nothing unless it all succeeds. Android: finds the system image by \
         content (API, tag, ABI, revision, BLAKE3 of its images, fingerprint) and refuses, naming what to install, when none \
         matches (allow_mismatch: use another installed revision of the same API, tag and ABI, named in `mismatch`); drops \
         config.ini keys holding host paths (listed in `dropped`); keeps the exported device's guest identity (ro.serialno, \
         android_id). iOS: finds the runtime by identifier and build and refuses, naming what to install, when it isn't \
         installed; creates a simulator of the bundle's device type on that exact build in the set and puts the bundle's \
         data directory in as its own (a new UDID; the keychain and app data come along). Before it makes the device, it \
         refuses a tree with a path or symlink target holding an ignorable or format code point (a zero-width space, a \
         bidi control), a target over 1023 bytes, two paths that are one on a case-insensitive volume (case, ß and ss, and \
         Unicode normalization folded) or a path under a symlink in any such spelling, and a symlink that resolves out of \
         data/ (following the tree's own symlinks, at most 32, only as the tree spells their names) or to a host path: an \
         absolute target, compared folded with // and . collapsed and /System/Volumes/Data read as /, under or holding \
         /Users, /Volumes, /tmp, /var/tmp, /var/folders (or their /private forms), /Library/Caches, /opt/homebrew, \
         /Applications or /.vol, or with a `..`. It writes nothing through a symlink. An iOS bundle carries app executables and data its apps \
         trust: import one as you would run its code. Links nothing: the bundle's link hints come back as `relink_hints`, to `link` again. \
         created_by tags the new device as `create`'s does (#1495), returned as `device.created_by`; the bundle's own tag never carries over",
    ),
    ("shutdown", "device; iOS: set?", "Shut down"),
    (
        "erase",
        "device; iOS: set?",
        "Erase content and settings (shut down first). Android: simee's user data (the userdata, cache and metadata disks in \
         `<avd>/simee/`) is removed and cloned again from the image's golden when one has the AVD's shape, so the next boot is \
         warm; without one the next boot is a first boot. The AVD keeps its name and config, and the stock emulator's own files \
         are left alone (its `-wipe-data` clears them)",
    ),
    // Device links (docs/design/device-links.md); iOS watch pairs are CoreSimulator's (#423), headset-phone and Android watch-phone links simee's own
    // records (#535, #445).
    (
        "link",
        "devices?, kind?(watch-phone|car-phone|headset-phone|network), ports?, active?, link?; iOS: set?",
        "Link devices that work together. kind is inferred from the form factors (watch + phone: watch-phone; vision + phone: \
         headset-phone); other form factors are refused, naming each device. iOS \
         watch-phone: a CoreSimulator device pair (as `simctl pair`), kept in the device set, so it outlives the server and a host \
         reboot; a watch already paired with another phone is refused; active true makes it the phone's active watch (as \
         `pair_activate`). Android watch-phone (Wear OS, both running, the phone first): the phone forwards a host port to the \
         companion app and the watch reverses to it (`adb`), then the companion pairs; a consent screen on the phone leaves it \
         pending, with needs saying so; saved in links.json (port, node), the bridge rebuilt when a device boots or the server \
         starts; active is ignored. headset-phone (a visionOS or Android XR headset \
         with a phone of the same platform): saved in each member's links.json; on iOS mechanism network (simulators share the \
         host's network: a port one listens on is 127.0.0.1:<port> in the other); on Android mechanism net-forward: ports \
         ({\"<device>\": [8080]}) names the ports members listen on, each forwarded to a host port (`adb forward`) that the other \
         device dials at 10.0.2.2:<host_port> (the host at 127.0.0.1); linking again adds a forward a stopped member lacked and forwards a dropped one (a reboot, an adb server \
         restart) again on its saved host port, never another (the peer dials it): when something else holds the port the link is \
         broken and `link` says so (`unlink` and `link` again for a new port). Android XR glasses with an Android phone get mechanism bt-netsim: each member's emu bridges its Bluetooth \
         to the link's own netsimd at boot (a running member restarts to join; pending until both did), then the phone's Glasses app pairs them (needs says how; \
         bluetooth: group, each member's address, paired). network (kind network, 2 to 16 devices of either platform, each a peer): saved in each member's links.json; mechanism net-forward when one is Android (ports names Android members only: a simulator listens on the host's network, 127.0.0.1:<port> to simulators and 10.0.2.2:<port> to Android ones), else network (simulators alone: nothing forwarded). Android Automotive links are not yet (#439). Linking devices that are \
         linked returns their link; link (an id) names an existing one. Returns `link`: id (a pair's UUID, or lnk-…), kind, \
         mechanism (coresim-pair, network, net-forward, adb-forward, bt-netsim), state (active: both booted and, for a pair, connected; pending: a member \
         is shut down, the pair isn't connected yet or a port isn't forwarded; broken: a member is gone; Wear OS: a member not running or the bridge down) with reason, needs (Wear OS and bt-netsim: what a person must do), since, active \
         (watch pairs; null otherwise), members (device, name, platform, role, running) and, for net-forward, forwards (device, \
         port, host_port)",
    ),
    (
        "unlink",
        "link?, device?, kind?; iOS: set?",
        "Remove a link (link, an id) or every link of device (of kind). iOS watch pairs: CoreSimulator unpairs it (as `simctl \
         unpair`) and may shut the watch down and erase it while doing so. headset-phone: its forwards are removed and every \
         member's copy. Wear OS: the bridge is taken down; a stopped member keeps a tombstone its next boot applies. Returns unlinked (the ids) and teardown, one entry per link: id, and for a pair watch and shut_down (the \
         watch ran and was shut down); error when a step failed; an `error` beside them when a lock timeout or another step stopped the rest of a `device` unlink (the links already unlinked are still listed)",
    ),
    (
        "links",
        "device?, kind?, state?(pending|active|broken); iOS: set?",
        "Every link (of one device, of a kind, in a state), each as `link` returns it, its state derived now from the device set, \
         the saved links and whether each member runs (no device I/O, except that a Wear OS pair is read from its guests: a bridge the adb server dropped shows as broken, and link_status rebuilds it)",
    ),
    (
        "link_status",
        "link?, device?; iOS: set?",
        "One link (by id, or the one device is in) as `links` shows it, probed now, with checks, each with ok and detail: whether \
         each member exists and runs; for a watch pair whether CoreSimulator has it connected and whether it is the phone's active \
         watch; for a headset-phone on iOS the host network; for net-forward whether each forward is still the adb server's and \
         whether something in the device listens on its port (a forward gone or a port nothing listens on yet leaves it pending; a gone forward whose host port something else now holds leaves it broken); for a Wear OS pair the bridge (rebuilt first when both run and it is gone) and whether the phone lists the watch connected",
    ),
    // The performance store (#664, perf.rs): history by device id, not resolved against running devices.
    (
        "perf_series",
        "device, metrics, app?, from?, to?, last_s?, step_s?",
        "A device's recorded metrics over a window (Unix ms; default the last 900 s), with overlapping records",
    ),
    ("perf_metrics", "device?", "Recorded metrics per device and the span of each tier"),
    ("perf_records", "device?, kind?, app?, from?, to?", "List performance records (traces, hangs, audits)"),
    ("perf_record", "id", "One performance record's manifest"),
    ("perf_record_open", "id", "Open a performance record's artifact in its tool on the host"),
    ("perf_record_delete", "id", "Delete a performance record"),
    // Memory artifacts (#686, mem_artifacts.rs): the dumps and reports the memory tools keep, records of the same store.
    (
        "mem_artifacts",
        "device?, bundle_id?, kind?",
        "List the heap dumps and reports the memory tools kept (an Android hprof, an iOS memgraph, a report's text), newest first: \
         each with its device, app, kind, tool, time (Unix ms), size and host path, and the total against the budget \
         (`SIMEE_MEM_ARTIFACTS_GB`, 4: the oldest go first). kind is hprof, memgraph or mem_report",
    ),
    (
        "mem_artifact",
        "id, content?, max_bytes?",
        "One kept memory artifact: its manifest and host path, and with content (the default) its text (a report, at most \
         max_bytes, 1 MiB by default) or its bytes as `base64` (a dump within max_bytes), else a note to read `path`",
    ),
    ("mem_artifact_delete", "id", "Delete a kept memory artifact and its file"),
    (
        "perf_retention",
        "raw_h?, mid_d?, long_d?, records_gb?",
        "Read or set how long performance data is kept; setting deletes what the new limits drop (`records_gb: 0` every record)",
    ),
    // Budgets, baselines and regression checks over the store (#670, perf.rs).
    (
        "perf_check",
        "device, budget | baseline, app?, from?, to?, last_s?, fail_on?(error|warning|never), tolerance?, min_samples?(10), allow_inexact?, max_host_load?(1.0), form_factor?, platform?(ios|android)",
        "Hold a window of a device's recorded metrics to a budget (TOML or JSON, inline or a path) and/or a saved baseline: \
         each rule's value, limit, baseline delta and verdict (pass, warn, fail, not_evaluated with why), and an overall verdict; \
         a failed check is kept as a budget_breach record over the window",
    ),
    (
        "perf_baseline",
        "device, name, from?, to?, last_s?, metrics?, app?, ttl_d?(30), weight?, replace?, max_host_load?(1.0)",
        "Save a window's statistics per metric, with their noise, as a named baseline perf_check compares with; an unexpired one \
         of the same name takes the window folded in at `weight` (0-1], and is refused otherwise unless `replace: true` starts \
         it over; trusted for `ttl_d` days",
    ),
    ("perf_baselines", "device?, name?", "List saved baselines (one device's), or one baseline's statistics with `name`"),
    (
        "screen",
        "device, display?(main|outer|inner|carplay|car); iOS: set?, panel?",
        "Screen size in pixels: the space tap, swipe and touch take, upright as screenshot is (iOS panel: unturned)",
    ),
    (
        "safe_area",
        "device; iOS: set?",
        "The screen's safe area for its orientation now: insets (top, left, bottom, right) and the cutout's bounding rects \
         (cutouts) in the screen's pixels as it shows (width, height, rotation), with insets_pt and cutouts_pt in points (iOS) \
         or dp (Android) at scale pixels each, and source: os (Android: the window manager's insets state over adb, the \
         largest status bar, navigation bar, caption bar or cutout inset per side, as an app's systemBars() | \
         displayCutout() gets; cutout_path the cutout's own path and bounds), measured (iOS: what a full-screen app's \
         safeAreaInsets and UIScreen's exclusion area were on a booted simulator of the device type, on the runtimes in \
         measured_on, with a note on another runtime; iOS computes them inside an app, out of a host's reach) or model (simee's screen model, with a note saying why)",
    ),
    (
        "screenshot",
        "device, path?, display?(main|outer|inner|carplay|car), scale?, max_size?, format?(png|jpeg|raw), quality?, simulate?(protanopia|deuteranopia|tritanopia|achromatopsia|blur), severity?; iOS: set?",
        "PNG to path, else base64 in `png`; display car: Android Auto's head unit, see car_start. For an agent, a scaled JPEG \
         (max_size 1024, format jpeg) is a small fraction of the full PNG: scale (0-1] or max_size (longest side, 0: full) \
         shrinks it, format jpeg (quality 1-100, default 80) puts the bytes in `jpeg` and adds `format`; format raw (#121) skips the encode: tightly packed 8-bit RGBA rows, top first, in `raw` (a file at `path`), with `pixel_format` rgba8 and `stride` (bytes per row), for a local client that wants pixels, and over a binary reply the bytes follow the line; a resized image adds \
         image_width and image_height, while width and height stay the screenshot's full size, upright (tap and swipe take \
         `screen`'s units, which differ on a folded Android foldable). simulate shows the screen as a viewer with that color vision \
         (Machado et al. 2009, severity 1) or low acuity (blur) sees it, computed on the host, the same on both platforms; severity \
         0-1 (default 1) scales it (a straight blend from the unchanged screen). The device is untouched",
    ),
    (
        "thumbnail",
        "device, refresh?(false), max_size?(240), path?; iOS: set?",
        "The device's last frame at low resolution, kept on disk so a device that is shut down still shows what it last looked like \
         (the desktop's grid): a PNG at most max_size (16-1024) pixels on its long side, base64 in `png` or written to path, with \
         captured_ms (unix ms), age_ms and label (\"12 s ago\", or \"no frame yet\" with no png when none was kept). refresh captures \
         it first when the device is running (Android under simee: one frame off its display socket at that size; iOS: its \
         display's surface, leaving a parked device parked) and never boots one: on a device that is off it answers with the \
         kept frame and refresh_error. shutdown keeps the last frame first. Kept in simee/thumbnail.png in the AVD's directory \
         (Android) or thumbnails/UDID.png in simee's state directory (iOS)",
    ),
    (
        "wait_idle",
        "device, quiet_ms?(300), timeout_ms?(10000), screenshot?(false), path?, display?(main|outer|inner|carplay), set?",
        "Wait until the screen is still: no frame has changed it for quiet_ms, at most timeout_ms (fails if it kept changing). \
         Follows the display's frame callback and surface seed, reading no pixels while nothing is presented; where the seed \
         ticks on a still screen (iOS 26.5, 10 times a second) a content hash decides. Returns waited_ms and frames (seed \
         changes seen), and with screenshot the still screen as screenshot returns it (path, else base64 in `png`)",
    ),
    (
        "frames",
        "device, window_s?(5); iOS: set?",
        "The always-on frame monitor (host-side, nothing runs in the device): frames presented per second over the last second \
         (fps), and over the last window_s (at most 10) the frame count, interval percentiles within animations \
         (interval_p50/p95/p99_ms), long frames (over 1.5 vsyncs while the screen kept changing), idle_s and jank (none, some: \
         1 or more long frames, bad: 5 or more); idle is true when nothing was presented in the last second. Android: every \
         frame the guest posts, stamped by emu (simee's emu only); iOS: the framebuffer's frame callback, monitored from the \
         first call for the device (which waits 1 s) while it stays booted. On iOS 26.5 the callback ticks 10 times a second on \
         a still screen",
    ),
    (
        "frame_stats",
        "device, bundle_id?, pid?, window_s?, refresh_hz?, reset?; iOS: set?",
        "An app's own frame report, read only when asked (Android: at most every 5 s per app, repeated reads share the read and age_ms says how \
         old; iOS reads its stream's last window each call): Android's `dumpsys gfxinfo` for the foreground app or bundle_id (total and janky frames, percentiles, missed \
         vsyncs, slow UI thread, deadline missed, since the app's stats were last reset; no frames since: percentiles and \
         janky_pct null; reset (Android's): true zeroes them after the read, uncached). iOS (bundle_id or pid, which must be running; \
         window_s, 10 s by default, and refresh_hz are iOS's): the same fields from Core Animation's Commit signposts in the device's unified log, \
         read by one `log stream --signpost` that the first call starts (and waits up to 3 s on) and that stops after 2 minutes \
         without a call: a frame is the interval between two commits, janky is one over 1.5 vsync periods (refresh_hz, 60 unless \
         given), missed_vsync is round(interval / period) - 1 of those, slow_ui_thread counts UIKit UpdateSequences longer than a \
         period; adds hitch_ms (time over the period), worst_ms, idle_gaps (gaps of 250 ms or more are an idle app, not frames), \
         covered_s and streaming_s. high_input_latency, slow_bitmap_uploads, slow_draw_commands and deadline_missed are absent, \
         named with their reasons in `unavailable`. Instruments' Animation Hitches doesn't run on a simulator",
    ),
    (
        "stream_start",
        "device, whip_url, token?, fps?(30), max_size?(1280), bitrate?(2500000), audio?(false), input?(false), own_encoder?(false); iOS: set?",
        "Stream the screen as H.264 over WebRTC to a WHIP endpoint (plaintext http to a loopback host only, e.g. MediaMTX's \
         `http://127.0.0.1:8889/<path>/whip`), with token as its bearer token; max_size caps the longest side (0: full size), \
         bitrate is in bit/s; input offers the `simee-input` data channel, whose touches, keys, text, buttons, rotations, folds \
         and scrolls reach the device (a server that refuses the data channel, as MediaMTX does, gets the stream without it: the result's input is false and input_note says why). One stream per device and URL, living in this process (`simee serve`) on a 30 s lease \
         that stream_status renews: a stream nobody renews is stopped. Streams on one device share one encode: a stream that omits fps and max_size joins the running encoder and takes its values, one that asks for others (or own_encoder: true) gets its own. Returns stream_id, whip_resource, whep_url (where a viewer plays it: the WHIP URL's `/whip` segment as `/whep`, absent for other paths; stream_status carries it too), lease_ttl_s, shared (joined an encoder already in use), fps and max_size in force (null: full size) and, when not shared, the reason (and, with input, whether it is on). \
         Encoded on macOS by VideoToolbox (iOS and Android devices) and on Linux by OpenH264 in a build with `--features openh264` (Android devices only); audio isn't streamed yet",
    ),
    (
        "stream_status",
        "stream_id",
        "A stream's state (starting, running, ended and why), its stages in the order reached (requested, first_encoded_frame, \
         whip_connected, ended; ms since requested) and stats (encoded, sent, keyframes, bytes, fps, bitrate_bps, the publisher's \
         bitrate_estimate_bps, the viewers' pli and fir keyframe requests, input events and errors) and whep_url (as stream_start returns it, absent for a WHIP URL without a `/whip` segment); renews its lease",
    ),
    ("stream_stop", "stream_id", "Stop a stream: ends its encode loop and sends the WHIP DELETE; its last status, with deleted"),
    ("streams", "device?; iOS: set?", "This process's streams (or one device's), each as stream_status shows it, without renewing a lease"),
    (
        "record_start",
        "device, video?, lease_s?(120), keep?, logs?(true), audio?(false); iOS: set?",
        "Record the screen into `recordings/<device>/<id>/` (under the perf store's directory), `video` being {fps?(30), max_size?(1280; 0: full size), bitrate?(2500000)}: H.264 in 2 s fMP4 segments (`video/init.mp4`, \
         `seg-N.m4s`, `index.jsonl`) with a manifest kept current while it runs. A recording shares the device's one encode with any stream (and \
         other recordings) in this process: it takes the encoder's fps and max_size unless `video` asks for others, which is refused (stop what \
         uses it, or record at what is in force). Returns once the first init segment is written: id, lease_token, state, shared_encoder, fps \
         and max_size in force. lease_s (default 120; 0: none) is how long it lives without record_status {id, lease_token}, the only call that \
         renews it; keep (default true) pins it against pruning; logs (default true) reads the device's log sources into `logs/<source>.jsonl` on the recording clock (Android: `adb logcat` stamped on the guest's monotonic clock, mapped through an adb clock pair read at start and checked again at stop; iOS: `log stream --style ndjson`). audio (default false) records the device's audio output into `audio/` (s16le PCM segments placed by the host time \
         of their first sample, gaps left as gaps; the transcode muxes them into the WebM as Opus), beside any audio_capture_start: iOS through \
         a process tap of its own, macOS 14.2 or later, as the audio tools; Android through a hold on emu's audio tee (simee's emu only), each \
         buffer stamped with the host time the sound card plays it. Living in this process (`simee serve`, the desktop, the CLI, `simee mcp`); \
         ended with record_stop, its lease or the process's exit. Encoded on macOS by VideoToolbox (iOS and Android devices) and on Linux by \
         OpenH264 in a build with `--features openh264` (Android devices only)",
    ),
    (
        "record_stop",
        "id | device; iOS: set?",
        "Stop a recording started in this process: seals its last segment and completes the manifest, which it returns (stopping a stopped \
         recording returns it again). With device instead of id it stops nothing: the error names the device's recordings, and how to \
         disarm its ring",
    ),
    (
        "record_status",
        "id | device, lease_token?; iOS: set?",
        "A recording's state, time on the recording clock, bytes and segments written, frames the shared encoder dropped for it, and the \
         lease left. With id and its lease_token it renews the lease; by device (it answers {ring, takes}) or with an id and no token it only \
         reads, so a poller can't keep an abandoned recording alive. A finished recording answers from its manifest",
    ),
    (
        "record_mark",
        "id | device, label; iOS: set?",
        "Append a marker with label to a running recording's events at the recording clock's now (every running recording on the device with \
         `device`, which also marks the device's ring, so a clip saved later carries it); returns its t_ns",
    ),
    (
        "record_ring",
        "device, seconds?, bytes?, logs?; iOS: set?",
        "The device's always-on ring: the last `seconds` (5 to 600) of its screen, events and (with logs, off unless asked: its log sources' cost per device isn't measured yet, #1059) log lines kept in memory, for record_save to keep. \
         seconds arms the ring (again: resizes it; nothing arms one implicitly), 0 disarms it, and without it the call reads \
         {armed, seconds, bytes, fill, owner, note?}. bytes is its memory budget (default 48 MiB, video plus tracks), which admission \
         counts. No lease and no id: it lives in memory in the device's recorder owner, which must be a long-lived process (`simee serve`, \
         the desktop, `simee mcp`), and is gone when that process exits. It shares the device's encoder at the recorder's defaults \
         (30 fps, max_size 1280, 1 s GOP)",
    ),
    (
        "record_save",
        "device, seconds?, label?, keep?; iOS: set?",
        "Write what the device's ring holds (its last `seconds`, or all of it) as a new recording (origin ring_save, keep false unless \
         asked; label is the origin's reason) whose clock starts at the oldest segment kept; capture goes on. Refused over the \
         recordings quota or the transcode backlog, as record_start is",
    ),
    (
        "recordings",
        "device?, limit?, cursor?",
        "The recordings on this host, newest first, as {recordings, next_cursor}: id, device, state, origin, keep, label, span, video and markers each. \
         device is a device id as the perf store names it; with limit, pass next_cursor back as cursor for the next page",
    ),
    (
        "recording",
        "id, keep?, label?",
        "A recording's whole manifest (readable while it is written); keep pins it against pruning (true) or unpins it (false); label names it (an empty label clears the name)",
    ),
    (
        "recording_events",
        "id, track(events|logs|network|perf), source?, from_ns?, to_ns?, q?, limit?(100, at most 1000), cursor?, reverse?, reveal?",
        "A page of one track of a recording, rows in time order (`rows`, each the track's line as it was written) with `next_cursor`: events (input, device, app, \
         markers), logs (`source` picks one log file when there are several), network (flows) or perf (samples). from_ns is inclusive and to_ns exclusive, in \
         nanoseconds on the recording clock; q is a case-insensitive substring of the row's text (an event's type and arguments, a log's tag and message, a \
         flow's method and URL, a sample's metric). Pass next_cursor back as cursor for the next page; with reverse the page is the newest rows before the \
         cursor (still oldest first), to page back from a time. Secrets are redacted (arguments, log messages, credential headers and secret query values) \
         unless reveal is true, which a read-only client can't ask for and everyone else confirms",
    ),
    (
        "recording_frame",
        "id, t_ns, max_size?, scale?, format?(png|jpeg), quality?, path?",
        "The screen at a time in a recording, as screenshot returns it (written to path, else base64 in `png`), with `t_ns` of the frame actually shown: the last \
         one at or before the time (the first for an earlier time, the last for a later one), `requested_t_ns` and `source` (segments or webm). H.264 segments \
         decode with OpenH264 (a Linux or Windows build with the openh264 feature) or the host's ffmpeg; a WebM needs the host's ffmpeg; without one the answer is \
         `unsupported` and says what to install. The last 8 decoded frames are kept in this process",
    ),
    (
        "recording_attach",
        "id, record_id? | path?, kind?, t0_ns?, t1_ns?, name?",
        "Attach a capture to a recording: a perf record's artifact (`record_id`, from `perf_records`: a Perfetto trace, an xctrace bundle, `ui_updates.json`, a heap dump, a memgraph, a \
         budget breach) or a file or directory on this host (`path`; links aren't followed), copied into the recording's `attachments/` under `name` (default: the file's own name, \
         numbered when taken; one plain file name of letters, digits, `.`, `_` and `-`) and listed in its manifest with `kind` (default: the record's; required with `path`: lowercase \
         letters, digits, `_`, `-`) and its range on the recording clock, `t0_ns` and `t1_ns` (default: the record's `[t0, t1]` through the recording's clock snapshots, else the whole \
         recording). A record's file is hard-linked when the perf store and the recording share a filesystem, so the store's retention can't take it away; the same record attached twice \
         is one attachment. Works on a running recording too, and the perf store's own data is never changed. Records the perf store commits while a recording of the same device is \
         running (Perfetto traces, xctrace, `ui_updates`, heap dumps, memgraphs, budget breaches) are attached the same way, without a call. A `path` copy stops at 256 MiB and 10000 files and directories and is refused past them, and isn't offered over MCP (a record is). A range's end past the recording is cut to it, and a start past it is refused. Answers {id, attached, attachments}",
    ),
    (
        "recording_export",
        "id, format(har|perfetto|automobile_plan|webm|bundle), path, range?, redact?, reveal?, replace?",
        "Write a recording out as a file at path (replacing what is there unless replace is false, which refuses an existing file with `already exists` and never renames over it; readable by its owner only), never changing the recording. `har` is the recording's \
         network flows as HAR 1.2: one entry per flow with its start dated from the recording clock's wall time, sizes and timings; a flow line holds no bodies, \
         so none is written. range is {from_ns?, to_ns?} on the recording clock: the flows that overlap it are kept, those cut by it marked `_simee.clipped`. \
         `perfetto` is the whole timeline as a Perfetto trace for ui.perfetto.dev: a track per lane (input, device, app and marker events as slices and instants; network \
         flows as slices of the method and URL; log lines per second as a counter with an instant per error; perf samples as counters with their unit; attachments and the \
         video's segments and keyframes as slices) on a clock snapshot that ties the recording clock to the host's; range keeps what overlaps it. \
         `automobile_plan` is the input events (tap, swipe, type, key, button) as an AutoMobile test plan in YAML, one step each in time order (tapAt, swipeAt, sendKeys, pressButton; \
         iOS coordinates in points); a gap of 500 ms or more is a `# wait` comment, as AutoMobile has no sleep step; typed text and keys are placeholders (`${TYPED_TEXT_n}`, `${KEY_n}`) unless reveal, \
         so a plan with a `redacted_text` warning doesn't run as is; a recording with no such event is refused. `webm` is the video (and audio) the transcode kept, as a WebM: no range copies the file byte for byte, a range is a stream copy by the host's ffmpeg at low priority (never a re-encode) from the keyframe at or before range's start, so the answer's start_ns says where it begins on the recording clock, and duration_ns how long it runs; a recording whose video is still H.264 segments (or whose transcode failed) answers `unsupported: transcode pending` with its state; the video is never redacted: reveal and redact do nothing to it and warnings has video_unredacted. \
         `bundle` is a redacted copy of the whole recording as one tar archive under `<id>/`: its manifest (redaction {state: redacted, rules, tracks, omitted} and the rows it holds counted), \
         every track (events, logs, network flows, perf samples) bounded by range, redacted, the video as it is (video_unredacted is always in warnings) and the attachments only with reveal, \
         else named in redaction.omitted; written beside path and renamed over it when whole, so a failed or canceled export leaves nothing there. A recording still being recorded is refused (stop it first); at most 100000 rows of a track inside the range are exported, \
         and a warning says when more were cut. Secrets (credential headers and secret query values, typed text, tokens in arguments and log messages) read [redacted] \
         unless reveal is true (redact: false is refused: ask with reveal), which a read-only client can't ask for and everyone else confirms. Answers {id, format, \
         path, bytes, redacted, warnings} and the format's counts (har: entries, clipped, skipped; perfetto: rows; automobile_plan: steps, skipped; webm: start_ns, duration_ns, copied; bundle: files, rows per track, omitted)",
    ),
    ("recording_delete", "id", "Delete a recording and its files; one that is still running is refused (stop it first)"),
    (
        "contrast_check",
        "device, region?, scale?, simulate?(protanopia|deuteranopia|tritanopia|achromatopsia|blur), severity?, appearance?(current|both), restore?(light|dark), settle_ms?(500), path?, display?(main|outer|inner|carplay); iOS: set?",
        "Text and controls below WCAG contrast in a screenshot, from pixels alone: finds text-like regions, estimates each one's foreground and \
         background, and reports those under 4.5:1 (normal text) or 3:1 (large text of about 18 pt, icons and controls) with their box, the \
         two colors and the ratio, and the screenshot with the findings boxed (`png`, or written to path). Text over a photo or a busy \
         background has no one background and isn't judged. appearance both (iOS) checks the light and the dark UI (switches, waits settle_ms, \
         checks) and leaves the device in restore (default light); Android can't switch appearance yet. region and the boxes are \
         {x, y, width, height} in the screenshot's pixels; scale is pixels per point (default: the device's, else 1). simulate judges the screen as a viewer with that vision sees it \
         (as screenshot's) and boxes that; under a color mode a finding with `collapsed: true` passes on the unsimulated screen, so it is told apart by \
         color alone (WCAG 1.4.1); blur findings carry no `collapsed`",
    ),
    (
        "a11y_tree",
        "device, display?(main), flat?(false), interactive_only?(false), max_nodes?(2000), app?; iOS: set?",
        "The screen's accessibility tree, read from the host with no agent in the device or the app (#671): each element has id (its path, `0.2.1`), \
         role (application, group, button, text, image, text_field, switch, checkbox, radio, slider, heading, link, list, list_item, tab, scroll_view, web, other), \
         label, value, hint, identifier, bounds {x, y, width, height} in screen pixels (the space tap takes), enabled, focusable, focused, selected, checked, \
         heading, actions, order (reading order from 0) and native (the platform's own fields), with children nested, or with flat a list in reading order \
         where each element has its parent's id instead (`elements`). interactive_only keeps controls and what leads to them. A tree past max_nodes (default 2000) is \
         trimmed deepest first and `truncated` counts what was left out. A field the platform can't give is null: iOS has no focusable flag, Android's dump has \
         no heading flag; a switch's state is `checked` on both. iOS reads the frontmost app through the host's accessibility translator (about 3 s the first \
         time in a process, about 10 ms after) and needs the simulator service; Android runs `uiautomator dump --compressed` over adb (about 2 s per call, and a \
         running TalkBack may lose its focus ring) and app narrows it to that package's windows. Answers {source, read_ms, nodes, total, truncated, scale?, tree | elements}",
    ),
    (
        "a11y_element",
        "device, x, y, display?(main), app?; iOS: set?",
        "The deepest accessibility element at a screen pixel (the space tap takes), with its ancestors outermost first (#671): {element, ancestors, center} where \
         element and ancestors are the a11y_tree nodes without children, and center is the pixel at the middle of the element's bounds, which tap activates. \
         element is null when the pixel is outside every element. Reads the whole tree to answer, so it costs what a11y_tree does",
    ),
    (
        "tap",
        "device, x, y, hold_ms?, display?(main|outer|inner|carplay|car); iOS: set?, panel?, repair?",
        "Tap at pixels, held hold_ms (default: iOS 10, Android 60)",
    ),
    (
        "swipe",
        "device, x1, y1, x2, y2, duration_ms?, settle?, display?(main|outer|inner|carplay|car), edge?(top|bottom|left|right; iOS); iOS: set?, panel?, repair?",
        "Swipe between pixels over duration_ms (default 300); edge (iOS) starts at that screen edge (home, app switcher, Control Center)",
    ),
    (
        "scroll",
        "device, x, y, dx?, dy?; iOS: set?, panel?, display?(main|outer|inner), repair?",
        "Scroll what is at pixel (x, y) by (dx, dy) pixels (each default 0, one of them non-zero; dy > 0 scrolls down, as a wheel does) \
         with touch drags that rest before each lift (no fling), starting again near (x, y) when one would run far from it. Answers {strokes}",
    ),
    (
        "pinch",
        "device, x?, y?, direction?(in|out), distance_start?, distance_end?, scale?, rotation_degrees?, duration_ms?; iOS: set?, panel?, display?(main|outer|inner), repair?",
        "Two-finger pinch about pixel (x, y) (default: screen center) from distance_start to distance_end apart (or scale times the start; \
         direction picks defaults), turning rotation_degrees (-360 to 360) along an arc, over duration_ms (1-10000, default 300)",
    ),
    (
        "multi_touch",
        "device, action(tap|long_press|swipe), x?, y?, fingers?, finger_spacing?, direction?(up|down|left|right), distance?, duration_ms?; iOS: set?, panel?, display?(main|outer|inner), repair?",
        "2-5 fingers (default 2) in a row about (x, y) tap, long_press (duration_ms 500-3000, default 1000) or swipe toward direction",
    ),
    (
        "drag_path",
        "device, points, hold_ms?, release_hold_ms?; iOS: set?, panel?, display?(main|outer|inner), repair?",
        "One finger along points [{x, y, duration_ms?}] (2-100; a segment default 200 ms), holding hold_ms first and release_hold_ms last (each up to 3000)",
    ),
    (
        "drag_and_drop",
        "device, from, to, hold_ms?, duration_ms?, release_hold_ms?; iOS: set?, panel?, display?(main|outer|inner), repair?",
        "Press from {x, y} for hold_ms (600-3000, default 600: past the long press that starts a drag), drag to {x, y} over \
         duration_ms (300-2000, default 500), pause release_hold_ms (100-3000, default 200), release",
    ),
    (
        "touch",
        "device, x, y, phase(down|move|up), display?(main|outer|inner|carplay), edge?(top|bottom|left|right; iOS); iOS: set?, panel?, repair?",
        "One raw touch sample; iOS panel takes the unturned framebuffer's pixels (swipe too)",
    ),
    (
        "button",
        "device, button(home|lock|side|siri|apple-pay|action | back|volume-up|volume-down|recents|menu|up|down|left|right|select|play-pause), hold_ms?; iOS: set?, repair?",
        "Press a hardware button of the device's form factor (Siri Remote, Android TV D-pad; Apple Watch home is the crown), \
         held hold_ms (default 80; home and lock on an iPhone or iPad 10)",
    ),
    (
        "type",
        "device, text, mode?(keys|paste|auto), clear?, restore_clipboard?, clipboard_settle_ms?; iOS: set?, repair?",
        "Press US ASCII and control keys, paste other text (replacing the clipboard unless restore_clipboard). Android: mode \
         keys, paste or auto (default: pastes text the US layout can't type whole); clear first empties the focused field with key presses; below API 34 (no Ctrl) it reads the field back (uiautomator, about 2 s a read) and deletes line by line while it isn't empty; a field that keeps text, or that it can't read, gets a `warning` (#1831)",
    ),
    ("key", "device, usage; iOS: set?, repair?", "Press a key by HID usage (iOS: down and up 3 ms apart)"),
    (
        "repair_input",
        "device, set?",
        "Bring back the HID path simee's input uses after the device switched its input to dtuhidd (Xcode 27: Device Hub sets \
         com.apple.coredevice.dtuhidd.active, and touches and keys are then dropped). iOS input but button refuses with an \
         error naming dtuhidd while the flag is set; repair?: true on an input call repairs first. Clears and posts the flag, restarts \
         backboardd (SpringBoard restarts with it, so the app in front goes to the background) and waits for SpringBoard, about \
         10 s. Returns before and after ({dtuhidd_active, path: legacy|dtuhidd|unknown, note?}) and elapsed_ms",
    ),
    ("open_url", "device, url; iOS: set?", "Open a URL (Android: `am start -a VIEW`)"),
    (
        "install",
        "device, path; iOS: set?",
        "Install an .app (Android: an .apk with `adb install -r`, an .aab through bundletool on the PATH)",
    ),
    ("uninstall", "device, bundle_id; iOS: set?", "Uninstall an app (Android: the package name; `pm uninstall`)"),
    (
        "launch",
        "device, bundle_id, restart?, malloc_stack_logging?; iOS: args?, env?, shaped?, ui_trace?, set?",
        "Launch an app; returns pid (Android: and the activity). restart (default true) first terminates a running app, false \
         fronts it; malloc_stack_logging: mem_leaks stacks (Android: root)",
    ),
    ("terminate", "device, bundle_id; iOS: set?", "Terminate an app (Android: `am force-stop`)"),
    (
        "startup_time",
        "device, bundle_id, kind?(cold|warm|hot, default cold), runs?(5, at most 50); iOS: settle_ms?(500), timeout_ms?(15000), set?",
        "Time an app's start (#166): `runs` starts of one kind, answering `median_ms`, `p90_ms` (nearest rank), `min_ms`, `max_ms`, \
         `samples_ms` in order, `method` (what was measured) and `kind`. Android: `am start -W`'s `TotalTime`, which equals the logcat \
         `Displayed` time; cold stops the app first (`-S`), warm presses Back first (the process lives, the activity is gone), hot \
         presses Home; a start whose `LaunchState` isn't the kind asked for is left out and named in `discarded` (the call gives up \
         after twice `runs` starts), `activity` is the one started. iOS: from the `launch` call to the app's first content: the last \
         change of the main screen before it held still for `settle_ms` (a launch screen held longer than that reads as the content, \
         so raise it for an app that works that long), with `os_transition_median_ms`, the system's launch animation (the first change \
         of the screen, about 150 ms whatever the app does), beside it; cold terminates first, warm and hot both front a backgrounded \
         app (Home first), as iOS has one backgrounded state. Launches, terminates and presses Home on the device; the method is in \
         [benchmarks.md](benchmarks.md#methods-app-start-timing)",
    ),
    ("apps", "device; iOS: set?; Android: all?", "Installed bundle ids (Android: third-party packages; all adds the system's)"),
    ("appearance", "device, mode; iOS: set?", "Light or dark UI"),
    ("location", "device, latitude, longitude; iOS: set?", "Simulated location"),
    (
        "location_route",
        "device, action?(start|pause|resume|stop|status), gpx? | kml? | points?, speed? | timestamps?, rate?, loop?, interval_ms?, wait?; iOS: set?",
        "Play a route as timed location updates (#191): gpx or kml (the document, or a path to it) or points ([[latitude, longitude, \
         altitude?]] or {latitude, longitude, altitude?, time_s?} objects), paced at speed m/s or by the route's own timestamps (the \
         default; rate scales them), an update every interval_ms (100-60000, 1000 by default) on deadlines, looped if loop. iOS: each \
         update is `location`; Android: the console's `geo fix` with altitude and speed. Starting returns once the first update \
         reached the device and replaces a route already playing there; the route then plays in this process (wait: true plays it in \
         the call). pause (one standing update), resume, stop, and status (the default without a route) return {state: \
         playing|paused|finished|stopped|failed|idle, progress, elapsed_s, duration_s, lap, distance_m, total_distance_m, updates, fix}",
    ),
    (
        "privacy",
        "device, action(grant|revoke), service, bundle_id; iOS: set?",
        "Privacy permission. iOS: service is one of simee's names (all, calendar, contacts, contacts-limited, \
         location, location-always, photos, photos-add, media-library, microphone, camera, motion, reminders, siri, speech, \
         bluetooth, focus; each a TCC service but location and location-always, which map to CoreLocation's \
         `__CoreLocationWhenInUse` and `__CoreLocationAlways` as simctl's do) or a `kTCCService…` identifier; an unknown name \
         errors with that list. Android: service is camera, \
         microphone, location, location-always, contacts, calendar, photos, notifications (API 33+), all, or a permission's full name (android.permission.CAMERA); the permissions it maps to that \
         the app requests are changed with `pm grant|revoke`, or, for an app that targets an API before 23, with their app-ops \
         (`appops set ... allow|ignore`); returns {bundle_id, service, granted, target_sdk, permissions: {name: granted}, \
         app_ops: {op: mode}, commands} as read back (docs/api.md \"Android settings\")",
    ),
    (
        "push",
        "device, bundle_id, payload; iOS: set?",
        "Deliver a push to an app. iOS: an APNs payload (object). Android: an FCM message, {data, notification}: delivered to the \
         app's Firebase receiver (com.google.android.c2dm.intent.RECEIVE) as Google Play services delivers one, as root (adbd's or \
         `su 0`, which google_apis images have); data values are sent as strings, and notification's fields (FCM v1's names: title, \
         body, channel_id, ..., sent as gcm.n.<field>, channel_id as gcm.n.android_channel_id) make it a notification message the Firebase SDK shows as the app's own while the app is in the \
         background. It is delivered as a normal-priority message, and a force-stopped app gets nothing, as with real FCM",
    ),
    (
        "status_bar",
        "device, time?, data_network?, wifi_mode?, wifi_bars?, cellular_mode?, cellular_bars?, operator?, battery_state?, battery_level?; iOS: set?",
        "Override status bar. Android: SystemUI's demo mode, which replaces the whole status bar: time as a time of day (HH:MM); \
         data_network lte-a shows LTE+, 5g-uwb and 5g-uc 5G+, hide no type, wifi the Wi-Fi icon; Wi-Fi's 0-3 bars scale to \
         Android's 0-4; searching and failed show no bars; charging and charged show the battery plugged in; no operator (the \
         demo status bar has no carrier name)",
    ),
    ("clear_status_bar", "device; iOS: set?", "Remove status bar overrides (Android: leaves demo mode)"),
    (
        "content_size",
        "device, size; iOS: set?",
        "Dynamic Type size (name or 0-11). Android: `settings put system font_scale` at the size's scale (large 1.0, \
         extra-large 1.15, extra-extra-large 1.3, up to 2.0; docs/api.md \"Android settings\"), or size reset (Android only) to \
         delete it; returns {size, font_scale, commands} as read back",
    ),
    (
        "display_density",
        "device, dpi?, resolution?, reset?",
        "The display's density and size (`wm density` / `wm size`): dpi (72-1000) and resolution (<width>x<height>) override \
         them, reset: true puts both back, and with none of them it only reads. Returns {dpi, physical_dpi, override_dpi, \
         resolution, physical_resolution, override_resolution, commands} as read back. Not on iOS: a simulator's screen is its \
         device type's",
    ),
    (
        "clipboard_get",
        "device; iOS: set?",
        "The device clipboard's plain text, exact (unicode, newlines): returns {text}. iOS: `simctl pbpaste`. Android: emu's \
         clipboard pipe (`clipboard get-hex` on its console, any API level whose guest runs the clipboard agent; not under the \
         stock emulator)",
    ),
    (
        "clipboard_set",
        "device, text; iOS: set?",
        "Put plain text on the device clipboard, exact (unicode, newlines; empty clears it; at most 16 MiB of UTF-8), and confirm \
         it: iOS reads it back (`simctl pbcopy` then `pbpaste`); Android waits up to 2 s for the guest to take it (emu's \
         `clipboard set-hex` and `clipboard status`; not under the stock emulator)",
    ),
    (
        "locale",
        "device, setting(language|locale|app_language|time_zone|rtl), value?, reset?, bundle_id?; iOS: set?",
        "Read, set (value) or reset (reset: true) the device's languages (language: BCP 47 tags, most preferred first, commas \
         between), region format (locale: one tag), one app's languages (app_language, with bundle_id), time zone (time_zone: an \
         IANA name) or forced right-to-left layout (rtl: true or false; iOS: one app's with bundle_id, else every app's), each \
         read back: returns {setting, value, bundle_id?, commands, restarted, restart_ms?, note}. iOS: AppleLanguages and \
         AppleLocale in the device's global domain (a reset writes back what it held before) or the app's, TZ in the device \
         launchd's environment (until it shuts down), AppleTextDirection and NSForceRightToLeftWritingDirection; apps relaunch to \
         pick each up. Android over adb: language and locale both set the system locales (`settings put system \
         system_locales`), applied by restarting the framework (`am restart`: every app stops; restarted and restart_ms say so) \
         only when they aren't already in force; `cmd locale set-app-locales` (API 33+), `cmd alarm set-timezone` (API 29+; reset \
         puts back the host's zone the emulator gave at boot), `debug.force_rtl` (apps lay out with it from their next start)",
    ),
    (
        "add_media",
        "device, paths, album?; iOS: set?",
        "Add photos and videos (paths: absolute host paths; JPEG, PNG, GIF, WebP, BMP, HEIC, AVIF, MP4, MOV, 3GP, WebM) to the \
         device's library, so its photo picker and Photos app show them; each file's name and first bytes must agree, and every \
         file is checked before the device is touched. Returns {added: [{path, kind, format, ...}], ...}. iOS: `simctl addmedia` \
         (no WebM). Android over adb: `adb push` to /sdcard/DCIM/<album> (album: default simee) under a safe name that replaces \
         nothing already there, a media scan (`content call ... scan_file` from API 30, else the MEDIA_SCANNER_SCAN_FILE \
         broadcast; scan is null when it was refused, and from API 30 the provider's index on close then lists the file), then \
         the media store read until it lists each file by its exact path (device_path, uri, indexed); names are unique ignoring \
         case, as /sdcard is; HEIC from API 28, AVIF 31",
    ),
    (
        "increase_contrast",
        "device, on; iOS: set?",
        "Increase Contrast (Android: high-contrast text, `high_text_contrast_enabled`, and from API 34 the color contrast, \
         `contrast_level` 1.0 or 0.0)",
    ),
    (
        "accessibility",
        "device, text_size?, bold_text?, increase_contrast?, reduce_motion?, reduce_transparency?, color_filter?, invert?, \
         magnification?, extra_dim?; iOS: set?",
        "The display and text accommodations by one set of names on both platforms: sets the fields given and reads every one \
         back, returning {fields: {<name>: {supported: true|\"partial\"|false, needs_relaunch, rendered_in_captures: \
         boolean|null, note, value?}}, commands}; a field the platform can't change has no value, and setting it is an \
         error. Android over adb: text_size (a name, 0-11 or reset, as content_size), bold_text (`font_weight_adjustment` \
         300, API 31+), increase_contrast (as the method of that name), reduce_motion (animation scales 0; partial: an app \
         reads them when it starts), color_filter (off, protanomaly, deuteranomaly, tritanomaly or grayscale: the \
         daltonizer), invert, magnification and extra_dim (`reduce_bright_colors_activated`, API 31+); no reduce transparency. \
         invert, color_filter and extra_dim are applied by the system but not drawn in the emulator's captured frames \
         (rendered_in_captures: false). iOS: only invert (`InvertColorsEnabled`, which the framebuffer shows at once); every \
         other field answers unavailable with its reason (docs/api.md \"Accessibility\")",
    ),
    (
        "accessibility_reset",
        "device; iOS: set?",
        "Put every accessibility field back to the system's default (Android: the settings deleted; iOS: invert off) and check \
         each reads as one; answers as accessibility does",
    ),
    ("dynamic_island", "device, suppressed, set?", "Hide the Dynamic Island"),
    ("backlight", "device, on, set?", "Display backlight"),
    (
        "keyboard_language",
        "device, language, set?",
        "Software keyboard language (not on Android: a keyboard's language is its input method's subtype, which only that \
         input method's settings choose; no host command sets it)",
    ),
    (
        "hardware_keyboard",
        "device, on; iOS: set?",
        "Connect the hardware keyboard (Android: the emulator's keyboard stays attached; off shows the on-screen keyboard \
         beside it and on hides it, `show_ime_with_hard_keyboard`)",
    ),
    (
        "keyboard_layout",
        "device, layout?, save?, restore_to?, set?",
        "The hardware keyboard's layout: a name (`German`), a Mac input source (`com.apple.keylayout.German`), `host` (the \
         Mac's current input source) or `restore` (what the device had before the first change); none reads. Puts a keyboard \
         for the layout's language first in the device's `AppleKeyboards` with that `hw=` layout, posts \
         AppleKeyboardsPreferencesChangedNotification, then switches the keyboard in use to that language as Simulator's \
         \"Use the Same Keyboard Language as macOS\" does (`switched_to`; a restore switches back) and waits 3 seconds \
         for apps to follow (about 3.5 s a call, about 7 s when the device saved its old keyboards over simee's and the call \
         writes and switches again); no app is relaunched. A restore of a device that had no keyboards switches to its own \
         language (`AppleLocale`, else `AppleLanguages`), whose default keyboards the switch saves. Answers the layout by \
         name (one of `known`) and its device name (`hw`, e.g. `Swiss German`), the keyboards before and after, and the \
         layouts known. \
         An unknown name or a Mac layout with no exact row is refused with the list (not on Android: a physical keyboard's \
         layout is chosen per input device in Settings, and no host command sets it). It changes what the keys the desktop \
         and `key` send type (German checked on iOS 27.2 and 26.5, #1830), never `type`: `type`'s keys are still a US \
         keyboard's, so after a non-US layout `type {text: \"yz\"}` types `zy` on German; use `type {mode: \"paste\"}` for \
         exact text. A set and a restore also answer `note`, which say so. A read also answers `restore_to`, the keys a \
         set changes as the device has them now; a `restore` given it as `restore_to` writes exactly that back and \
         leaves what a plain `restore` puts back alone, and a set with `save: false` keeps nothing for a plain `restore` \
         (the desktop follows the host's layout this way, #1244)",
    ),
    ("ca_debug", "device, option, on, set?", "Render overlay (see ca_debug_state for names)"),
    ("ca_debug_state", "device, set?", "Every render overlay and whether it is on"),
    ("reset_keychain", "device, set?", "Delete every keychain item"),
    (
        "memory_warning",
        "device; iOS: set?; Android: bundle_id?",
        "Simulate a memory warning (Android: `am send-trim-memory` RUNNING_CRITICAL to bundle_id's process, by default the \
         foreground app's)",
    ),
    (
        "notify",
        "device, name; iOS: state?, set?; Android: bundle_id?, extras?",
        "Post a Darwin notification (optionally setting its state). Android: a broadcast, `am broadcast -a <name>` as the shell \
         user, to bundle_id's receivers or every registered one (since Android 8 a manifest receiver hears an implicit broadcast \
         only with bundle_id; only an exported receiver hears the shell user, so one with android:exported=\"false\" or registered \
         RECEIVER_NOT_EXPORTED gets nothing while the call still succeeds), with extras by JSON type (string, null, boolean, \
         integer: int or long, other numbers: float); a protected system broadcast is refused, and a broadcast has no state",
    ),
    (
        "biometric",
        "device, action(match|nomatch|enroll|unenroll), face?; iOS: set?; Android: finger_id?",
        "Touch ID / Face ID. Android: the fingerprint sensor (the console's `finger touch <id>` then `finger remove`): match \
         touches an enrolled finger (finger_id, default 1), nomatch one that isn't (default 99); enroll, unenroll and face are \
         iOS's (Android enrolls fingers in Settings, each touch a match)",
    ),
    (
        "exec",
        "device, program, args?, env?; iOS: set?; Android: timeout_s?, max_bytes?",
        "Run a program inside the device; returns stdout/stderr. Android: over adb as the shell user, the argv passed through \
         unchanged (quoted, so nothing in it is expanded; a program can't start with `-`), with exit_code; past timeout_s (30, at \
         most 86400) it is stopped and the call fails, and a stream that reaches max_bytes (8 MiB) is cut there (truncated true) \
         and the program stopped if it still ran (exit_code null). Stopping it stops its process group, so what it started too",
    ),
    (
        "logs",
        "device, last?, stream?(false); iOS: predicate?, stop_stream?(false), set?; Android: lines?, bundle_id?, tag?, min_level?",
        "Log lines (default 1m): iOS's unified log; Android's console and logcat (info+), up to lines (1000), by bundle_id, tag, \
         min_level (V..F). stream: one kept stream (iOS: stop_stream stops it)",
    ),
    (
        "processes",
        "device; iOS: set?",
        "Device processes with CPU and memory. Android: the guest's `ps -A` (cpu is CPU time over the process's life), each app \
         process with its package",
    ),
    (
        "kill",
        "device, pid | bundle_id, signal?; iOS: set?; Android: force?",
        "Signal a device process (default 15, SIGTERM). iOS takes pid only. Android: bundle_id stops the app instead (`am \
         force-stop`); a process the shell user may not signal is signaled as root (`su 0`, on google_apis images); init, zygote, \
         zygote64, system_server, surfaceflinger, servicemanager, hwservicemanager, vndservicemanager, vold, lmkd, logd, adbd, netd, \
         installd, ueventd, keystore2 and statsd are refused unless force",
    ),
    (
        "connections",
        "device, bytes?; Android: dns?; iOS: set?",
        "Open sockets of device processes (Android: the guest kernel's /proc/net/tcp, tcp6, udp and udp6, matched to processes by \
         the socket inodes in /proc/<pid>/fd, as root where the image has su; each row has the socket's uid, and pid is null for \
         one no process could be matched to, as another user's is without root). bytes: TCP rows get bytes_in and bytes_out, the \
         counts for that socket (iOS: nettop's flow, one host spawn; Android: ss's tcp_info in the same adb call, as root only: without su there are none); UDP rows and \
         sockets the platform doesn't list have none. With bytes, iOS TCP rows also get opened (unix ms): when the kernel created \
         the flow, from the network statistics nettop reads (NetworkStatistics' startAbsoluteTime, in this process, no spawn). \
         Android TCP rows get opened under simee's emu when the connection crossed its NAT: when its SYN reached the NAT, on the \
         host's clock (the console's network flows, one console command); the guest kernel records no open time (ss's tcp_info, \
         /proc/net/tcp and the socket inode's times, which sockfs leaves 0, have none), so loopback and adb sockets, listeners, \
         UDP and the stock emulator's rows have none. Under simee's emu, Android rows also get host: the name the guest last \
         resolved to the remote address through the NAT's resolver by when the socket opened (else the soonest after), from the \
         console's network dns (one console command): only what that recent log still holds, its last 512 DNS messages, so a \
         busy device's older sockets lose their host within seconds, and a name counts for at most its answer's TTL or 10 \
         minutes; a row with no such lookup has no host, and its remote stays the address (never a reverse lookup). dns \
         (Android, simee's emu): the log's lookups follow the sockets as rows {kind: \"dns\", id, name, type, rcode, addresses, \
         cnames, asked, answered} (id: the DNS message's; times unix ms, null for a half the log lost or an answer not yet back)",
    ),
    (
        "traffic",
        "device; iOS: set?",
        "Bytes in/out per device process (Android: per app uid since boot, from the kernel's eBPF mAppUidStatsMap as dumpsys \
         prints it, or /proc/net/xt_qtaguid/stats on Android 9 and older; each row has the uid, and pid is the app's own \
         process, null when it isn't running or the uid is shared)",
    ),
    // Memory tools on one app (#183): the host's leaks, heap, vmmap and malloc_history on its pid;
    // Android over adb (#415).
    (
        "mem_leaks",
        "device, bundle_id | pid, raw?, timeout_s?(120), save?; iOS: set?",
        "Leaked memory of a running app (iOS: the host's `leaks`; Android: libmemunreachable's scan, debuggable or \
         shell-profileable apps, at most the 100 largest leaks, timeout_s ignored): totals, and the leaks grouped by type and allocation stack, \
         most bytes first, each with its instances and stack (innermost frame first; launch with malloc_stack_logging for \
         stacks). raw adds the report as printed; save keeps the report as a memory artifact (mem_artifacts), on iOS with the \
         leaks' .memgraph for Xcode",
    ),
    (
        "mem_heap",
        "device, bundle_id | pid, raw?, timeout_s?(120), save?; iOS: set?; Android: gc_first?(true), record?, limit?(500), retained?(false), top?(20), path_to?",
        "A running app's heap by class: zones, node and byte totals, and every class with its count, bytes and average \
         size, most instances first. iOS: the host's `heap`; raw adds the report as printed. Android: an `am dumpheap` hprof \
         (freezes the app while written; a debuggable app, or any app on a userdebug image), kept as a record (answered \
         as `record`, with its id and path); record reads a kept one; retained adds what each class and the `top` biggest objects keep alive (retained sizes and dominators) and the leaked Activities, Fragments, Views and ViewModels (`top` of them, each with its shortest path from a GC root and the field holding each step), and with path_to (an object id as 0x…) the shortest path from a GC root to it; raw adds what `am dumpheap` printed. Either way the hprof (always kept) or, on iOS with save, the report is listed by mem_artifacts",
    ),
    (
        "mem_vmmap",
        "device, bundle_id | pid, raw?, timeout_s?(120), save?; iOS: set?",
        "A running app's memory regions (iOS: the host's `vmmap --summary`; Android: /proc/<pid>/smaps by kind of mapping, \
         as root on a google_apis image, else through `run-as <package>` for a debuggable app, as on a google_apis_playstore \
         image): each region type's virtual, resident, dirty, swapped and (iOS) volatile and empty \
         bytes and count, the iOS malloc zones, and the totals. raw adds the report as printed; save keeps it as a memory artifact",
    ),
    (
        "mem_history",
        "device, bundle_id | pid, address, raw?, timeout_s?(120), set?",
        "The allocation stack of an address in a running app (the host's `malloc_history`), as events with their stacks; \
         needs the app launched with malloc_stack_logging (MallocStackLogging=1 logs live allocations only). raw adds \
         the report as printed",
    ),
    (
        "hang_watch",
        "device, bundle_id | pid, action?(start), threshold_ms?(2000, at least 250), since?, set?",
        "Watch a running app's main thread for stalls (iOS only). start reads the thread's scheduler state through libproc (a \
         poll costs microseconds; every second, or twice per threshold under 2 s) and, once it has been running at 50% of a core or \
         more for threshold_ms, captures its stack with the host's `sample`: one event {seq, kind: \"hang\", pid, stalled_ms, stack} \
         per stall. status lists the events after `since` (a seq); stop ends the watch and answers its events. Finds CPU-bound \
         stalls only: a thread blocked on a lock or I/O looks idle. Android: its ANRs are in crash_reports, with the blocking stack",
    ),
    (
        "mem_meminfo",
        "device, bundle_id | pid, raw?, details?(true), timeout_s?(120), save?",
        "A running app's memory by category (`dumpsys meminfo`, any app, no root): each category's PSS, private dirty and \
         clean, swapped and heap bytes, the total, with details the Dalvik rows, and the Views, Activities and other object \
         counts. raw adds the report as printed; save keeps it as a memory artifact",
    ),
    (
        "mem_alloc_sites",
        "device, bundle_id | pid, raw?, timeout_s?(120), limit?(500), save?",
        "Where a running app's live native memory is allocated from (malloc_debug's `backtrace` heap dump, `am dumpheap -n`; \
         needs the app launched with malloc_stack_logging, a userdebug image): its allocation stacks with the live count and \
         bytes of each, most bytes first, the sizes allocated and each frame's image and file offset. The dump has no pointers, so \
         this is Android's answer in place of mem_history, not a join by address. raw adds the dump as printed; save keeps it \
         as a memory artifact",
    ),
    // UI updates over a window (#663): which views or composables of a running app re-ran, how often.
    (
        "ui_updates",
        "device, app, source?, duration_s?(5), top?(50); iOS: set?, keep_trace?, skips?, causes?, relaunch?, dsym?; Android: mapping?",
        "Which UI of a running app updated over a window of duration_s (the caller drives the app meanwhile): totals and \
         the nodes that re-ran most, each with its file, line, updates, skips, time and causes where the source sees them, \
         and what the source can't see (limits). iOS, SwiftUI view body evaluations: source trace (default; the app's \
         own AttributeGraph trace, launched with ui_trace; relaunch true terminates an app that wasn't and launches it again \
         with the tracer, resetting its state, and the result says relaunched; skips or causes true traces at level 3, about \
         2.7 times the bytes, and fills skips and causes as classes; file and line are each app view's var body line from the \
         build's dSYM: dsym, else one beside the app or that Spotlight indexed for its UUID, else null and why in limits) or instruments (xctrace's SwiftUI template, the default device \
         set; fills causes). Android, Compose: source inspector (default; simee's agent in the app's \
         runtime counts every restartable composable's updates and skips, a debuggable app; mapping is a minified app's R8 \
         mapping.txt, at most 300 s) or trace (the Compose runtime's own trace sections in a Perfetto capture: passes, \
         frames and update time from any app, per-composable counts and causes when it bundles runtime-tracing, no skips, \
         at most 120 s). Each window is kept as a ui_updates record (record, or null and why in limits); on iOS, \
         keep_trace keeps the raw .ag-trace or .trace in it too (trace_file)",
    ),
    (
        "method_trace",
        "device, app, duration_s?(3), top?(30)",
        "ART method tracing of a running Android app over a window of duration_s (at most 8; the caller drives the app meanwhile): \
         every method entry counted, so the calls are exact, with each method's wall time (total and self), CPU time and \
         threads. composables lists the Compose functions (methods that take the compiler's Composer) by calls, methods \
         every method by total time, threads each thread's calls. The app must be debuggable or have <profileable \
         android:shell=\"true\"/>; any other writes an empty trace and the call says so. A traced app writes about 25 to \
         30 MB a second, read back over adb and dropped (nothing is kept), and runs slower while it is traced; calls \
         include a composable's skipped runs. Android only; the exact version of ui_updates' counts, with time",
    ),
    (
        "profile_vm",
        "device, seconds?(10), rate?(1000)",
        "A whole-system CPU profile sampled from the hypervisor for seconds (1 to 600) at rate Hz (10 to 10000): emu \
         stops every vCPU together each round, walks its frame-pointer stack through the guest's page tables and lets it go \
         on, with nothing running in the guest. A vCPU halted in WFI is idle. The guest kernel's frames are named from \
         /proc/kallsyms, read as root (su 0, a google_apis image) with kptr_restrict lowered for the one read; user-space \
         frames are [unknown] for now. Writes folded stacks (a flame graph's input) and a Perfetto trace beside emu's raw \
         samples in the AVD's state dir, and answers with their paths, the kernel, user and idle shares, the hottest leaf \
         functions (top), the rounds missed and the time sampling held each vCPU out of the guest (overhead). Past 5% of the \
         vCPUs' time the rate halves (slowed). simee's emu on Apple silicon only",
    ),
    (
        "containers",
        "device, sizes?; iOS: set?; Android: root?",
        "App data and bundle containers. Android: each third-party app's data dir (`data/user/0/<package>`) and APK dir; the \
         file methods take paths in one app's container (`data/data/<package>`, `data/user/<n>/<package>`, \
         `sdcard/Android/data/<package>`, the APK dir read only) and reach it through run-as for a debuggable app, otherwise \
         as root when adbd is root or `su 0` works. None of them runs `adb root` unless given root: true, since it restarts \
         adbd and drops the device's adb forwards and open shells",
    ),
    ("ls", "device, path?; iOS: set?; Android: root?", "List a directory under the device data dir (Android: in an app's container)"),
    ("read", "device, path; iOS: set?; Android: root?", "Read a file (base64; Android: at most 128 MiB)"),
    ("write", "device, path, text | base64; iOS: set?; Android: root?", "Write a file"),
    ("rm", "device, path; iOS: set?; Android: root?", "Remove a file or directory"),
    ("du", "device, path?; iOS: set?; Android: root?", "Size in bytes (Android: of a path in an app's container)"),
    (
        "clear_container",
        "device, path; iOS: set?; Android: root?, pm_clear?",
        "Empty a container (an app's data) without deleting it (Android: or a directory in one. pm_clear: true clears an app's \
         whole data dir with `pm clear --user <n>` instead, which reaches a release app without root but also stops the app, \
         wipes its external dir and resets its runtime permissions)",
    ),
    ("defaults_read", "device, domain, set?", "Deprecated, removed next release: use `prefs_read`. Read a preferences domain"),
    (
        "defaults_write",
        "device, domain, key, value, type?, set?",
        "Deprecated, removed next release: use `prefs_write`. Write a preference (type: string|int|float|bool)",
    ),
    (
        "prefs_stores",
        "device, bundle_id; iOS: set?",
        "An app's preference stores, each with the id the other prefs_* methods take: Android `shared_prefs/<name>.xml` and DataStore \
         `datastore/<name>.preferences_pb`, iOS the app's domain (its bundle id) and its app-group suites; any other iOS domain is \
         reachable by its name",
    ),
    (
        "prefs_read",
        "device, bundle_id, store?, fresh?; iOS: set?",
        "Every key of an app's preference stores (or one) with its typed value, {type, value}: string, int, long, float, double, \
         bool, string_set (Android), date (ISO 8601), data (base64), array and dictionary (iOS; of typed values), and the \
         read-only unsupported {native, raw} for what no type holds exactly. iOS reads integers as long and reals as double. \
         Without store, each store answers {store, values} or {store, error}. fresh (iOS): read through cfprefsd, one \
         in-device call, for writes it hasn't flushed to disk yet (it flushes about every 10 s)",
    ),
    (
        "prefs_write",
        "device, bundle_id, store, key, value, type(string|int|long|float|double|bool|string_set|date|data|array|dictionary); iOS: set?",
        "Set one key to a typed value (refused when the value isn't of its type or the store can't hold the type); visible says \
         whether the app sees it now or after_relaunch, app what was done to the app for it (untouched, stopped, relaunched: \
         a running Android app writes its old values back over the file), with a note on why",
    ),
    ("prefs_delete", "device, bundle_id, store, key; iOS: set?", "Remove one key; visible and app as prefs_write's"),
    (
        "prefs_batch",
        "device, bundle_id, store, ops([{key, type, value} | {key, delete: true}]); iOS: set?",
        "Set and remove several keys of one store, all or nothing: every op is checked first (each key once), then the store \
         is written once or not at all",
    ),
    (
        "prefs_watch",
        "device, bundle_id, store?, cursor?, wait_ms?, stop?; iOS: set?",
        "Changes to an app's preference stores (or one), as `logs` stream does: the first call starts a feed in this process and \
         returns a cursor; a call with it returns the changes since, {store, key, old, new, at}, oldest first, waiting up to \
         wait_ms (at most 60000) for one, and the next cursor (reset: the feed restarted, re-read; missed: changes dropped unread \
         past its 16 MiB; ended: the device stopped or nobody read it for 5 minutes, and a call without a cursor starts anew; stop: \
         true with a cursor ends its feed now)",
    ),
    (
        "observe",
        "device; iOS: set?",
        "Every window on every display with its accessibility tree, in one read by the device's resident reader: an observe \
         frame of wire format v1 (docs/observe.md: {wire, frame, platform, device, epoch, seq, captured_ns, device_uptime_ms, \
         source, read_ms, displays, focus, windows}). Android: simee's UiAutomation server (app_process, no APK), started by the \
         first observe or watch and left running until sim_android::ui's ui_stop or a reboot ends it (no API method stops it \
         yet); while it runs it holds the device's one UiAutomation connection. iOS: not yet (#2118). \
         No fallback: an error starts with its code, busy (another UiAutomation client holds the connection), not_booted, \
         not_built (the reader's dex can't be built), unsupported or extract",
    ),
    (
        "watch",
        "device, cursor?, wait_ms?, stop?; iOS: set?",
        "The device's UI as a feed, a long poll like prefs_watch: without a cursor it starts (or joins) the device's feed in \
         this process and answers {cursor, frames: [an observe frame]}; with the cursor, the diff frames since (docs/observe.md \
         \"Diffs\"), oldest first, each based on the one before, waiting up to wait_ms (at most 60000) for one, and the next \
         cursor (reset: true with a whole observe frame when the cursor's diffs are gone: replace what you hold; ended: the \
         feed ended, with error saying why when the reader failed, or nobody read it for 5 minutes, answered to its cursor \
         from then on; a call without a cursor starts anew; stop: true with a cursor ends it now and answers stopped: true \
         and ended: true, or stopped: false with a note when the cursor's feed had already ended or isn't one this process \
         runs). Errors as observe's",
    ),
    (
        "db_list",
        "device, bundle_id; iOS: set?",
        "An app's SQLite databases (Room, Core Data, GRDB, raw SQLite): {path, name, container, bytes, wal_bytes}, path as the file \
         methods take it. iOS: the app's data container and its app groups', on the host; Android: its data directory, through \
         run-as (a debuggable build)",
    ),
    (
        "db_tables",
        "device, bundle_id, path, snapshot?; iOS: set?",
        "A database's tables and views with their columns, {name, type, sql, columns: [{name, type, not_null, default, pk}]}, \
         read as db_query reads",
    ),
    (
        "db_query",
        "device, bundle_id, path, sql, params?, limit?(1-10000), snapshot?, if_changed?; iOS: set?",
        "Read with the platform's own `sqlite3 -json` (the host's on iOS, the guest's as the app on Android): read-only, at most \
         limit rows (500 unless asked), {columns, rows, row_count, truncated, token}. params binds ?1 or :name ({\"1\": v}, \
         {\"name\": v}; a blob as {base64}). Reads the live database through SQLite's own locking (WAL included); snapshot: true \
         reads a consistent copy of the database and its WAL instead. token is the database's and its WAL's size, inode and time \
         and the WAL index's header, read before the query; if_changed: <token> (sent with the same path and sql) answers {unchanged: true, token} from those alone while they are the same, so a \
         poller re-reads only after the app commits",
    ),
    (
        "db_exec",
        "device, bundle_id, path, sql, params?, limit?(1-10000); iOS: set?; Android: stop_app?",
        "Write with `sqlite3`: {changes, columns, rows (what RETURNING gave), app, running, through, note}. It goes \
         through SQLite's own locking beside the running app, which reads the rows on its next query but whose caches (Room \
         observers, Core Data objects) don't see it; Android stop_app: true runs am force-stop first",
    ),
    (
        "crash_reports",
        "device; iOS: set?; Android: bundle_id?",
        "Crash reports for this device, newest first: iOS entries are host file paths, Android entries are report text. Android: \
         the crashes, ANRs and tombstones the device's DropBox kept, each headed `<time> <tag> <process> pid <pid>: <summary>`, \
         after an `incomplete:` line when a tag's dump was cut; bundle_id keeps that app's",
    ),
    ("info", "device; iOS: set?", "Paths and identity, with the device's links"),
    (
        "network_shape",
        "device, preset?(offline|3g|edge|lte|lossy|very-bad|none), offline?, latency_ms?, down_kbps?, up_kbps?, loss_pct?; iOS: port_base?, port_count?, rules?([{pattern, offline?, latency_ms?, down_kbps?, up_kbps?, loss_pct?}]), proxy?(default true), inject?(false|true|\"launchd\"|\"boot\"), set?",
        "Shape the device's network without root. proxy: a shaping HTTP/SOCKS proxy set in the device's configd_sim. inject: an in-process socket shaper; \"boot\" reboots the device with it in launchd's environment so every process, WebKit included, is shaped live by the profile. \
         Android: the emulator's NAT through its console (`network speed <up>:<down>` kbit/s, `network delay <ms>`, and simee's `network loss <pct>`; what isn't given keeps the device's value, and only what changes is sent) and offline as airplane mode (`cmd connectivity airplane-mode`), returning the commands sent; \
         loss_pct means different things per platform: on iOS the percent of new connections that time out, on Android the percent of the guest's TCP, UDP and ICMP packets dropped in each direction. On Android it (so lossy and very-bad) is refused on the stock emulator, whose console has no loss command, and rules, port ranges, proxy and inject are refused on Android",
    ),
    (
        "network_state",
        "device; iOS: set?",
        "Current profile, proxy port, injection and inspection state (Android: the console's `network status`, as network_status, \
         and airplane mode as offline; a latency range set from the console reads as its mean, as does a loss that differs each \
         way; proxy_port is the inspection proxy's, null while not inspecting; injected false). trust_note: while inspecting \
         after trust: \"manual\", the CA left in Download and how to install it (not trusted until the person does). stale: a simee process that \
         exited left the device inspected (its CA trusted in the system or user store, or its proxy set): network_inspect \
         {on: false} cleans it up; inspected_by: another live simee process's pid",
    ),
    (
        "network_flows",
        "device, since?, seq?, bodies?, reveal?; iOS: set?",
        "Connections through the device's proxy: host, bytes, duration, outcome (iOS: and the `process`/`pid` that opened it, when a listing came while its connection was open); with network_inspect on, one per request with \
         status, url, headers, protocol and body sizes. Each carries `proxy_id`, the same for every flow of one proxy start and new on a \
         restart (`seq` begins again then). Credential headers (Authorization, Cookie, Set-Cookie, API keys, \
         tokens) read [redacted] and bodies are left out unless reveal: true (in MCP, not a read: confirmed, and refused to a \
         read-only client). since: only flows after that seq. seq: that flow (its bodies with reveal). bodies: include them \
         (needs reveal; Android: only while inspecting)",
    ),
    (
        "network_mock",
        "device, rules([{id, match?{method?, host?, path?, query?, headers?}, respond?{status?, headers?, body?, body_file?}, delay_ms?, rewrite_request?{path?, set_headers?, remove_headers?}, rewrite_response?{status?, set_headers?, remove_headers?, body?, body_file?}}]), expect?([rule]) | file; iOS: set?",
        "Mock rules in the device's inspecting proxy (rules act on what network_inspect decrypts or watches; HTTP/1.1 and \
         HTTP/2). The first rule whose match fits a request decides it: match by method, host and path (`*` matches any run), \
         query and headers ([name, pattern] pairs that must be there). respond: answer instead of the origin (status, \
         headers, a body (a string as it is, other JSON as JSON) or a body_file read each time); delay_ms: wait first (up to \
         120000; on HTTP/2 a forwarded request's delay holds the connection's later requests too); rewrite_request: change \
         the path or headers before the origin gets it; rewrite_response: change the origin's status or headers, or replace \
         its body. rules are written to simee's file for the device ([] clears them); expect (with rules) makes the set a compare-and-set: the rules the new list was built from, as network_mocks listed them. If the proxy follows other rules by now, nothing is written and the error says to list them again, so a client with a stale or partial view can't delete rules it never saw; file instead names an absolute path \
         to a JSON array of rules simee re-reads whenever it changes (relative body_files are found beside it). Connections \
         open when rules are set close, so the app's next requests meet them. Each flow a rule decided carries mocked: its \
         id. network_inspect {on: false} and network_clear drop the rules. Mocked hosts must still be \
         reachable: the proxy connects to the origin first. Returns rules (how many), file and inspecting",
    ),
    (
        "network_mocks",
        "device; iOS: set?",
        "The mock rules the device's proxy follows (network_mock), the file they come from, and error: why the file's latest \
         edit couldn't be read (the rules before it stay)",
    ),
    (
        "network_breakpoints",
        "device, rules([{id, match?{method?, host?, path?, query?, headers?}, on?(request|response), timeout_ms?(30000)}]); iOS: set?",
        "Breakpoints in the device's inspecting proxy (they act on what network_inspect decrypts or watches; HTTP/1.1 and \
         HTTP/2): a request (or, with on: \"response\", the origin's response to it) a breakpoint's match fits is held until \
         network_release lets it go, edited or as it was, or until timeout_ms (default 30000, at most 120000: a hold always \
         ends) runs out and it goes on as it was. Matching is as network_mock's, the first breakpoint of each stage that fits. \
         On HTTP/1.1 a held request or response holds its connection; on HTTP/2 a held response holds its stream only, while \
         a held request holds the connection's later requests (stream ids only go up) but not the responses already coming. \
         rules replace the old ones ([] clears them, and open connections stop holding at once); what was held goes on as it \
         was, and connections open when non-empty rules are set close, so the app's next requests meet them. Each exchange a breakpoint held carries breakpoint in network_flows: how \
         long, and whether it was edited, released as it was or timed out. network_inspect {on: false} and network_clear drop \
         the rules. Returns rules (how many) and inspecting",
    ),
    (
        "network_paused",
        "device; iOS: set?",
        "What the device's breakpoints hold now (network_breakpoints), oldest first: id, breakpoint, stage, method, host, \
         path, request_headers (credentials [redacted]), for a response status and response_headers, and held_ms, timeout_ms \
         and remaining_ms; and the breakpoints themselves",
    ),
    (
        "network_release",
        "device, id, edit?{respond?, rewrite_request?, rewrite_response?}; iOS: set?",
        "Let go of a held request or response (id from network_paused), as it was or edited. A held request takes edit \
         {respond: {status?, headers?, body?}} (the app gets this, the origin never hears of the request) or {rewrite_request: \
         {path?, set_headers?, remove_headers?}} (the origin gets the changed request; its body can't be edited); a held \
         response takes {rewrite_response: {status?, set_headers?, remove_headers?, body?}}. Bodies are given inline: a \
         string as it is, any other JSON as JSON. A hold that timed out or was released already is refused, and one whose app went away (it reset the \
         stream or closed the connection; a GOAWAY ends nothing) answers that the app is gone: such a hold leaves network_paused at once \
         and goes nowhere. A release that came first wins: the exchange goes on and the app's reset follows it. In MCP this \
         confirms like network_mock, since the app receives what the edit says. Returns released (the id), stage and edited",
    ),
    (
        "network_har",
        "device, path, bodies?, reveal?; iOS: set?",
        "Write the device's proxy log to path as a HAR 1.2 file (mode 0600) a browser's network panel imports: one entry per \
         request network_inspect decoded, tunnels left out and counted. Bodies only with bodies: true and credential headers \
         and secret query values as sent only with reveal: true (in MCP either is confirmed, and refused to a read-only \
         client). Returns entries, bytes and what the log (500 flows, 64 MiB of bodies and headers) had already dropped \
         (flows_dropped, bodies_dropped, headers_dropped), which the file's log.comment says too",
    ),
    (
        "network_replay",
        "device, flow(seq), reveal?, body_limit?(bytes, default 1048576), timeout_s?(30); iOS: set?",
        "Send a request network_flows captured again, from the host through the device's proxy so its shaping profile \
         applies, over HTTP/1.1 (HTTPS needs the `inspect` build feature). Returns status, status_text, outcome and error, \
         millis and ttfb_ms, response_headers (credentials [redacted] unless reveal: true) and, only with reveal: true, \
         response_body cut at body_limit. Refuses a tunnel inspection didn't decode, or a request whose body or headers \
         weren't kept whole. The replay is logged as a new flow. It goes out from the host's address, not the device's (in \
         MCP: confirmed every time)",
    ),
    (
        "network_inspect",
        "device, on, body_limit?(bytes, default 1048576); Android: trust?(\"manual\"|\"image\"); iOS: set?",
        "Decrypt the device's HTTPS through its proxy with this host's simee CA (iOS: in its keychain; Android: in its \
         system, APEX and user stores, which Chrome needs, on a google_apis image; an image without root, a Play Store \
         image, is refused unless trust: \"manual\", which leaves the CA in Download for the person to install from \
         Settings and says how in trust_note; trust: \"manual\" on an image with a root shell is refused: simee installs \
         the CA itself, omit trust). On an AVD simee's emu runs, an image without root takes the CA through emu's \
         system image instead (no su, at every boot until off, #713; trust: \"image\" asks for it on any image): the \
         answer says reboot_required, and dm-verity is off while it is declared; off withdraws it, effective at the \
         next boot. Pinned hosts pass through. Off closes decrypted connections and removes \
         the simee CA files the device's record says inspection wrote (a CA cert_install or a person added stays) and \
         its proxy setting, from any simee process (after one that crashed too); after trust: \"manual\" it removes \
         only the file left in Download, answers ca_removed: false and notes that a CA installed from Settings stays \
         trusted until the person removes it. Needs the `inspect` build feature to turn on, not to turn off",
    ),
    (
        "network_clear",
        "device; iOS: set?",
        "Remove shaping and inspection: clear the device proxy, stop the proxy, remove injection and the simee CA, also what a \
         simee process that exited left (Android: `network speed full`, `network delay none`, `network loss none` under simee's \
         emu, and airplane mode off)",
    ),
    (
        "port_reverse",
        "device, action?(add|list|remove), device_port?, host_port?",
        "Map a port on the device to a port on the host (`adb reverse tcp:<device_port> tcp:<host_port>`), so an app reaches \
         a dev server on the host at localhost:<device_port>. add (host_port defaults to device_port; one mapping per device \
         port, a new one replaces it) records the mapping for the device, so a boot through simee makes it again (adbd forgets \
         it when the device stops) and deleting the device clears it; on a stopped device it is made at the next boot. remove \
         takes device_port. Every action returns running and reverses: device_port, host_port, recorded (false: made by \
         another tool's `adb reverse`) and active (whether the device holds it now; null while stopped). Not on iOS: a \
         simulator shares the Mac's network, so a server on the Mac is already at localhost in it",
    ),
    // Android fault injection over adb's shell (#165).
    (
        "fault",
        "device, kind(doze|standby_bucket|inactive|battery_saver|data_saver|thermal|always_finish_activities|trim_memory|kill|storage_fill|reset), \
         on?, bundle_id?, pid?, bucket?(active|working_set|frequent|rare|restricted), \
         status?(none|light|moderate|severe|critical|emergency|shutdown), \
         trim_level?(hidden|running_moderate|background|running_low|moderate|running_critical|complete), free_mib?",
        "Put the device in a fault condition (on, the default), or take it out with on: false, over adb's shell: doze (`dumpsys deviceidle \
         force-idle deep`, off `unforce`), standby_bucket (an app's `am set-standby-bucket` to bucket; off puts back the one it \
         had, and leaves an app simee never set alone), inactive (`am set-inactive`), battery_saver (`settings put global low_power`), data_saver (`cmd netpolicy set \
         restrict-background`), thermal (`cmd thermalservice override-status` to status, API 29+; off `reset`), \
         always_finish_activities (`settings put global always_finish_activities`) and storage_fill (a ballast file at \
         /data/local/tmp/simee-ballast sized from `df` to leave free_mib free on /data, replacing an earlier one only once the new size is valid; off removes it). Doze and battery saver \
         first unplug the battery (`dumpsys battery unplug`), and `dumpsys battery reset` runs once neither is on, or when turning one on fails; both overwrite a level, charging or AC state set earlier with `battery`, and \
         `reset` restores the real battery the same way. trim_memory (`am send-trim-memory` to bundle_id or pid at trim_level; a foreground app takes only \
         running_moderate, running_low and running_critical, and the error names that cause) and kill (`am kill`: a background app's \
         processes; an app still running afterwards is an error saying it is in the foreground) act once. reset turns every condition off and puts back each app simee changed (kept in the AVD's simee/fault.json). \
         Returns the commands run and the state after (as fault_state); output that says a command failed is an error",
    ),
    (
        "fault_state",
        "device",
        "Which faults are active (active, by kind) and what the device reports for each, null where it can't say: doze \
         (deep idle forced) and idle_state, battery_saver, data_saver, thermal_override and thermal_status, \
         always_finish_activities, storage (/data's total_bytes and free_bytes), ballast_bytes (null without a ballast) \
         and packages: each app simee set a bucket on or made inactive, its bucket now, bucket_before and inactive",
    ),
    // The host's half of inspection (#1372): its CA and every device given it, no device named.
    (
        "inspect_ca",
        "",
        "This host's simee inspection CA and the devices given it, naming no device and making nothing: ca (null until \
         network_inspect first turns on; else label, subject, issuer, sha256, not_before, not_after, expires, expired and \
         certificate, its PEM file; never the key), directory (simee's inspect state) and devices, one per inspection \
         record: platform, device, inspecting (the simee process that turned it on still runs; false: a leftover that \
         network_inspect {on: false} or network_clear undoes), pid, since_ms, proxy_port (the host port of the device's \
         proxy, on 127.0.0.1), ca_sha256 (each simee CA the device was given) and current (one of them is this CA)",
    ),
    // A device's trusted CAs (#685), beside HTTPS inspection, whose CA they report on.
    (
        "certs",
        "device; iOS: set?",
        "The device's trusted certificate authorities: system (the image's or runtime's own) and user (added: cert_install, \
         Settings, HTTPS inspection), each with label, subject, issuer, SHA-256, expiry, whether it is a CA, removable, added (put on the device, not shipped with it; the same on both platforms), file and disabled (Android's store file and whether the system CA is switched off; null on iOS), declared (Android: declared for the AVD's image, #713; null on iOS) and simee \
         (a simee inspection CA), user first; and inspection_ca: whether this host's simee CA is in the device's stores (present) and, on Android, \
         trusted (iOS: null, its per-root trust settings aren't read). Android: the \
         store apps read (Android 14+: Conscrypt's APEX store, or `/system/etc/security/cacerts` when `dalvik.vm.extra-opts` sets \
         `-Dsystem.certs.enabled=true`, as a CA declared through the image does) and the user store, which needs root (a google_apis image); \
         iOS: the roots added to the device's trust store, and its runtime's system roots",
    ),
    (
        "cert_install",
        "device, pem, scope?(system|user); iOS: set?",
        "Trust a CA certificate (PEM, or base64 DER) on the device; one it already trusts changes nothing (already: true). \
         Android, needs a google_apis image (root): scope system (the default) is trusted by every app until reboot, through a \
         tmpfs over the system store (and on Android 14+ over Conscrypt's APEX store); user goes in the user store, trusted only \
         by apps whose network security config opts in. iOS: a root in the device's trust store (simctl keychain \
         add-root-cert), needs it booted; scope user only",
    ),
    (
        "cert_remove",
        "device, fingerprint; iOS: set?",
        "Stop trusting a CA added to the device, by its SHA-256 or the start of it, at least 16 hex digits as `certs` prints them (colons and case don't matter; a start that fits several CAs is refused with them named): Android's \
         user store and simee's system-store tmpfs (with the last CA in it, simee's tmpfs and APEX binds are unmounted, an older \
         simee's this boot included; another tool's mount stays and the answer's `note` says so; a CA under a mount simee can't \
         prove is its own is an error that says to reboot), iOS's trust store (trustd restarts). A CA \
         the image or runtime ships is refused",
    ),
    (
        "audio_state",
        "device; iOS: set?",
        "Device audio settings. iOS: the routed host UIDs and volume, and every host audio device. Android: from `dumpsys audio`, \
         the media stream's volume (as audio_volume's level) and mute, every stream's index, range, mute and output devices, the \
         ringer mode and the audio focus stack with its owner; no host devices (emu plays on the host's default output)",
    ),
    (
        "audio_volume",
        "device, level(0-100); iOS: set?",
        "Device output volume. iOS: 100 = unity, for audio clients started afterwards. Android: the media stream's volume index, \
         the level scaled to its range, live (`cmd media_session volume`, or `media volume` on older images; as root on \
         API 34, whose shell is refused)",
    ),
    (
        "audio_route",
        "device, scope(input|output), uid | \"default\", set?",
        "Pin the device's input or output to a host device (any device, including loopback); applies to clients started afterwards. \
         Android: not available: emu's sound card uses the host's default output and input, with no \
         per-device route, and the guest has one output, the card",
    ),
    (
        "audio_capture_start",
        "device, path?(.wav); iOS: mute?, set?",
        "Capture this device's audio output; returns capture_id. iOS: a process tap (no driver); mute silences it on the host \
         meanwhile. Android: emu's sound card's playback tap, the PCM the guest plays as it wrote it (a WAV at path, or a file \
         of simee's that the stop measures and removes); one capture per device; simee's emu only",
    ),
    (
        "audio_capture_stop",
        "capture_id",
        "Stop a capture: frames, sample_rate, duration_ms, rms, peak, dbfs, path. Android adds channels, dropped_frames, \
         format and peak_hz (the strongest tone's frequency, null for silence)",
    ),
    (
        "audio_mute",
        "device, on; iOS: set?",
        "Silence (or restore) this device's audio; returns whether it is muted. iOS: on the host, a per-device null sink. Android: \
         mutes the guest's media stream: `cmd audio adj-mute` on API 35 and later; earlier images set its volume to 0 and the \
         unmute restores the volume it had",
    ),
    // Device cameras (#323): host cameras, virtual cameras and synthetic sources (`sim-camera`).
    (
        "camera_sources",
        "kind?(host|virtual|synthetic)",
        "The sources a device camera can link to, each with the `source` id camera_link takes: the host's cameras (built-in, \
         external, Continuity Camera, and virtual cameras such as OBS Virtual Camera, flagged `virtual`) and the synthetic kinds \
         (pattern:testcard, qr:, text:, image:, video: on macOS and Linux, solid:); and the host's camera permission (macOS: the TCC status of the app that \
         started the server, with the fix when it blocks capture), read without ever prompting",
    ),
    (
        "camera_link",
        "device, facing(back|front|both), source; iOS: set?",
        "Feed a device camera from a source: a source id (webcam:<id>, pattern:testcard, qr:<text>, text:<text>, image:<absolute path>, video:<absolute path> (macOS and Linux, looped), \
         solid:<color>; emulated is the test card, none turns the camera off) or a host camera's name, index or part of its name \
         (obs finds OBS Virtual Camera; an ambiguous one fails listing the matches), saved by its stable id; a `device:<name>` source is saved with its kind and identity when linked, `device:ios:<udid>` for a simulator or `device:android:<avd>` for an AVD, \
         never the name or `booted`, and opens only that kind, so a device that later answers to the name (or an AVD created under a deleted simulator's UDID) can't take the link over; \
         write `device:android:<name>` or `device:ios:<name>` yourself to pick one, which a name an AVD and a simulator both answer to requires (a name no device has yet is saved as written, and links saved without a kind open an AVD of that name first, else a simulator, except a bare string shaped like a simulator's UDID, which is always the simulator: #1268 saved those). \
         Saved with the device: \
         it comes back on every boot and survives a server restart. Android: a running device is relinked live through emu's console \
         (`camera link`), a shut-down one gets it at boot (-camera-back, -camera-front); a camera that was off at boot appears only \
         after a reboot (the guest lists its cameras once). iOS: injects the camera shim device-wide and serves the source from the running server (needs `simee serve`; back and front are linked independently, each on its own feed; apps already running need a relaunch)",
    ),
    (
        "camera_unlink",
        "device, facing?(back|front|both); iOS: set?",
        "Remove a device camera's link (default both): it goes back to the AVD's own camera (config.ini hw.camera.*), live on a running \
         device and at every boot",
    ),
    (
        "environment",
        "device?, name?(daylight|sunlight|forest|highway|night_city|jogging|off), time_of_day?(0-24), weather?(clear|overcast|rain), intensity?(0-4), \
         coating?(glossy|anti_reflective|matte), brightness?(0-1), heading?(-180-180), cloud_cover?(0-1), tilt?(-90-90), roll?(-180-180), polarized?, \
         cadence?(120-220), hold?(hand|wrist), paused?, motion_time?(0-3600), render_quality?(low|medium|high|auto)",
        "The environment the desktop's 3D view lights the device with, saved per device (#1378): glare, reflections and motion over \
         the screen's glass, as it looks outdoors in the sun. With no parameters, reads it. `name` sets a place (`off` clears it) and \
         starts from its own time and weather; the rest override the saved one: `time_of_day` (hours) sets the sun's place and \
         light, `weather` the sky and rain on the glass, `intensity` scales every light, `coating` the cover glass (glossy, \
         anti_reflective or matte), `brightness` the screen's own light against it (0-1), `heading` which way the user faces (degrees: the sun moves round the sky), `render_quality` pins the cost \
         (`auto` follows the frame time). `sunlight` (#1379) is direct sun on the glass: `cloud_cover` (0 clear to 1 overcast) thins the sun, `tilt` leans the \
         device back (degrees; the glint lands when tilt is about half the sun's elevation), `roll` turns it about its axis and `polarized` puts polarized sunglasses \
         between the user and the glass. `forest` (#1381) is a hike under a leaf canopy: green light, the sun only through gaps in the leaves as \
         sunflecks drifting over the screen, and a walking hand's sway. `night_city` (#1380) is a street at night: streetlights, lit windows, neon signs and \
         passing cars mirrored in the glass as out-of-focus discs (the eye focused on the screen blurs every distant light to one size), the screen dimmed for \
         the dark unless `brightness` says otherwise, and `surround_ratio`: the screen's white to the street's luminance (IES RP-1 sets 3:1 near, 10:1 remote). \
         `highway` (#1382) rides in a car, for a head unit or a phone in a mount: the road's curves sweep the sun \
         across the glass and its vibration jitters the light, `time_of_day` after dusk dims the screen to night brightness and lights the cabin, \
         and `weather: rain` puts rain and wipers on the windshield, not on the device's glass. \
         `jogging` (#1383) is a run on a wooded trail: `cadence` (steps a minute, 170 unset) sets the bob and sway, `hold` \
         carries a phone in the `hand` or a watch on the `wrist` (raised and turned toward the eye for a glance every 8 s; unset, the desktop follows the device: \
         a watch on the wrist), and the trees' shade passes over the glass. `motion_time` (seconds) freezes any motion at that moment, `paused` true freezes it \
         (at 0 s unless `motion_time` says) and false runs it again. Returns the environment, its settings, what its light comes to (`summary`, `sun_lux`, \
         `screen_nits`, `contrast_ratio`: the screen's white to black under the glare; under a canopy `shade_contrast_ratio` and \
         `sunfleck_contrast_ratio`), a runner's `gait` and `paused_at`, and the environments there are. It changes how the device is drawn, never its frames: `screenshot`, streams \
         and recordings stay the device's own, and taps and overlays work through the glass",
    ),
    (
        "device_finish",
        "device?, finish?, body?, bodies?, platform?(ios|android), form_factor?; iOS: set?",
        "The case color the desktop's 3D view draws the device in, saved per device (#1471). With no parameters, reads it: `finish` is \
         `default` (the body's own), a color's name from the body's list (`deep-blue`, `peony`: an iPhone's, a Pixel's, a watch case's \
         or an iPad's real colors) or a custom `#rrggbb`. `finish` sets it (`default` clears it). The device's own 3D body decides which colors it may be set to (a color it isn't sold in is refused, listing the ones it is) and its `swatches` (id, label, frame and back colors) come back. That body is the one the desktop draws (#1515): an Android device's hardware row unless it runs, then the body \
         its AVD's own screen and hinge make. A color is refused, and nothing saved, when it can't be checked: the device (a running \
         AVD's config) can't be read or has no 3D body; `default` always clears. `body` (a device type such as `iPhone-17-Pro` or \
         `pixel_9`) lists that body's swatches instead, with no `device` needed (then the result is the body's `body`, `name` and \
         `swatches`); a finish set with it is still checked against the device's own body, and refused when `body` names another. \
         An unknown `body` is refused naming the nearest ids. `bodies: true` lists every id `body` accepts (`id`, `name`, \
         `platform`, `form_factor`; `platform` and `form_factor` narrow it), no device needed; with a `device`, `platform` picks the platform it is looked up on, as on every device method. A deleted device's saved look (finish and environment) is removed with it. It changes how the device is drawn, never its frames: `screenshot`, streams and recordings stay the \
         device's own",
    ),
    (
        "camera_links",
        "device?; iOS: set?",
        "Each linked device camera (one device, or every device): facing, source (and a host camera's name), live (what the running \
         emulator shows) and state: linked, saved (applies at the next boot), relinked (changed from the console; the next boot \
         restores the saved link), unsaved (linked from the console only), off, source missing (the host no longer lists the camera: \
         the device shows the test card until it is back) or permission missing, with the fix",
    ),
    (
        "network_env",
        "device, set?",
        "Environment that makes one app launch shaped; for simctl, prefix each key with SIMCTL_CHILD_ (not on Android: an app starts \
         from an intent with zygote's environment, and the emulator's NAT shapes the whole device, not one app)",
    ),
    (
        "console",
        "device, command | commands",
        "Emulator console commands (`adb emu`'s protocol: sensor, geo, sms, gsm, finger, power, ...); reply lines",
    ),
    // The console's hardware controls as typed methods (`android_controls.rs`, #160).
    (
        "battery",
        "device, level?(0-100), charging?, ac?, status?(unknown|charging|discharging|not-charging|full), health?(unknown|good|overheat|dead|overvoltage|failure|cold), present?",
        "The emulator's battery (the console's `power`): set the level in percent, plug in or unplug the charger (charging: AC on \
         and charging, or AC off and discharging), or set ac, status, health and present one by one; with nothing to set, reads \
         it. Returns level, ac, status, health and present as the emulator reports them (`power display`), which the guest's \
         `dumpsys battery` shows",
    ),
    (
        "cellular",
        "device, rssi?(0-31), voice?(home|roaming|searching|denied|unregistered), data?(home|roaming|searching|denied|unregistered)",
        "The emulator's cellular radio (the console's `gsm`): the signal strength (rssi, TS 27.007's 0 for -113 dBm or less to \
         31 for -51 dBm or more, which the guest shows as bars) and the voice and data registrations (data unregistered drops \
         cellular data only; network_shape offline, airplane mode, takes the whole device offline). Returns voice and data as `gsm status` reports them (null \
         for a state it calls unknown)",
    ),
    (
        "phone_call",
        "device, action?(incoming|accept|busy|hold|cancel|list), number?",
        "A call's far end (the console's `gsm`): incoming rings the device from number; accept answers the device's outgoing \
         call to number (or takes it off hold), busy refuses one, hold holds the call and cancel hangs up. Returns the calls \
         (`gsm list`): direction (inbound|outbound), number and state (incoming, waiting, active, held, ringing, or unknown \
         while dialing); list (the default) only lists",
    ),
    (
        "sms",
        "device, from, text",
        "Deliver an SMS to the device (the console's `sms send`), which the guest's SMS provider stores and the default SMS \
         app shows: from is a phone number (digits, * and #, an optional leading +; at most 20) or a sender name of at most \
         11 letters and digits; text is one line (its runs of spaces arrive as one), sent in several parts when long",
    ),
    (
        "memory",
        "device, target_mib?",
        "The device's memory as the emulator sees it (emu's console `memory`; not on the stock emulator): host_rss_bytes (the \
         emulator process's resident memory on the host), guest_ram_resident_bytes (how much of the guest's RAM that is, measured over emu's \
         own mapping; macOS counts those pages twice in host_rss_bytes and the footprint) and, when it runs with -balloon, the virtio-balloon: balloon (none, \
         waiting for the guest's driver, no_driver, or active; a booted guest without the driver gets virtio_balloon loaded \
         over adb as root, since stock images never load it, and no_driver means it can't be: no su, or no module), reporting (free page reporting on: pages the guest leaves free go back to \
         the host), balloon_bytes and target_bytes (what it holds and was asked to), reported_bytes and released_bytes (what \
         the guest reported free and the host got back since boot), and guest {total_bytes, free_bytes, available_bytes, \
         caches_bytes} from the guest's own statistics, asked for fresh (null until its driver sends them). target_mib asks \
         the balloon to hold that many MiB of the guest's memory (0 lets it all go; refused past the guest's RAM less 256 MiB or a tenth, whichever is \
         more, from boot on; needs -balloon, which software mode lacks), then reports; the guest gives memory back under pressure on its own",
    ),
    (
        "sensor",
        "device, name?(acceleration, gyroscope, magnetic, orientation, temperature, proximity, light, pressure, humidity, ...), values?",
        "The emulator's sensors (the console's `sensor`): set one to values (acceleration, gyroscope, magnetic and orientation \
         take 3, rgbc-light 4, the rest 1) or, with no values, read it; returns name and values as the emulator reads them \
         back. With no name, lists the sensors the device has ({sensors})",
    ),
    (
        "shake",
        "device, duration_ms?(1000), intensity?(30)",
        "Shake the device: the accelerometer swings intensity m/s² each way along the device's x axis every 50 ms for \
         duration_ms (at most 60000), over one console session, then goes back to what it read before, even when a swing fails",
    ),
    (
        "motion_trace",
        "device, action(record|replay), sensors?, duration_ms?, interval_ms?, trace? | csv?, hold_last?",
        "Record or replay the emulator's motion sensors over time (#191, the console's `sensor get` and `sensor set`). record: \
         reads sensors (by default the acceleration, gyroscope and magnetic ones the device lists) every interval_ms (10-1000, 20 \
         by default) for duration_ms (at most 60000, 5000 by default) and returns {sensors, interval_ms, duration_ms, samples: \
         [{t_ms, sensor, values}]}, a row when a sensor's values change. replay: sets a trace's samples (record's result, its \
         samples, or a path to that JSON) or csv's rows (`t_ms,sensor,v1[,v2,v3]`, the text or a path) at their times over one \
         console session (at most 60 s), then puts each sensor back to what it read before unless hold_last; returns {samples, \
         sensors, duration_ms, restored}",
    ),
    (
        "rotate",
        "device, orientation?(portrait|landscape-right|portrait-upside-down|landscape-left; iOS); iOS: set?",
        "Rotate 90° clockwise, or to an orientation (iOS). An iPhone Duo turns both screens, finding its hinge pose first \
         (can take seconds)",
    ),
    (
        "fold",
        "device, folded(true|false) | angle(0-180; 0-360 dual-screen) | posture(closed|half-opened|opened|flipped|tent|laptop); iOS: continuous?, motion?(sweep|hand), duration?(0-10), profile?(continuous|fade|default), band?(fast|medium|slow|any), orientation?(portrait|landscape-right|portrait-upside-down|landscape-left), set?",
        "Set a foldable's hinge. Android: as the console's fold, unfold and posture do (the hinge sensor, the posture and, folded, \
         the outer screen). iOS: an iPhone Duo's (0-180°, inward only: closed, half-opened is the 100° book posture, laptop the book \
         turned hinge-level, tent 70° hinge-level, on the cover screen when it comes from closed and the inner one from open, opened), which SpringBoard moves to, moving the \
         content to the inner screen when it opens past its swap boundary. motion sweep (default) is SpringBoard's synthetic sweep: \
         duration in seconds (default: SpringBoard's median hand fold per direction, faster opening than closing; 0 is the instant \
         swap, only from closed) and profile (default continuous, as the real device: the inner screen lights mid-fold; fade \
         cross-fades; default is SpringBoard's selected one). motion hand replays one whole sweep of SpringBoard's 100 Hz hand \
         recording of the real device to closed or opened, of a band's speed (default medium, about 0.6 s). orientation (iOS) is the one SpringBoard \
         is told with the fold (laptop and tent: landscape-right, the hinge on top). Returns angle (where SpringBoard left the hinge \
         when it says, named in angle_source, else the target), target, posture (Android: closed, half-opened, opened, flipped or tent, or unknown when the guest reports none of them; iOS: closed, half-opened, opened, and laptop and tent by name unless an orientation other than the hinge-level one turns them into the book, half-opened; iOS posture by angle is SpringBoard's own boundaries: closed below 5°, opened from 176°, half-opened between; iOS only: springboard_posture, SpringBoard's own name for the angle), folded, the size the guest lays out for (iOS: of \
         the screen in use, named in display), and on iOS motion, profile, band, duration, orientation and seconds (the fold's time). iOS: a new set of fold options first parses SpringBoard's settings, about 4 s once \
         before the hinge moves and not in seconds; the 32 most recent sets are kept. iOS continuous (with angle alone, iOS 27.2) moves the hinge as \
         Xcode's hinge slider does, through the runtime's device-state relay, which takes it there over 0.3 s while SpringBoard's \
         continuous fold follows; it returns once the angle is sent, with angle (the whole degrees sent, 0-180), target and posture. \
         Send angles as a slider moves, every 1/30 s or so: SpringBoard settles a hinge held mid-way to one screen. The first call \
         starts the device's relay program, kept until shutdown, erase or delete",
    ),
    (
        "xr",
        "device, action(recenter | rotate|move: x, y, z | options: environment(day|night), passthrough(0-1) | input: mode(mouse|hand|eye) | viewport: mode(pan|zoom|rotate) | pointer: x, y, phase?(move|down|up|click) | hand|eye: x, y, press?(aim|press) | gesture: gesture(left-pinch|left-grab|left-poke|right-pinch|right-grab|right-poke))",
        "Android XR: turn (radians) or move (meters) the head, recenter, set the room and passthrough, the input mode, aim or pinch the hand ray and look or select with gaze at pixels (stock's gRPC hand and eye events), a hand gesture, or point the dual-mode mouse",
    ),
    (
        "select",
        "device, extent?(all|left|right|up|down|word_left|word_right|line_start|line_end), count?",
        "Android: select text in the focused field with key presses: Ctrl+A for all, else Shift (and Ctrl for words) with the arrow, Home or End keys (before API 34, with no Ctrl, Alt forms), `count` steps (default 1, at most 1000). `type` with `clear` empties the field first",
    ),
    (
        "touchpad",
        "device, x, y, phase?(down|move|up|tap) | x, y, to_x, to_y, duration_ms? (a swipe)",
        "Touch or swipe the touchpad beside the screen, in touchpad units (Android XR display glasses: `hw.touchpad0`)",
    ),
    (
        "stylus",
        "device, x, y, phase?(tap|hover|down|move|up|leave), pressure?(1-255), button?, eraser? | x, y, to_x, to_y, duration_ms? (a stroke); iOS: set?",
        "A stylus on the touch screen at the screenshot's pixels. Android: what the stock emulator's gRPC pen events send: hover over it, \
         touch, move, lift or leave, with the barrel button or the eraser end; or draw a stroke. iPad: the Apple Pencil \
         (UITouch type .pencil): tap, down, move, up or a stroke; hover, pressure, button and eraser are refused (the \
         simulator's touch screen has none)",
    ),
    // Android Auto (#437). Before `rotary` and `vehicle` so the schema probe, which switches fake devices for those two, visits `fold` once.
    (
        "car_start",
        "device, input?(touch|rotary|hybrid), resolution?(800x480|1280x720|1920x1080), dpi?(160), headless?(false)",
        "Android Auto projection: run Google's Desktop Head Unit (installed by `emu -provision-dhu`) against a booted phone and supervise it \
         (its PID is kept in the AVD's simee directory). Needs Android Auto on the phone (6.0 or newer) with its head unit server running \
         (developer mode, then \"Start head unit server\"); each phone gets its own adb forward to port 5277 and its own head unit. Then \
         tap/swipe/screenshot with display=car, and `vehicle` sets speed, gear, night and parking-brake. Returns pid, serial, \
         forward_port, resolution, dpi, input and headless",
    ),
    (
        "car_stop",
        "device",
        "Stop the phone's Desktop Head Unit and remove its adb forward; a head unit that already exited just has its record cleared",
    ),
    (
        "rotary",
        "device, ticks | delta (Digital Crown units; iOS); iOS: set?",
        "Turn a watch's rotary input: the Wear OS crown or bezel, the Apple Watch Digital Crown",
    ),
    (
        "vehicle",
        "device, property?(VHAL name or id: GEAR_SELECTION, gear, speed, 0x11600207, ...), area_id?, value?",
        "Android Automotive's vehicle HAL: list every property's value, read one, or set one when `value` is given \
         (typed by the property: drive, 12.5, true); through the emulator console's `car` command (simee)",
    ),
    ("watch_gesture", "device, gesture(double-tap|wrist-flick), set?", "An Apple Watch hand gesture"),
    ("remote_swipe", "device, direction(up|down|left|right), duration_ms?, set?", "Swipe on the Siri Remote's touch surface (Apple TV)"),
    (
        "pointer",
        "device, x, y, action?(move|click|down|up), button?(primary|secondary), hold_ms? | x, y, to_x, to_y, button? (a drag), set?",
        "The iPad's pointer (a mouse, as Simulator.app's pointer capture connects): move it to the screenshot's pixels and hover there, click, \
         press or release a button there, or drag to to_x, to_y. Exact on iOS 26.5, within ~20 pt on 27.2. A button held by \
         `down` keeps the pointer's place for the next calls on a server (`simee serve`, or `simee mcp`) until a reboot; `down` \
         without one, `up` with nothing held, and `move`/`up` after a failed call lost the held button are refused",
    ),
    (
        "vision",
        "device, action(gaze|pinch: x, y, phase?(click|down|move|up) | look: yaw, pitch | move: dx, dy, dz | recenter), set?",
        "Apple Vision Pro only (visionOS 26.5 and 27.2): rest the gaze on the screenshot's pixels (gaze), look and pinch there \
         (pinch: a click, or down, move and up for a drag, which holds the pinch on a server, `simee serve` or `simee mcp`), turn the head by \
         yaw (positive turns left) and pitch (positive looks up) degrees (look; pitch stops at ±89), move it by meters in its \
         level frame, x right, y up, z back (move), or put it back (recenter). The head is held per device and boot in the \
         process that runs the call, so on a server or `simee mcp` turns and moves add up; a CLI call without a server starts \
         from recentered. Returns \
         the head: yaw, pitch, position [x, y, z] and pinching",
    ),
    (
        "carplay",
        "device, on, set?",
        "Attach (or detach) the CarPlay display to a booted iPhone (iOS 27 through a CarPlayApp shim); then tap/swipe/screenshot with display=carplay. On iOS 27 `on` fails (CarPlay left off) if CarPlayApp isn't running afterwards, and `off` fails if CarPlayApp survives its kill; `shutdown` runs `off` first while CarPlayApp is running, so the shutdown writes no crash report",
    ),
];

/// Per-connection state: each backend's service connection, created on first use.
#[derive(Default)]
pub struct Session {
    pub(crate) ios: crate::ios::Session,
    pub(crate) android: crate::android::Session,
    pub(crate) prefs: crate::prefs::Session,
    pub(crate) observe: crate::observe::Session,
    pub(crate) camera: crate::camera::Session,
    /// A host state admission judges by instead of this host's (and the seed costs).
    #[cfg(test)]
    pub(crate) fake_host: Option<sim_host::admission::HostState>,
    /// The iOS device set the environment names, instead of `SIMEE_IOS_DEVICE_SET`'s.
    #[cfg(test)]
    pub(crate) fake_env_set: Option<Option<String>>,
    /// The farm's directory (queue and ceiling); `None`: no farm, as with no state directory.
    #[cfg(test)]
    pub(crate) fake_farm_dir: Option<std::path::PathBuf>,
    /// The devices the farm counts as running, instead of the host's.
    #[cfg(test)]
    pub(crate) fake_running: Option<Vec<Value>>,
    /// The state directory homes are recorded in. Under test the real one is never used, so a
    /// test that creates devices can't append its temp homes to the user's tooling registry
    /// (#951); `None` records nothing.
    #[cfg(test)]
    pub(crate) fake_state_dir: Option<std::path::PathBuf>,
    /// The processes the tooling inventory (and `storage`, `reclaim`) lists instead of the host's
    /// `ps` (`tooling::host_processes`); `Some(None)`: they can't be listed.
    #[cfg(test)]
    pub(crate) fake_processes: Option<Option<Vec<(i32, String)>>>,
}

impl Session {
    /// A session whose Android backend uses this SDK and AVD home instead of the environment's.
    pub fn with_android(android: sim_android::Android) -> Session {
        Session {
            observe: crate::observe::Session::with_android(android.clone()),
            android: crate::android::Session::with(android),
            ..Session::default()
        }
    }

    /// This session with the host's cameras replaced by these, (id, name, virtual) each, and the
    /// camera permission authorized or denied: for front ends' tests of the camera methods.
    #[doc(hidden)]
    pub fn with_cameras(self, cameras: &[(&str, &str, bool)], authorized: bool) -> Session {
        Session { camera: crate::camera::Session::fixed(cameras, authorized), ..self }
    }
}

/// Methods that work on every platform's devices (or need no device).
const ALL_PLATFORMS: &[&str] = &[
    // The host's tools: Android's SDK, AVD homes and goldens (#859), Apple's Xcodes, runtimes and
    // device sets (#865), and their updates (#860).
    "tooling_inventory",
    "tooling_check",
    // Stage and apply what the check found: Android's packages (#862), Apple's runtimes (#867).
    "tooling_stage",
    "tooling_apply",
    // Hold a package or an iOS runtime build back from updates and cleanup (#863, #1980).
    "tooling_pin",
    // The plan, then the plan's token: cleanup of what the SDK and the simulators hold (#864).
    "tooling_cleanup",
    // Disk use and its cleanup, across both platforms (#1495).
    "storage",
    "reclaim",
    "storage_mark",
    "help",
    "identity",
    "host",
    "devices_usage",
    "form_factors",
    "devices",
    "runtimes",
    "create",
    "delete",
    "boot",
    "boot_many",
    "admission_check",
    "farm_status",
    "farm_ceiling",
    "scene_get",
    "scene_set",
    // One device's 3D scene described and rendered with no window (`scene_view.rs`, #156).
    "scene_describe",
    "scene_render",
    // A point of that scene as the device pixel it lands on, and a tap there (#156).
    "scene_locate",
    "scene_tap",
    // A scripted run of the scene: `scene_set` on a timeline (#254).
    "scene_play",
    "clone",
    "rename",
    // Portable bundles: an AVD's disks, a simulator's data directory (#170, #421).
    "export",
    "import",
    // One app out of a device and into another (#174).
    "app_export",
    "app_import",
    "shutdown",
    // Device state, on Android over adb and the AVD's disks (#418).
    "erase",
    "status_bar",
    "clear_status_bar",
    "increase_contrast",
    // The display accommodations by one set of names (#674).
    "accessibility",
    "accessibility_reset",
    // Over adb on Android (#159).
    "appearance",
    "privacy",
    "content_size",
    // The clipboard's text: emu's clipboard pipe on Android, simctl's pasteboard on iOS (#162).
    "clipboard_get",
    "clipboard_set",
    // Language, locale, an app's language, time zone and right-to-left (#164).
    "locale",
    // Photos and videos into the device's library (#163).
    "add_media",
    "hardware_keyboard",
    "memory_warning",
    "screen",
    // The OS's insets and cutout (#190): Android's window manager, iOS's measured rows.
    "safe_area",
    "screenshot",
    // Each device's last frame, small and kept on disk (#1351).
    "thumbnail",
    // The frame monitor (#665): Android from emu's console, iOS from the frame callback.
    "frames",
    "frame_stats",
    "stream_start",
    "stream_status",
    "stream_stop",
    "streams",
    "record_start",
    "record_stop",
    "record_status",
    "record_mark",
    "record_ring",
    "record_save",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_attach",
    "recording_export",
    "recording_delete",
    "contrast_check",
    "a11y_tree",
    "a11y_element",
    "tap",
    "swipe",
    "scroll",
    "pinch",
    "multi_touch",
    "drag_path",
    "drag_and_drop",
    "touch",
    "button",
    "type",
    "key",
    "open_url",
    "install",
    "uninstall",
    "launch",
    "terminate",
    "startup_time",
    "apps",
    // Over adb on Android (#414); crash reports from the device's DropBox (#158).
    "logs",
    "crash_reports",
    "processes",
    "kill",
    "exec",
    // Memory tools: the host's on iOS, adb's on Android (#415); `mem_history` stays iOS-only.
    "mem_leaks",
    "mem_heap",
    "mem_vmmap",
    // Over the emulator's console and adb on Android (#416).
    "connections",
    "traffic",
    "network_shape",
    "network_state",
    "network_clear",
    // HTTPS inspection (#182): the proxy on the host, the guest pointed at it over adb.
    "network_flows",
    "network_har",
    "network_replay",
    "network_mock",
    "network_mocks",
    "network_breakpoints",
    "network_paused",
    "network_release",
    "network_inspect",
    // The host's inspection CA (#1372): simee's state directory, no device.
    "inspect_ca",
    // Trusted CAs (#685): the device's stores over adb on Android, its trust store on iOS.
    "certs",
    "cert_install",
    "cert_remove",
    // Android: the guest's /proc and package manager over adb; emu's hardware definitions (#420).
    "settle",
    "profile",
    "device_types",
    "location",
    "location_route",
    "info",
    "rotate",
    "fold",
    "rotary",
    "stylus",
    "prefs_stores",
    "prefs_read",
    "prefs_write",
    "prefs_delete",
    "prefs_batch",
    "prefs_watch",
    // The UI reader's observe and watch (#2121): Android's UiAutomation server; iOS answers
    // `unsupported` until its reader (#2118) lands.
    "observe",
    "watch",
    // App databases (#185): the host's sqlite3 on iOS, the guest's through run-as on Android (`db.rs`).
    "db_list",
    "db_tables",
    "db_query",
    "db_exec",
    // App files: Android through run-as or root (`android_files.rs`).
    "containers",
    "ls",
    "read",
    "write",
    "rm",
    "du",
    "clear_container",
    // Needs no device: the host's camera sources.
    "camera_sources",
    // Camera links: Android through emu, iOS through the device-wide camera shim.
    "camera_link",
    "camera_unlink",
    "camera_links",
    // The 3D view's environment, kept per device (`environment.rs`, #1378).
    "environment",
    // The 3D view's case color, kept per device (`finish.rs`, #1471).
    "device_finish",
    // Android: an FCM message, a broadcast and the fingerprint sensor (`android_notify.rs`, #419).
    "push",
    "notify",
    "biometric",
    // Android: the guest's media stream, over adb, and emu's playback tap (#417).
    "audio_state",
    "audio_volume",
    "audio_mute",
    "audio_capture_start",
    "audio_capture_stop",
    // Device links: iOS watch pairs through CoreSimulator, headset-phone links on both (#535).
    "link",
    "unlink",
    "links",
    "link_status",
    // iOS: SwiftUI's trace or Instruments; Android: the Compose inspector or Compose's trace sections.
    "ui_updates",
];
/// Methods only Android devices have.
const ANDROID_ONLY: &[&str] = &[
    // ART method tracing of one app (#723).
    "method_trace",
    // The whole system sampled from the hypervisor (#186).
    "profile_vm",
    "console",
    "battery",
    "cellular",
    "port_reverse",
    "fault",
    "fault_state",
    "display_density",
    "phone_call",
    "sms",
    "sensor",
    "shake",
    "motion_trace",
    "memory",
    "xr",
    "vehicle",
    "touchpad",
    "select",
    "car_start",
    "car_stop",
    "mem_meminfo",
    "mem_alloc_sites",
    // Which updates need a person, and what is held back (#863).
    "tooling_policy",
    // Roll back what an apply switched (#862); an iOS runtime has no rollback copy (#867).
    "tooling_rollback",
];

/// The notice a deprecated method's replies carry (the `warning` field), for one release before it
/// goes. The CLI prints it on stderr.
pub fn deprecation(method: &str) -> Option<&'static str> {
    match method {
        "defaults_read" => Some("`defaults_read` is deprecated and will be removed in the next release: use `prefs_read`"),
        "defaults_write" => Some("`defaults_write` is deprecated and will be removed in the next release: use `prefs_write`"),
        _ => None,
    }
}

/// The platforms whose devices `method` works on.
pub fn platforms(method: &str) -> &'static [Platform] {
    if ALL_PLATFORMS.contains(&method) || crate::perf::is_method(method) || crate::scene::is_method(method) {
        &Platform::ALL
    } else if ANDROID_ONLY.contains(&method) {
        &[Platform::Android]
    } else {
        &[Platform::Ios]
    }
}

/// Resolves the `device` parameter to a platform and an exact id. With no Android devices around
/// (and no `platform` asking for one), the query goes to the iOS backend unchanged, which resolves
/// it exactly as it always has.
pub(crate) fn resolve(s: &mut Session, p: &Value) -> Result<(Platform, String), String> {
    let query = str_param(p, "device").unwrap_or("booted");
    let only = opt_platform(p)?;
    // An adb serial (`emulator-5730`) is the AVD running on that console port.
    if only != Some(Platform::Ios)
        && let Some(avd) = s.android.backend().avd_of_serial(query)
    {
        return Ok((Platform::Android, avd?));
    }
    // An AVD's name is its UDID: resolve it without listing every device on both platforms
    // (AVD names have no spaces, simulator names usually do; `platform` decides otherwise).
    if only != Some(Platform::Ios) && s.android.backend().has_avd(query) {
        return Ok((Platform::Android, query.to_owned()));
    }
    // A simulator's UDID that isn't an AVD's name: the iOS backend looks it up itself. Listing
    // both platforms here (every AVD's config, every simulator's state) cost ~70 ms per call on
    // a host with 48 AVDs and 100 simulators, more than the tap or screenshot it routed.
    if only != Some(Platform::Android) && sim_core::device::is_udid(query) {
        return Ok((Platform::Ios, query.to_owned()));
    }
    // `booted` loads only the running AVDs' configs, not all of them.
    let (android, any) = match only {
        Some(Platform::Ios) => (Vec::new(), false),
        _ => {
            let (devices, any) = s.android.backend().candidates(query);
            (devices.into_iter().map(|d| d.info).collect(), any)
        }
    };
    if !any && only != Some(Platform::Android) {
        return Ok((Platform::Ios, query.to_owned()));
    }
    // Only what `select` reads of each simulator (UDID, name, state); the iOS backend reads the
    // chosen one's full info itself.
    let mut all = if only == Some(Platform::Android) { Vec::new() } else { crate::ios::selection_infos(&mut s.ios)? };
    all.extend(android);
    match select(&all, query) {
        Selection::One(i) => Ok((all[i].platform, all[i].udid.clone())),
        Selection::None => Err(format!("no device matches `{query}`")),
        Selection::Ambiguous => Err(format!("`{query}` matches several devices; use a UDID or `platform`")),
    }
}

/// The UDID a `scene_set` that turns a device names: `device` resolved like any method's (a name
/// or `booted` becomes the UDID the window looks turns up by) and checked against the devices
/// that exist, so a made-up id is refused and never stored.
fn scene_device(s: &mut Session, p: &Value) -> Result<Option<String>, String> {
    if !crate::scene::turns_device(p) {
        return Ok(None);
    }
    let Some(query) = str_param(p, "device") else { return Ok(None) };
    let (platform, udid) = resolve(s, p)?;
    if platform == Platform::Ios {
        // `resolve` hands an iOS query back as written: `booted` and names are the iOS backend's to select.
        return pick_simulator(&crate::ios::selection_infos(&mut s.ios)?, query).map(Some);
    }
    let mut listing = json!({});
    if let Some(only) = p.get("platform") {
        listing["platform"] = only.clone();
    }
    let known = call(s, "devices", &listing)?;
    let found = known.as_array().into_iter().flatten().filter_map(|d| d["udid"].as_str()).any(|u| u.eq_ignore_ascii_case(&udid));
    if found { Ok(Some(udid)) } else { Err(format!("no device matches `{query}`")) }
}

/// The UDID of the simulator `query` (a UDID, a name or `booted`) selects among `infos`.
pub(crate) fn pick_simulator(infos: &[DeviceInfo], query: &str) -> Result<String, String> {
    match select(infos, query) {
        Selection::One(i) => Ok(infos[i].udid.clone()),
        Selection::None => Err(format!("no device matches `{query}`")),
        Selection::Ambiguous => Err(format!("`{query}` matches several devices; use a UDID or `platform`")),
    }
}

/// Fails with the "no device matches" error when `query` was routed to iOS only by its UDID shape
/// and no such simulator exists. [`resolve`] doesn't look the simulator up (that listing costs more
/// than the call it routes), so a platform error that would be about a mistyped UDID checks first.
pub(crate) fn ios_device_exists(s: &mut Session, platform: Platform, query: &str) -> Result<(), String> {
    if platform != Platform::Ios || !sim_core::device::is_udid(query) {
        return Ok(());
    }
    let found = crate::ios::selection_infos(&mut s.ios)?.iter().any(|d| d.udid.eq_ignore_ascii_case(query));
    if found { Ok(()) } else { Err(format!("no device matches `{query}`")) }
}

/// A listing from the iOS backend (empty where there is none).
fn ios_list<T: serde::de::DeserializeOwned>(s: &mut Session, method: &str) -> Result<Vec<T>, String> {
    serde_json::from_value(crate::ios::call(&mut s.ios, method, &json!({}))?).map_err(|e| e.to_string())
}

/// Dispatches one method. `boot`, `boot_many`, `create` and `clone` go through admission first.
/// For a caller that watches (MCP), the long methods report their steps and stop at their next
/// safe point when canceled (#297).
pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let p = if p.is_null() { &Value::Object(Default::default()) } else { p };
    let (p, passive) = take_passive(p);
    let p = p.as_ref();
    let _load = crate::transcode::host_load(method);
    let set = device_set(s, p);
    let searched = set.clone().ok().flatten();
    // A call that needs its device running is aboard while it runs, so a park in this process
    // never freezes it midway (and it waits for a park that is running, then unparks).
    let _aboard = sim_core::park::before(method).reaches().then(|| {
        let query = str_param(p, "device").unwrap_or("booted");
        crate::park::BOARD.board_call(method, query, set.clone().ok().flatten())
    });
    s.ios.use_set(set);
    // Checked before anything is made; `create` checks its own (its AVD is written tagged).
    let created_by = if matches!(method, "clone" | "import") { crate::storage::created_by_param(p)? } else { None };
    let prior = ensure_unparked(s, method, p, passive)?;
    let result = routed(s, method, p).map_err(|e| explain_no_match(&e, p, searched.as_deref()));
    let result = match (result, created_by) {
        (Ok(made), Some(tag)) => tag_made(s, method, made, tag),
        (result, _) => result,
    };
    if let Ok(made) = &result {
        remember_home(s, method, p, made);
    }
    match prior {
        Prior::Untouched => result,
        Prior::Parked => result.map(|r| with_flag(r, "parked", false)),
        Prior::Unparked { .. } => result.map(|r| with_flag(r, "unparked", true)),
    }
}

/// `error`, when it is a plain `no device matches`, with the platforms and iOS device set the call
/// searched, and the server's own set when that is another one (#1791).
fn explain_no_match(error: &str, p: &Value, ios_set: Option<&str>) -> String {
    let server_set = crate::default_device_set().ok().flatten();
    let platform = opt_platform(p).ok().flatten();
    sim_core::device::explain_no_match(error, &sim_core::device::Searched { platform, ios_set, server_set: server_set.as_deref() })
}

/// Tags the device `clone` or `import` made (`import`'s is its result's `device`) with who made
/// it, as `create {created_by}` does (#1495): an AVD's `config.ini` key, a simulator's
/// `storage_mark` tag. A tag that can't be written deletes the device again, so a lane's device
/// is never left untagged. The result carries `created_by`.
fn tag_made(s: &mut Session, method: &str, mut result: Value, tag: &str) -> Result<Value, String> {
    let made = if method == "import" { &mut result["device"] } else { &mut result };
    let Some(udid) = made["udid"].as_str().map(str::to_owned) else { return Ok(result) };
    let platform = made["platform"].clone();
    let tagged = match platform.as_str() {
        Some("android") => s.android.backend().tag_created(&udid, tag),
        _ => crate::storage::tag_created(s, &udid, tag),
    };
    if let Err(e) = tagged {
        let undone = match dispatch(s, "delete", &json!({"device": udid, "platform": platform})) {
            Ok(_) => "it was deleted again".to_owned(),
            Err(d) => format!("deleting it again failed too ({d})"),
        };
        return Err(format!("made {udid} but tagging it `created_by: {tag}` failed: {e}; {undone}"));
    }
    made["created_by"] = json!(tag);
    Ok(result)
}

/// After a device was made (`create`, `clone`, `import`), records where it lives in the tooling
/// registry (`tooling::registry`): its AVD home, or its iOS device set when the call named one. Best
/// effort: an unwritable state directory only means the inventory doesn't know the home.
fn remember_home(s: &mut Session, method: &str, p: &Value, made: &Value) {
    use crate::tooling::registry::{Kind, remember};
    if !matches!(method, "create" | "clone" | "import") {
        return;
    }
    #[cfg(test)]
    let state = s.fake_state_dir.clone();
    #[cfg(not(test))]
    let state = crate::state_dir();
    let Some(state) = state else { return };
    match made.get("platform").and_then(Value::as_str) {
        Some("android") => {
            note_unrecorded(remember(&state, Kind::AvdHome, &s.android.backend().env.avd_home));
        }
        Some("ios") => {
            if let Ok(Some(set)) = device_set(s, p) {
                note_unrecorded(remember(&state, Kind::DeviceSet, std::path::Path::new(&set)));
            }
        }
        _ => {}
    }
}

/// Says on stderr that a home could not be recorded, so the inventory's missing home has a cause.
fn note_unrecorded(r: std::io::Result<()>) {
    if let Some(m) = unrecorded_message(&r) {
        eprintln!("{m}");
    }
}

fn unrecorded_message(r: &std::io::Result<()>) -> Option<String> {
    r.as_ref().err().map(|e| format!("simee: could not record the device's home in the tooling registry: {e}"))
}

/// `p` without [`crate::PASSIVE`], and whether it asked for a passive call (one that never unparks
/// a device). Borrowed as it is when it doesn't name it, the usual case.
fn take_passive(p: &Value) -> (std::borrow::Cow<'_, Value>, bool) {
    match p.get(crate::PASSIVE) {
        None => (std::borrow::Cow::Borrowed(p), false),
        Some(v) => {
            let passive = v.as_bool().unwrap_or(false);
            let mut rest = p.clone();
            if let Some(o) = rest.as_object_mut() {
                o.remove(crate::PASSIVE);
            }
            (std::borrow::Cow::Owned(rest), passive)
        }
    }
}

/// A result with `key: true` in it; with `null_too`, `{key: true}` for one with nothing to report.
/// A list (`apps`, `processes`) stays as it is.
fn with_flag(result: Value, key: &str, null_too: bool) -> Value {
    match result {
        Value::Null if null_too => json!({key: true}),
        Value::Object(mut o) => {
            o.insert(key.into(), Value::Bool(true));
            Value::Object(o)
        }
        other => other,
    }
}

/// What a parked iOS device needs before `method` (#653, `sim_core::park::before`): continued
/// first for a method that reaches it, left parked for a read the host answers, and a `passive`
/// call that needs it refused. Costs one directory read when no device is parked.
fn ensure_unparked(s: &mut Session, method: &str, p: &Value, passive: bool) -> Result<Prior, String> {
    if sim_core::park::before(method) == sim_core::park::Before::Nothing || !crate::park::any_parked() {
        return Ok(Prior::Untouched);
    }
    match resolve(s, p) {
        Ok((Platform::Ios, query)) => crate::ios::ensure_unparked(&mut s.ios, &query, method, passive),
        _ => Ok(Prior::Untouched),
    }
}

/// [`call`] past the unpark: admission for the lifecycle calls, steps for a watching caller.
fn routed(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "boot" | "boot_many" | "create" | "clone" => admitted(s, method, p),
        "admission_check" => {
            let (platform, form_factor, count) = check_params(p)?;
            let items = vec![Item { platform, form_factor: Some(form_factor) }; count];
            // Nothing says how many boot at once: all of them, the worst case.
            serde_json::to_value(judge_now(s, &items, count)).map_err(|e| e.to_string())
        }
        m if STEPPED.contains(&m) && has_call_hooks() => stepped(s, m, p),
        _ => dispatch(s, method, p),
    }
}

/// The iOS device set the call uses: its `set`, else the environment's, else the default set
/// (#409). An unusable one fails only the methods that connect to the simulator service.
fn device_set(s: &Session, p: &Value) -> Result<Option<String>, String> {
    #[cfg(test)]
    if let Some(env) = &s.fake_env_set {
        return crate::params::device_set_with(p, env.as_deref());
    }
    let _ = s;
    crate::params::device_set(p)
}

/// The iOS device set the environment names (`SIMEE_IOS_DEVICE_SET`, else the default set): the
/// one a call naming no set uses, and the one a camera's `device:` source is found in.
pub(crate) fn environment_set(s: &Session) -> Result<Option<String>, String> {
    device_set(s, &Value::Null)
}

/// How a lifecycle call heeds the admission verdict (#275).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Report it with the result (the default: never blocks).
    Ignore,
    /// Fail fast, doing nothing, unless the verdict is admit.
    Refuse,
    /// Wait until the host admits the devices (`boot`, `boot_many`).
    Wait,
}

fn admission_mode(method: &str, p: &Value) -> Result<Mode, String> {
    match p.get("admission") {
        None | Some(Value::Null) => Ok(Mode::Ignore),
        Some(Value::String(m)) => match m.as_str() {
            "ignore" => Ok(Mode::Ignore),
            "refuse" => Ok(Mode::Refuse),
            "wait" if matches!(method, "boot" | "boot_many") => Ok(Mode::Wait),
            "wait" => Err(format!("`{method}` takes admission ignore or refuse; wait paces boots (`boot`, `boot_many`)")),
            other => Err(format!("unknown admission `{other}` (ignore, refuse or wait)")),
        },
        Some(other) => Err(format!("admission must be ignore, refuse or wait, not {other}")),
    }
}

/// `admission_check`'s platform, form factor (default phone) and count (default 1).
pub(crate) fn check_params(p: &Value) -> Result<(Platform, FormFactor, usize), String> {
    let platform = opt_platform(p)?.ok_or("give `platform`: ios or android")?;
    let form_factor = opt_form_factor(p)?.unwrap_or(FormFactor::Phone);
    Kind::new(platform, form_factor).map_err(|e| e.to_string())?;
    let count = match p.get("count") {
        None | Some(Value::Null) => 1,
        Some(v) => v.as_u64().filter(|n| (1..=1000).contains(n)).ok_or("count must be a whole number from 1 to 1000")? as usize,
    };
    Ok((platform, form_factor, count))
}

/// How long `admission: "wait"` waits (`admission_timeout_s`, default 600 s).
fn wait_options(p: &Value) -> Result<Wait, String> {
    let timeout = match p.get("admission_timeout_s") {
        None | Some(Value::Null) => Wait::DEFAULT_TIMEOUT,
        Some(v) => Duration::from_secs(v.as_u64().ok_or("admission_timeout_s must be a whole number of seconds")?),
    };
    Ok(Wait { timeout, poll: Wait::POLL })
}

/// The refusal `admission: "refuse"` fails with: the verdict and every reason.
fn gate(mode: Mode, a: &Admission) -> Result<(), String> {
    if mode == Mode::Refuse && a.verdict != Verdict::Admit {
        return Err(format!(
            "admission {}: {} (nothing was done; admission \"ignore\" goes ahead anyway)",
            verdict_name(a.verdict),
            a.reasons.join("; ")
        ));
    }
    Ok(())
}

/// The admission verdict on starting `items` on this host now, the farm's ceiling included
/// (#207). Each call first lets the estimate learn from the idle devices running.
/// At most `concurrency` of them boot at once.
fn judge_now(s: &mut Session, items: &[Item], concurrency: usize) -> Admission {
    observe(s);
    let mut a = host_admission(s, items, concurrency);
    crate::farm::cap(s, &mut a);
    a
}

/// Lets the estimate learn from the idle devices running (not on a test's fake host).
pub(crate) fn observe(s: &mut Session) {
    #[cfg(test)]
    if s.fake_host.is_some() {
        return;
    }
    observe_running(s);
}

/// The host's verdict on starting `items` now, by the estimate as it stands (no ceiling).
pub(crate) fn host_admission(s: &Session, items: &[Item], concurrency: usize) -> Admission {
    #[cfg(test)]
    if let Some(h) = &s.fake_host {
        return admit(h, items, concurrency, sim_host::admission::seed, &Limits::default());
    }
    let _ = s;
    let mut host = HostState::from_report(&sim_host::global().report(sim_host::Thresholds::default()));
    // What this process's rings may still grow to (#1049): what they hold is in the host's figures already.
    host.reserve(crate::record::ring_usage().reserved());
    let est = sim_host::admission::estimator().lock().unwrap_or_else(|e| e.into_inner()).clone();
    admit(&host, items, concurrency, |p, f| est.cost(p, f), &Limits::default())
}

/// Feeds the running devices' CPU and footprint (labeled with their platform and form factor
/// as `devices_usage` does) to the process's estimate, without waiting for a rate.
fn observe_running(s: &mut Session) {
    let report = sim_host::global().usage_now();
    if !report.devices.iter().any(|d| d.cpu_pct.m1.is_some()) {
        return;
    }
    let ios: Vec<DeviceInfo> = if report.devices.iter().any(|d| d.kind == Some(sim_host::usage::Kind::Simulator)) {
        crate::ios::call(&mut s.ios, "devices", &json!({"booted": true}))
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let android = s.android.backend();
    let Ok(rows) = crate::usage::rows(
        &report,
        &ios,
        |avd| android.running_info(avd),
        |avd| android.guest_ram_resident(avd),
        sim_core::memory::double_counts_guest_ram(std::env::consts::OS),
        &crate::usage::host_ios_memory(&report),
    ) else {
        return;
    };
    let mut est = sim_host::admission::estimator().lock().unwrap_or_else(|e| e.into_inner());
    for row in rows["devices"].as_array().into_iter().flatten() {
        let platform = row["platform"].as_str().and_then(Platform::parse);
        let form_factor = row["form_factor"].as_str().and_then(FormFactor::parse);
        if let (Some(platform), Some(form_factor)) = (platform, form_factor) {
            est.observe(platform, form_factor, row["cpu_pct"]["1m"].as_f64(), row["footprint_bytes"].as_u64().unwrap_or(0));
        }
    }
}

/// A device a lifecycle call names: its exact id, platform, form factor and whether it runs.
#[derive(Clone)]
struct Target {
    udid: String,
    item: Item,
    running: bool,
}

fn target(s: &mut Session, query: &str, platform: Option<&Value>) -> Result<Target, String> {
    let info = dispatch(s, "info", &json!({"device": query, "platform": platform}))?;
    let d: DeviceInfo = serde_json::from_value(info["device"].clone()).map_err(|e| e.to_string())?;
    let running = matches!(d.state, DeviceState::Booted | DeviceState::Booting);
    Ok(Target { udid: d.udid, item: Item { platform: d.platform, form_factor: d.form_factor }, running })
}

/// `result` with `admission` (and `pacing`) in it; a `null` result becomes an object of them.
fn with_admission(result: Value, a: &Admission, pacing: Option<Value>) -> Value {
    let mut r = match result {
        Value::Null => json!({}),
        Value::Object(_) => result,
        other => return other,
    };
    r["admission"] = serde_json::to_value(a).unwrap_or_default();
    if let Some(p) = pacing {
        r["pacing"] = p;
    }
    r
}

fn pacing_json<R>(p: &Paced<R>) -> Value {
    json!({"waited_s": p.waited_s, "timed_out": p.timed_out, "canceled": p.canceled, "steps": p.steps})
}

/// What a waiting call says while it waits: a line on stderr (stdout is `simee mcp`'s protocol)
/// and the caller's progress hook.
fn progress(method: &str, step: &Step) {
    if step.started == 0 {
        let line =
            format!("{method}: {} waiting at {} s, admission {}: {}", step.waiting, step.at_s, verdict_name(step.verdict), step.reason);
        eprintln!("simee: {line}");
        call_progress(&line);
    }
}

/// `boot`, `create` and `clone` with their admission: judged before the call (a device already
/// running costs nothing), refused or waited on as `admission` says, and returned with the result.
/// A device that doesn't resolve goes straight to the method, which says why. A watched call
/// reports its start and end as steps; a canceled `boot` shuts down the device it was booting,
/// and a `create` or `clone` canceled while it ran deletes the device it made.
fn admitted(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    if method == "boot" && opt_bool(p, "companions")?.unwrap_or(false) {
        return boot_with_companions(s, p);
    }
    if method == "create"
        && let Some(companion) = str_param(p, "companion")
    {
        return create_with_companion(s, p, companion);
    }
    let mode = admission_mode(method, p)?;
    if method == "boot_many" {
        return boot_many_cloned(s, p, mode);
    }
    // The device this `boot` starts (it isn't running), with its platform.
    let mut booting = None;
    let items = match method {
        "create" => {
            let platform = opt_platform(p)?.unwrap_or(Platform::Ios);
            let form_factor = opt_form_factor(p)?;
            if let Some(f) = form_factor {
                Kind::new(platform, f).map_err(|e| e.to_string())?;
            }
            vec![Item { platform, form_factor }]
        }
        _ => match target(s, str_param(p, "device").unwrap_or("booted"), p.get("platform")) {
            Ok(t) if method == "boot" && t.running => Vec::new(),
            Ok(t) => {
                if method == "boot" {
                    booting = Some((t.udid.clone(), t.item.platform));
                }
                vec![t.item]
            }
            Err(_) => return dispatch(s, method, p),
        },
    };
    let (doing, did) = phase_words(method);
    let subject = subject(method, p);
    call_step(doing, 0, 1, format!("{doing} {subject}"));
    let mut a = judge_now(s, &items, 1);
    gate(mode, &a)?;
    let mut pacing = None;
    // A waiting boot takes its turn in the host's queue (#207), held until it has booted.
    let mut ticket = None;
    if mode == Mode::Wait && !items.is_empty() {
        let wait = wait_options(p)?;
        let devices = booting.iter().map(|(udid, _)| udid.clone()).collect();
        ticket = crate::farm::join(s, method, &items, devices);
        let paced = pace(
            &items,
            |_| true,
            &SystemClock::start(),
            wait,
            call_canceled,
            |rest| crate::farm::queued(judge_now(s, rest, 1), ticket.as_ref()),
            |_| (),
            |step| progress(method, step),
        );
        if paced.timed_out || paced.canceled {
            let last = paced.last.as_ref().unwrap_or(&a);
            let what = if paced.canceled { "canceled after waiting" } else { "the host didn't admit the boot within" };
            return Err(format!(
                "admission: {what} {} s ({}: {}); nothing was booted",
                paced.waited_s,
                verdict_name(last.verdict),
                last.reasons.join("; ")
            ));
        }
        pacing = Some(pacing_json(&paced));
        a = paced.last.unwrap_or(a);
    }
    if call_canceled() {
        return Err(format!("`{method}` was canceled before {doing} {subject}; nothing was done"));
    }
    if let Some(t) = ticket.as_mut() {
        let _ = t.booting();
    }
    let booted = booting.clone();
    let result = match booting {
        Some((udid, platform)) if has_call_hooks() => boot_watched(s, p, udid, platform)?,
        _ => dispatch(s, method, p)?,
    };
    if let Some((udid, platform)) = booted {
        crate::storage::note_booted(s, platform, &[udid]);
    }
    if matches!(method, "create" | "clone") && call_canceled() {
        return Err(undo_made(s, method, &result));
    }
    call_step(did, 1, 1, format!("{did} {subject}"));
    // A new device's form factor, where the call didn't name it, is known now.
    if method == "create" {
        let made = result["form_factor"].as_str().and_then(FormFactor::parse);
        if made.is_some() && items.first().is_some_and(|i| i.form_factor != made) {
            a = judge_now(s, &[Item { platform: items[0].platform, form_factor: made }], 1);
        }
    }
    Ok(with_admission(result, &a, pacing))
}

/// `boot_many` with its admission, after making `clone_from`'s clones when it names a golden
/// (#1100): those clones become its `devices`, the result lists them as `cloned`, and a boot that
/// fails as a whole deletes them again.
fn boot_many_cloned(s: &mut Session, p: &Value, mode: Mode) -> Result<Value, String> {
    let given = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
    if given("count") && !given("clone_from") {
        return Err("`count` goes with `clone_from` (an iOS golden): give both, or only `devices`".into());
    }
    if given("clone_from") && opt_platform(p)? == Some(Platform::Android) {
        return Err("`clone_from` names an iOS golden; Android's farm clones are `clone` of a golden AVD".into());
    }
    let Some(cloned) = crate::ios::clones_for_boot(&mut s.ios, p)? else {
        let result = boot_many_admitted(s, p, mode)?;
        note_boot_many(s, p, &result);
        return Ok(result);
    };
    let mut q = p.clone();
    if let Some(o) = q.as_object_mut() {
        o.remove("clone_from");
        o.remove("count");
        o.insert("platform".into(), json!("ios"));
        o.insert("devices".into(), cloned.iter().map(|c| c["device"].clone()).collect());
    }
    match boot_many_admitted(s, &q, mode) {
        Ok(mut result) => {
            note_boot_many(s, &q, &result);
            result["cloned"] = Value::Array(cloned);
            Ok(result)
        }
        Err(e) => Err(format!("{e}; {}", crate::ios::discard_clones(&mut s.ios, &cloned))),
    }
}

/// Records each device a `boot_many` booted (or found running) as used now, for `storage`'s last
/// use (#1495). One call boots one platform's devices, so the first entry's says which.
fn note_boot_many(s: &mut Session, p: &Value, result: &Value) {
    let booted: Vec<String> = result["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d.get("error").is_none())
        .filter_map(|d| d["device"].as_str().map(str::to_owned))
        .collect();
    let Some(first) = booted.first() else { return };
    if let Ok((platform, _)) = resolve(s, &json!({"device": first, "platform": p.get("platform")})) {
        crate::storage::note_booted(s, platform, &booted);
    }
}

/// `create {companion, kind?}`: the device, created as `create` makes it, then linked to
/// `companion` (docs/design/device-links.md, "A companion on `create` and `boot`"). The companion
/// is resolved before anything is created; a link that fails deletes the new device again, as a
/// canceled `create` does, and the error says so. The result is the device with its `link`.
fn create_with_companion(s: &mut Session, p: &Value, companion: &str) -> Result<Value, String> {
    let other = crate::links::companion(s, companion, p)?;
    let mut plain = p.clone();
    if let Some(o) = plain.as_object_mut() {
        o.remove("companion");
        o.remove("kind");
    }
    let mut made = admitted(s, "create", &plain)?;
    let Some(udid) = made["udid"].as_str().map(str::to_owned) else {
        return Err("`create` returned no device to link".into());
    };
    let platform = made["platform"].as_str().and_then(Platform::parse).or(opt_platform(p)?).unwrap_or(Platform::Ios);
    match crate::links::link_new(s, &(platform, udid.clone()), &other, p) {
        Ok(link) => {
            made["link"] = link;
            Ok(made)
        }
        Err(e) => {
            let undone = match dispatch(s, "delete", &json!({"device": udid, "platform": platform.as_str()})) {
                Ok(_) => "it was deleted again".to_owned(),
                Err(d) => format!("deleting it again failed too ({d})"),
            };
            Err(format!("created {udid} but linking it to `{companion}` failed: {e}; {undone}"))
        }
    }
}

/// `boot {companions: true}`: the device and the devices it is linked to (kept links and iOS
/// pairs), phone first, each through `boot` with its admission as the caller asked for it (refuse
/// and wait judge each device, a canceled boot shuts its device down) and reported with its own
/// `admission`. A companion that fails to boot or is refused is reported in `companions`, not an error.
///
/// The devices that boot before the main one (its phone) are judged with it first under `refuse`,
/// so a refusal starts none of them. If the main device still fails (a wait that times out, a
/// cancel, a boot error), the companions this call started are shut down and the error says so.
fn boot_with_companions(s: &mut Session, p: &Value) -> Result<Value, String> {
    let main = resolve(s, p)?;
    let (before, after) = crate::links::companions_of(s, &main)?;
    let mode = admission_mode("boot", p)?;
    boot_set(&mut LiveSet { s, p: p.clone(), ticket: None }, p, mode, &main, &before, &after)
}

/// What [`boot_set`] asks of the host: tests answer it without booting anything.
trait SetHost {
    /// Whether the device is booted or booting.
    fn running(&mut self, platform: Platform, id: &str) -> bool;
    /// The group `ids` (`name` is its main device's) admitted as one unit, as `mode` asks
    /// (docs/design/device-links.md, "Farm admission"): `refuse` judges the devices of it that
    /// aren't running together, once, and fails unless the host admits them all; `wait` waits until
    /// it admits them all, holding one place in the farm's queue until they have booted, and fails
    /// (nothing booted) when it doesn't in time or the call is canceled; `ignore` judges nothing
    /// (`None`). `Some` is the `admission` (and `pacing`) the result reports.
    fn admit(&mut self, mode: Mode, name: &str, ids: &[(Platform, String)]) -> Result<Option<Value>, String>;
    /// `boot` with `q`, through its own admission.
    fn boot(&mut self, q: &Value) -> Result<Value, String>;
    /// Shut a device down again.
    fn shut_down(&mut self, c: &crate::links::Companion) -> Result<(), String>;
}

struct LiveSet<'a> {
    s: &'a mut Session,
    /// The call's parameters (`admission_timeout_s`).
    p: Value,
    /// The group's place in the farm's queue while it waits and boots.
    ticket: Option<sim_host::farm::Ticket>,
}

impl SetHost for LiveSet<'_> {
    fn running(&mut self, platform: Platform, id: &str) -> bool {
        target(self.s, id, Some(&json!(platform.as_str()))).is_ok_and(|t| t.running)
    }

    fn admit(&mut self, mode: Mode, name: &str, ids: &[(Platform, String)]) -> Result<Option<Value>, String> {
        if mode == Mode::Ignore {
            return Ok(None);
        }
        let (mut items, mut starting) = (Vec::new(), Vec::new());
        for (platform, id) in ids {
            if let Ok(t) = target(self.s, id, Some(&json!(platform.as_str())))
                && !t.running
            {
                items.push(t.item);
                starting.push(t.udid);
            }
        }
        // The group's size as its concurrency: the cost judged is its members' sum.
        let n = items.len();
        let a = judge_now(self.s, &items, n.max(1));
        gate(mode, &a)?;
        if mode == Mode::Refuse || n == 0 {
            return Ok(Some(json!({"admission": a})));
        }
        let wait = wait_options(&self.p)?;
        self.ticket = crate::farm::join(self.s, "boot", &items, starting.clone());
        let (s, ticket) = (&mut *self.s, &self.ticket);
        // All of it or none: an admission short of the whole group starts nothing.
        let paced = pace(
            &starting,
            |_| true,
            &SystemClock::start(),
            wait,
            call_canceled,
            |_| {
                let mut a = crate::farm::queued(judge_now(s, &items, n), ticket.as_ref());
                if a.predicted.admissible < n {
                    a.predicted.admissible = 0;
                }
                a
            },
            |_| (),
            |step| progress("boot", step),
        );
        if paced.timed_out || paced.canceled {
            let last = paced.last.as_ref().unwrap_or(&a);
            let what = if paced.canceled {
                "canceled after waiting".to_owned()
            } else {
                format!("the host didn't admit {name} and the devices linked to it within")
            };
            return Err(format!(
                "admission: {what} {} s ({}: {}); nothing was booted",
                paced.waited_s,
                verdict_name(last.verdict),
                last.reasons.join("; ")
            ));
        }
        if let Some(t) = self.ticket.as_mut() {
            let _ = t.booting();
        }
        let pacing = pacing_json(&paced);
        Ok(Some(json!({"admission": paced.last.unwrap_or(a), "pacing": pacing})))
    }

    fn boot(&mut self, q: &Value) -> Result<Value, String> {
        admitted(self.s, "boot", q)
    }

    fn shut_down(&mut self, c: &crate::links::Companion) -> Result<(), String> {
        dispatch(self.s, "shutdown", &json!({"device": c.id, "platform": c.platform.as_str()})).map(|_| ())
    }
}

/// [`boot_with_companions`] over `host`.
fn boot_set(
    host: &mut dyn SetHost,
    p: &Value,
    mode: Mode,
    main: &(Platform, String),
    before: &[crate::links::Companion],
    after: &[crate::links::Companion],
) -> Result<Value, String> {
    // The whole group, in boot order, admitted as one unit before anything starts.
    let ids: Vec<(Platform, String)> = before
        .iter()
        .map(|c| (c.platform, c.id.clone()))
        .chain(std::iter::once(main.clone()))
        .chain(after.iter().map(|c| (c.platform, c.id.clone())))
        .collect();
    let group = host.admit(mode, &main.1, &ids)?;
    let mut own = p.clone();
    if let Some(fields) = own.as_object_mut() {
        fields.remove("companions");
    }
    // A companion boots with the caller's timeout and admission, not the main device's own settings.
    let mut theirs = json!({});
    for key in ["timeout_s", "admission", "admission_timeout_s"] {
        if let Some(v) = p.get(key) {
            theirs[key] = v.clone();
        }
    }
    // Admitted as a group: each member boots without being judged again.
    if group.is_some() {
        for q in [&mut own, &mut theirs] {
            q["admission"] = json!("ignore");
            if let Some(fields) = q.as_object_mut() {
                fields.remove("admission_timeout_s");
            }
        }
    }
    let host = std::cell::RefCell::new(host);
    // The companions this call started (not those already running), which a failed main device undoes.
    let started = std::cell::RefCell::new(Vec::<crate::links::Companion>::new());
    let mut result = crate::links::boot_around(
        before,
        after,
        |c| {
            let mut q = theirs.clone();
            q["device"] = json!(c.id);
            q["platform"] = json!(c.platform.as_str());
            let was_running = host.borrow_mut().running(c.platform, &c.id);
            let done = host.borrow_mut().boot(&q)?;
            if !was_running {
                started.borrow_mut().push(c.clone());
            }
            Ok(done)
        },
        || {
            // The borrow ends with this statement: undoing needs the host again.
            let result = host.borrow_mut().boot(&own);
            result.map_err(|e| {
                let started = started.take();
                if started.is_empty() {
                    return e;
                }
                let mut host = host.borrow_mut();
                undo_companions(&started, &e, |c| host.shut_down(c))
            })
        },
    )?;
    // The group's admission is the call's; its members carry none of their own.
    if let Some(group) = group {
        for key in ["admission", "pacing"] {
            if let Some(v) = group.get(key) {
                result[key] = v.clone();
            }
        }
        for c in result["companions"].as_array_mut().into_iter().flatten() {
            if let Some(fields) = c.as_object_mut() {
                fields.remove("admission");
            }
        }
    }
    Ok(result)
}

/// The error of a `boot {companions}` whose main device failed with `error` after `started` booted:
/// they are shut down, and the message says which, instead of that nothing was booted.
fn undo_companions(
    started: &[crate::links::Companion],
    error: &str,
    mut shut_down: impl FnMut(&crate::links::Companion) -> Result<(), String>,
) -> String {
    let error = error.replace("; nothing was booted", "").replace("nothing was done; ", "").replace("; nothing was done", "");
    let mut down = Vec::new();
    let mut left = Vec::new();
    for c in started {
        match shut_down(c) {
            Ok(()) => down.push(format!("`{}` ({})", c.name, c.id)),
            Err(e) => left.push(format!("`{}` ({}): {e}", c.name, c.id)),
        }
    }
    let mut text = format!("{error}; its companions were booted first");
    if !down.is_empty() {
        text.push_str(&format!(", and {} shut down again", down.join(", ")));
    }
    if !left.is_empty() {
        text.push_str(&format!(", and are still running, as they couldn't be shut down: {}", left.join("; ")));
    }
    text
}

/// `boot_many` with its admission. `wait` boots the devices in chunks as the host admits them,
/// each chunk as `boot_many` boots its devices, and reports the ones it never started. Every call
/// boots through its backend's window ([`boot_window`]); a watched one hears each device done.
fn boot_many_admitted(s: &mut Session, p: &Value, mode: Mode) -> Result<Value, String> {
    let queries = crate::params::strings(p, "devices");
    let targets: Result<Vec<Target>, String> = queries.iter().map(|q| target(s, q, p.get("platform"))).collect();
    // Unknown devices, none, or several platforms: the method says why.
    let targets = match targets {
        Ok(t) if !t.is_empty() && t.iter().all(|x| x.item.platform == t[0].item.platform) => t,
        _ => return dispatch(s, "boot_many", p),
    };
    // Linked devices listed together are one unit (#427): kept side by side, phones first, and
    // admitted and paced as one, so a wait never starts a phone and leaves its watch waiting.
    let units: Vec<Vec<Target>> = if targets.len() > 1 {
        let ids: Vec<(Platform, String)> = targets.iter().map(|t| (t.item.platform, t.udid.clone())).collect();
        let links = crate::links::device_links_of(s, None);
        sim_core::link::boot_units(&ids, &links).into_iter().map(|u| u.into_iter().map(|i| targets[i].clone()).collect()).collect()
    } else {
        targets.into_iter().map(|t| vec![t]).collect()
    };
    let targets: Vec<Target> = units.iter().flatten().cloned().collect();
    if targets[0].item.platform == Platform::Android {
        // Saved `device:` links' feeds are served first, as `boot`'s are.
        let udids: Vec<String> = targets.iter().map(|t| t.udid.clone()).collect();
        crate::camera::before_boot_many(s, &udids);
    }
    let new = |ts: &[Target]| -> Vec<Item> { ts.iter().filter(|t| !t.running).map(|t| t.item).collect() };
    let concurrency = crate::params::concurrency(p)?;
    let tally = std::cell::RefCell::new(Tally { done: 0, failed: 0, total: targets.len() as u64 });
    tally.borrow().step("booting", format!("0 of {} devices booted", targets.len()));
    let a = judge_now(s, &new(&targets), concurrency);
    gate(mode, &a)?;
    let fleet = Fleet::of(s);
    if mode != Mode::Wait {
        let result = boot_window(&fleet, p, &targets, concurrency, &mut tally.borrow_mut())?;
        return Ok(with_admission(result, &a, None));
    }
    let wait = wait_options(p)?;
    let clock = SystemClock::start();
    // The devices not running take their turn in the host's queue (#207), held until the last
    // chunk has booted; `concurrency` of them still boot at once within the turn.
    let starting: Vec<String> = targets.iter().filter(|t| !t.running).map(|t| t.udid.clone()).collect();
    let ticket =
        std::cell::RefCell::new(if starting.is_empty() { None } else { crate::farm::join(s, "boot_many", &new(&targets), starting) });
    let session = std::cell::RefCell::new(s);
    let chunks = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let starts = |u: &[Target]| u.iter().filter(|t| !t.running).count();
    let paced = pace(
        &units,
        |u| starts(u) > 0,
        &clock,
        wait,
        call_canceled,
        |rest| {
            let devices: Vec<Target> = rest.iter().flatten().cloned().collect();
            let mut a = crate::farm::queued(judge_now(&mut session.borrow_mut(), &new(&devices), concurrency), ticket.borrow().as_ref());
            // Whole units only: what the host admits, in units that fit in it.
            let each: Vec<usize> = rest.iter().map(|u| starts(u)).collect();
            a.predicted.admissible = sim_core::link::whole_units(&each, a.predicted.admissible);
            a
        },
        |chunk| {
            if let Some(t) = ticket.borrow_mut().as_mut() {
                let _ = t.booting();
            }
            let devices: Vec<Target> = chunk.iter().flatten().cloned().collect();
            chunks.borrow_mut().push(devices.iter().map(|t| t.udid.clone()).collect());
            boot_window(&fleet, p, &devices, concurrency, &mut tally.borrow_mut())
        },
        |step| progress("boot_many", step),
    );
    let (mut devices, mut failed, unsettled) = merge_chunks(&paced.results, &chunks.borrow())?;
    let last = paced.last.as_ref().unwrap_or(&a);
    for unit in &units[units.len() - paced.not_started..] {
        let why = last.reasons.first().map_or("", String::as_str);
        let it = if unit.len() > 1 { "it and the devices linked to it" } else { "it" };
        let error = if paced.canceled {
            format!(
                "not started: canceled while waiting for the host to admit {it}, after {} s ({}: {why})",
                paced.waited_s,
                verdict_name(last.verdict)
            )
        } else {
            format!(
                "not started: the host didn't admit {it} within {} s of waiting ({}: {why})",
                paced.waited_s,
                verdict_name(last.verdict)
            )
        };
        for t in unit {
            devices.push(json!({"device": t.udid, "error": error}));
            failed += 1;
        }
    }
    let all_s = (clock.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let mut result = json!({"concurrency": concurrency, "all_s": all_s, "failed": failed, "unsettled": unsettled, "devices": devices});
    if paced.canceled || paced.results.iter().any(|r| r.as_ref().is_ok_and(|r| r["canceled"] == true)) {
        result["canceled"] = true.into();
    }
    Ok(with_admission(result, &a, Some(pacing_json(&paced))))
}

/// The devices, failed and unsettled counts of the chunks `boot_many` booted one after another
/// (`ids` are each chunk's devices). A chunk that fails as a whole (no ports left, a plan error)
/// fails its own devices and the chunks before it stay in the result, running; only when every
/// chunk failed is it the call's error.
fn merge_chunks(results: &[Result<Value, String>], ids: &[Vec<String>]) -> Result<(Vec<Value>, u64, u64), String> {
    if let Some(Err(e)) = results.first().filter(|_| results.iter().all(Result::is_err)) {
        return Err(e.clone());
    }
    let (mut devices, mut failed, mut unsettled) = (Vec::new(), 0, 0);
    for (r, ids) in results.iter().zip(ids) {
        match r {
            Ok(r) => {
                devices.extend(r["devices"].as_array().cloned().unwrap_or_default());
                failed += r["failed"].as_u64().unwrap_or(0);
                unsettled += r["unsettled"].as_u64().unwrap_or(0);
            }
            Err(e) => {
                devices.extend(ids.iter().map(|id| json!({"device": id, "error": format!("boot_many failed for its chunk: {e}")})));
                failed += ids.len() as u64;
            }
        }
    }
    Ok((devices, failed, unsettled))
}

// Progress and cancellation for a watched call (#297): the devices a `boot_many` has done, the
// phases of the other long methods, and what a cancel stops and undoes.

/// What a watched lifecycle call does its work with off the caller's thread: sessions of its own
/// (a session's iOS service connection stays on the thread that made it), over the caller's
/// Android SDK and AVD home. A fake in tests.
trait Booter: Send + Sync + 'static {
    /// Runs `method` (`boot`) on a session of this thread's own.
    fn run(&self, method: &str, p: &Value) -> Result<Value, String>;
    /// `boot_many` of `p`'s devices on a session of this thread's own, its backend's window asking
    /// and telling `hook` about each device.
    fn boot_many(&self, p: &Value, hook: &dyn BootHook) -> Result<Value, String>;
    /// Shuts down these devices of `platform`, at once (each on its own thread); errors are
    /// ignored (one that never came up has nothing to stop).
    fn shut_down(&self, platform: Platform, ids: &[String]);
}

#[derive(Clone)]
struct Fleet {
    android: sim_android::Android,
    /// The caller's iOS device set: a thread's own session works in it, not the default set.
    ios_set: Result<Option<String>, String>,
}

impl Fleet {
    fn of(s: &mut Session) -> std::sync::Arc<Fleet> {
        std::sync::Arc::new(Fleet { android: s.android.backend().clone(), ios_set: s.ios.set() })
    }

    fn session(&self) -> Session {
        let mut s = Session::with_android(self.android.clone());
        s.ios.use_set(self.ios_set.clone());
        s
    }
}

impl Booter for Fleet {
    fn run(&self, method: &str, p: &Value) -> Result<Value, String> {
        dispatch(&mut self.session(), method, p)
    }

    fn boot_many(&self, p: &Value, hook: &dyn BootHook) -> Result<Value, String> {
        boot_many_hooked(&mut self.session(), p, hook)
    }

    fn shut_down(&self, platform: Platform, ids: &[String]) {
        std::thread::scope(|scope| {
            for id in ids {
                scope.spawn(move || {
                    let _ = dispatch(&mut self.session(), "shutdown", &json!({"device": id, "platform": platform.as_str()}));
                });
            }
        });
    }
}

/// How far a watched `boot_many` is: devices done (booted, or failed) and failed, of all.
struct Tally {
    done: u64,
    failed: u64,
    total: u64,
}

impl Tally {
    fn step(&self, phase: &str, message: String) {
        call_step(phase, self.done, self.total, message);
    }

    fn failed(&self) -> String {
        if self.failed > 0 { format!(" ({} failed)", self.failed) } else { String::new() }
    }
}

/// What a `boot_many` knows of its backend's window while it runs: which devices have started,
/// which this call booted, which finished (with their entries), and, once its caller canceled,
/// why no more start. The window's threads reach it as their [`BootHook`].
struct Window<B: Booter> {
    fleet: std::sync::Arc<B>,
    platform: Platform,
    ids: Vec<String>,
    state: std::sync::Mutex<WindowState>,
}

struct WindowState {
    started: Vec<bool>,
    /// Which devices this call booted: the backend found each off as its turn came and launched
    /// it ([`BootHook::launching`]). Only these are its to shut down; one another caller booted
    /// meanwhile, or one that ran already, never is.
    ours: Vec<bool>,
    done: Vec<Option<Value>>,
    stop: Option<String>,
}

impl WindowState {
    /// Devices finished (booted or failed) and failed.
    fn counts(&self) -> (u64, u64) {
        let done = self.done.iter().flatten();
        (done.clone().count() as u64, done.filter(|d| d.get("error").is_some()).count() as u64)
    }
}

impl<B: Booter> Window<B> {
    fn state(&self) -> std::sync::MutexGuard<'_, WindowState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn counts(&self) -> (u64, u64) {
        self.state().counts()
    }
}

impl<B: Booter> BootHook for Window<B> {
    fn start(&self, i: usize) -> Result<(), String> {
        let mut st = self.state();
        if let Some(why) = &st.stop {
            return Err(why.clone());
        }
        if let Some(s) = st.started.get_mut(i) {
            *s = true;
        }
        Ok(())
    }

    fn launching(&self, i: usize) -> Result<(), String> {
        // Under the lock the cancel takes its snapshot with: a device is this call's before the
        // cancel looks (and is shut down by it), or it is never launched.
        let mut st = self.state();
        if let Some(why) = &st.stop {
            return Err(why.clone());
        }
        if let Some(o) = st.ours.get_mut(i) {
            *o = true;
        }
        Ok(())
    }

    fn finished(&self, i: usize, device: &Value) {
        let late = {
            let mut st = self.state();
            if let Some(d) = st.done.get_mut(i) {
                *d = Some(device.clone());
            }
            st.stop.is_some() && st.ours.get(i) == Some(&true) && device.get("error").is_none()
        };
        // Booted after its caller canceled (the shutdown then may have come too early to stop
        // it): this call started it, so it is shut down.
        if late && let Some(id) = self.ids.get(i) {
            self.fleet.shut_down(self.platform, std::slice::from_ref(id));
        }
    }
}

/// `boot_many` of `targets` (one platform; `p`'s options): one backend `boot_many` of them all,
/// whose window keeps `concurrency` devices booting and starts the next as soon as any finishes,
/// with this call's [`Window`] as its hook. Whether or not a caller watches it runs the same; a
/// watched one runs on a thread of its own ([`interruptible_watching`]), so the caller hears each
/// device done and a cancel is seen at once. Canceled, no more devices start, the ones this call
/// booted that are still booting are shut down (one running or booting already when its turn
/// came, another caller's, is left as it was), and the result has the devices done, every other one's reason, and `canceled: true`. The
/// backend failing as a whole (a parameter it refuses) is the call's error.
fn boot_window(
    fleet: &std::sync::Arc<impl Booter>,
    p: &Value,
    targets: &[Target],
    concurrency: usize,
    tally: &mut Tally,
) -> Result<Value, String> {
    let platform = targets.first().map_or(Platform::Ios, |t| t.item.platform);
    let ids: Vec<String> = targets.iter().map(|t| t.udid.clone()).collect();
    let n = ids.len();
    let window = std::sync::Arc::new(Window {
        fleet: fleet.clone(),
        platform,
        ids: ids.clone(),
        state: std::sync::Mutex::new(WindowState { started: vec![false; n], ours: vec![false; n], done: vec![None; n], stop: None }),
    });
    let mut q = p.clone();
    q["devices"] = ids.into_iter().map(Value::String).collect();
    q["platform"] = json!(platform.as_str());
    q["concurrency"] = json!(concurrency);
    let start = std::time::Instant::now();
    let base = (tally.done, tally.failed);
    let heard = |tally: &mut Tally, window: &Window<_>| {
        let (done, failed) = window.counts();
        if base.0 + done == tally.done {
            return false;
        }
        (tally.done, tally.failed) = (base.0 + done, base.1 + failed);
        true
    };
    let theirs = window.clone();
    let got = interruptible_watching(
        "boot_many",
        move |h: &Handoff<Result<Value, String>>| {
            // Devices that finish after the caller left are shut down by the hook as each does.
            h.give(theirs.fleet.boot_many(&q, &*theirs));
        },
        || {
            if heard(tally, &window) {
                tally.step("booted", format!("{} of {} done{}", tally.done, tally.total, tally.failed()));
            }
        },
    )?;
    if let Some(r) = got {
        let r = r?;
        if heard(tally, &window) {
            tally.step("booted", format!("{} of {} done{}", tally.done, tally.total, tally.failed()));
        }
        return Ok(r);
    }
    // One snapshot decides what is shut down, what `devices` says and what the last step counts.
    let (devices, booting, (done, failed)) = {
        let mut st = window.state();
        st.stop = Some("not started: boot_many was canceled".into());
        let mut booting = Vec::new();
        let devices: Vec<Value> = targets
            .iter()
            .enumerate()
            .map(|(i, t)| match (&st.done[i], st.started[i], st.ours[i]) {
                (Some(d), ..) => d.clone(),
                (None, _, true) => {
                    booting.push(t.udid.clone());
                    json!({"device": t.udid, "error": "canceled while booting: shut down (this call had started it)"})
                }
                (None, true, false) => json!({"device": t.udid,
                    "error": "canceled while boot_many waited on it: this call hadn't booted it, so it was left as it was"}),
                (None, false, false) => json!({"device": t.udid, "error": "not started: boot_many was canceled"}),
            })
            .collect();
        (devices, booting, st.counts())
    };
    fleet.shut_down(platform, &booting);
    (tally.done, tally.failed) = (base.0 + done, base.1 + failed);
    tally.step("canceled", format!("canceled with {} of {} done; shut down {} it was booting", tally.done, tally.total, booting.len()));
    let failed = devices.iter().filter(|d| d.get("error").is_some()).count();
    let unsettled = devices.iter().filter(|d| d["settled"] == json!(false)).count();
    let all_s = (start.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    Ok(json!({"concurrency": concurrency, "all_s": all_s, "failed": failed, "unsettled": unsettled, "devices": devices,
        "canceled": true}))
}

/// A watched `boot` of `udid`, which wasn't running when it was admitted: the boot runs on a
/// thread of its own, and a cancel fails the call and shuts the device down at once if this call
/// booted it (the backend found it off and launched it), never if another caller had since.
fn boot_watched(s: &mut Session, p: &Value, udid: String, platform: Platform) -> Result<Value, String> {
    // Camera links are saved first, on this session, as `dispatch` would; the boot reads them.
    crate::camera::before_boot(s, p)?;
    let fleet = Fleet::of(s);
    let mut q = p.clone();
    if let Some(fields) = q.as_object_mut() {
        fields.remove("camera_back");
        fields.remove("camera_front");
    }
    q["device"] = json!(udid);
    q["platform"] = json!(platform.as_str());
    boot_one(&fleet, q, udid, platform)
}

/// [`boot_watched`]'s boot of `udid` by `q`, with `fleet`.
fn boot_one(fleet: &std::sync::Arc<impl Booter>, q: Value, udid: String, platform: Platform) -> Result<Value, String> {
    // Canceled, and whether this call launched the device: the backend asks to launch under the
    // lock the cancel looks with, so the device is this call's before the cancel looks or is never
    // launched.
    #[derive(Default)]
    struct Launch {
        canceled: bool,
        launched: bool,
    }
    fn lock(m: &std::sync::Mutex<Launch>) -> std::sync::MutexGuard<'_, Launch> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
    let launch = std::sync::Arc::new(std::sync::Mutex::new(Launch::default()));
    let (theirs, undo, ask) = (fleet.clone(), vec![udid.clone()], launch.clone());
    let got = interruptible("boot", move |h: &Handoff<Result<Value, String>>| {
        let hook = {
            let ask = ask.clone();
            move || {
                let mut st = lock(&ask);
                if st.canceled {
                    return Err("not booted: boot was canceled".to_owned());
                }
                st.launched = true;
                Ok(())
            }
        };
        let r = crate::progress::with_launch_hook(hook, || theirs.run("boot", &q));
        // Came up after its caller left: shut down if this call booted it.
        if h.give(r).is_some() && lock(&ask).launched {
            theirs.shut_down(platform, &undo);
        }
    })?;
    if let Some(r) = got {
        return r;
    }
    let launched = {
        let mut st = lock(&launch);
        st.canceled = true;
        st.launched
    };
    if launched {
        fleet.shut_down(platform, std::slice::from_ref(&udid));
        Err(format!("boot was canceled while {udid} was booting; this call had started it, so it was shut down"))
    } else {
        Err(format!("boot was canceled while it waited on {udid}, which this call hadn't booted (another had), so it was left as it was"))
    }
}

/// The error of a `create`, `clone` or `import` canceled while it ran: the device it made is
/// deleted (the result is it, or `import`'s `{device}`).
fn undo_made(s: &mut Session, method: &str, result: &Value) -> String {
    let made = if method == "import" { &result["device"] } else { result };
    let Some(udid) = made["udid"].as_str() else { return format!("`{method}` was canceled") };
    match dispatch(s, "delete", &json!({"device": udid, "platform": made["platform"]})) {
        Ok(_) => format!("`{method}` was canceled: it had made {udid}, which was deleted"),
        Err(e) => format!("`{method}` was canceled: it had made {udid}, which could not be deleted ({e})"),
    }
}

/// The long methods (past admission) a watched call reports the phases of, and stops before
/// starting when canceled. Their work can't be interrupted from here once it runs.
const STEPPED: &[&str] = &["install", "erase", "settle", "shutdown", "export", "import", "mem_leaks", "mem_heap"];

/// What a long method is doing, and what it has done, in a step's message.
fn phase_words(method: &str) -> (&'static str, &'static str) {
    match method {
        "boot" => ("booting", "booted"),
        "create" => ("creating", "created"),
        "clone" => ("cloning", "cloned"),
        "install" => ("installing", "installed"),
        "erase" => ("erasing", "erased"),
        "settle" => ("settling", "settled"),
        "shutdown" => ("shutting down", "shut down"),
        "export" => ("exporting", "exported"),
        "import" => ("importing", "imported"),
        "mem_leaks" => ("finding the leaks of", "found the leaks of"),
        "mem_heap" => ("reading the heap of", "read the heap of"),
        _ => ("running", "ran"),
    }
}

/// What a long method works on, for its steps' messages.
fn subject(method: &str, p: &Value) -> String {
    let get = |k: &str| str_param(p, k).unwrap_or("?");
    let device = str_param(p, "device").unwrap_or("booted");
    match method {
        "create" => get("name").to_owned(),
        "clone" => format!("{device} as {}", get("name")),
        "install" => format!("{} on {device}", get("path")),
        "export" => format!("{device} to {}", get("to")),
        "import" => format!("{} as {}", get("from"), get("name")),
        "mem_leaks" | "mem_heap" => match (crate::params::app_param(p), p.get("pid").and_then(Value::as_u64)) {
            (Some(app), _) => format!("{app} on {device}"),
            (None, Some(pid)) => format!("pid {pid} on {device}"),
            _ => device.to_owned(),
        },
        _ => device.to_owned(),
    }
}

/// The bytes under `path` (a file, or a directory's files; links not followed).
fn path_bytes(path: &std::path::Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| path_bytes(&e.path())).sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// A [`STEPPED`] method for a caller that watches: a step as it starts and as it ends, checking
/// for a cancel before the work starts (`install`: after measuring the bundle, its first phase).
/// A canceled `import` deletes the device it made.
fn stepped(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let (doing, did) = phase_words(method);
    let mut subject = subject(method, p);
    let phases = if method == "install" { 2 } else { 1 };
    if method == "install" {
        call_step("checking", 0, 2, format!("checking {subject}"));
        if let Some(path) = str_param(p, "path") {
            subject = format!("{subject} ({:.1} MB)", path_bytes(std::path::Path::new(path)) as f64 / 1e6);
        }
    }
    if call_canceled() {
        return Err(format!("`{method}` was canceled before {doing} {subject}; nothing was done"));
    }
    call_step(doing, phases - 1, phases, format!("{doing} {subject}"));
    let result = dispatch(s, method, p)?;
    if method == "import" && call_canceled() {
        return Err(undo_made(s, method, &result));
    }
    call_step(did, phases, phases, format!("{did} {subject}"));
    Ok(result)
}

/// Dispatches one method, past admission. A device that booted owes the saved Wear OS pairs a
/// rebuilt bridge when its peer already runs, and a headset link its dropped forwards
/// (`links::reconcile`).
pub(crate) fn dispatch(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    // The events track (#1041): a stamp only when some device is recorded and the call is an event.
    let started = crate::record::events::begin(method);
    // A deleted device leaves no broken link behind: its links go first (owner decision 4, #427).
    let deleted = (method == "delete").then(|| resolve(s, p).ok().map(|(_, id)| id)).flatten();
    // An erased or deleted device's kept frame goes too: it showed what was wiped (#1351).
    let thumbnail = if matches!(method, "delete" | "erase") { crate::thumbnail::file_of(s, p) } else { None };
    let outcome =
        if method == "delete" { crate::links::delete(s, p, |s| dispatch_method(s, method, p)) } else { dispatch_method(s, method, p) };
    // Its saved 3D look (case color, environment) goes with it, so a new device of the same id starts plain.
    if let (Some(id), true) = (deleted, outcome.is_ok()) {
        crate::finish::forget(&id);
    }
    if outcome.is_ok() {
        crate::thumbnail::forget(thumbnail);
    }
    if let Some(started) = started {
        crate::record::events::end(s, method, p, started, outcome.is_ok());
    }
    let mut result = outcome?;
    if matches!(method, "boot" | "boot_many") {
        crate::links::reconcile(s);
    }
    // The device's links, as `devices` lists them (#427).
    if method == "info" && result["device"].is_object() {
        let links = crate::links::device_links_of(s, None);
        crate::links::put_links(&links, &mut result["device"]);
    }
    Ok(result)
}

fn dispatch_method(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    // `camera_back` / `camera_front` are linked (and saved) first, so the boot passes them to emu.
    if method == "boot" {
        crate::camera::before_boot(s, p)?;
    }
    // The last frame kept before the device goes, so the grid shows it while it's off (#1351).
    if method == "shutdown" {
        crate::thumbnail::keep_last(s, p);
    }
    // An export records the device's links as hints (#427), read here where both platforms' are.
    let hinted;
    let p = if method == "export" {
        hinted = crate::links::with_hints(s, p);
        &hinted
    } else {
        p
    };
    match method {
        m if crate::camera::is_method(m) => crate::camera::call(s, m, p),
        // Each names its devices (`devices`, `device`) or a link: resolved there.
        m if crate::links::is_method(m) => crate::links::call(s, m, p),
        m if crate::perf::is_method(m) => crate::perf::call(m, p),
        // The device's own id keys its saved finish: resolved there.
        m if crate::finish::is_method(m) => crate::finish::call(s, m, p),
        // The device's own id keys its saved environment: resolved there.
        m if crate::environment::is_method(m) => crate::environment::call(s, m, p),
        // The device's body, finish and turn: resolved there.
        m if crate::scene_view::is_method(m) => crate::scene_view::call(s, m, p),
        "scene_play" => crate::scene_play::call(s, p),
        // Recordings outlive the call: the process's own registry, which resolves `device` itself.
        m if crate::record::is_method(m) => crate::record::call(s, m, p),
        m if crate::tooling::is_method(m) => crate::tooling::call(s, m, p),
        m if crate::storage::is_method(m) => crate::storage::call(s, m, p),
        // Resolves `device` itself: the kept file, and a capture only of a running device.
        m if crate::thumbnail::is_method(m) => crate::thumbnail::call(s, p),
        m if crate::farm::is_method(m) => crate::farm::call(s, m, p),
        m if crate::scene::is_method(m) => {
            let device = scene_device(s, p)?;
            // A hinge is checked against the device's body first, and the device then folds to
            // it: the path the window's hinge drag takes.
            let hinge = if m == "scene_set" { crate::scene_view::hinge_to_set(s, p)? } else { None };
            let mut out = crate::scene::call(m, p, device)?;
            if let Some(angle) = hinge {
                crate::scene_view::fold_to(s, p, angle, &mut out);
            }
            Ok(out)
        }
        "help" => Ok(METHODS
            .iter()
            .map(|(m, params, doc)| {
                let platforms: Vec<&str> = platforms(m).iter().map(|p| p.as_str()).collect();
                json!({"method": m, "params": params, "doc": doc, "platforms": platforms})
            })
            .collect()),
        "identity" => Ok(crate::identity().clone()),
        m if m == crate::certs::HOST_METHOD => crate::certs::host_report(),
        "host" => serde_json::to_value(sim_host::global().report(sim_host::Thresholds::default())).map_err(|e| e.to_string()),
        "devices_usage" => crate::usage::devices_usage(s),
        "form_factors" => {
            let (platform, form_factor) = (opt_platform(p)?, opt_form_factor(p)?);
            Ok(matrix()
                .into_iter()
                .filter(|(f, pl, _)| platform.is_none_or(|x| x == *pl) && form_factor.is_none_or(|x| x == *f))
                .map(|(f, pl, kind)| match kind {
                    Ok(k) => {
                        let inputs: Vec<Value> = k.inputs().iter().map(|i| json!({"input": i, "label": i.label(pl)})).collect();
                        json!({"form_factor": f, "platform": pl, "supported": true, "sub_platform": k.sub_platform, "label": k.label(),
                            "inputs": inputs, "profile": k.profile()})
                    }
                    Err(e) => json!({"form_factor": f, "platform": pl, "supported": false, "reason": e.reason}),
                })
                .collect())
        }
        "devices" => {
            let (platform, form_factor) = (opt_platform(p)?, opt_form_factor(p)?);
            let booted = p.get("booted").and_then(Value::as_bool).unwrap_or(false);
            let mut list: Vec<DeviceInfo> = if platform == Some(Platform::Android) {
                Vec::new()
            } else {
                serde_json::from_value(crate::ios::call(&mut s.ios, method, p)?).map_err(|e| e.to_string())?
            };
            // The AVDs are listed once: their links (below) read each one's file from this listing.
            let avds = if platform == Some(Platform::Ios) { None } else { Some(s.android.backend().listed_devices()) };
            for d in avds.iter().flatten() {
                if !booted || d.info.state == sim_core::device::DeviceState::Booted {
                    list.push(d.info.clone());
                }
            }
            let keep = |d: &DeviceInfo| platform.is_none_or(|x| x == d.platform) && form_factor.is_none_or(|x| d.form_factor == Some(x));
            let list: Vec<DeviceInfo> = list.into_iter().filter(keep).collect();
            let booted: Vec<String> =
                list.iter().filter(|d| d.platform == Platform::Ios && d.state == DeviceState::Booted).map(|d| d.udid.clone()).collect();
            // The host's process table is read only when some device has a ledger: the list
            // watcher of every MCP client polls `devices` each second or two.
            let parked = if crate::park::any_parked() { crate::ios::parked_states(&booted) } else { Default::default() };
            let mut out = serde_json::to_value(&list).map_err(|e| e.to_string())?;
            // Each device's links (#427), read from the files and the pairs only: no guest is asked.
            let links = if list.is_empty() { Default::default() } else { crate::links::device_links_of(s, avds) };
            // Goldens (#1100) are labeled; the registry is read only when an iOS device is listed.
            let goldens = if list.iter().any(|d| d.platform == Platform::Ios) { golden_registry(s) } else { Default::default() };
            for (d, v) in list.iter().zip(out.as_array_mut().into_iter().flatten()) {
                crate::links::put_links(&links, v);
                if d.platform == Platform::Ios {
                    put_golden(v, goldens.by_udid(&d.udid));
                    put_parked(v, parked.get(&d.udid).copied());
                    if let Some(displays) = crate::ios::displays_of(&mut s.ios, d) {
                        v["displays"] = displays;
                    }
                }
            }
            Ok(out)
        }
        "runtimes" => {
            let platform = opt_platform(p)?;
            let mut list: Vec<RuntimeInfo> = if platform == Some(Platform::Android) { Vec::new() } else { ios_list(s, method)? };
            if platform != Some(Platform::Ios) {
                list.extend(s.android.backend().runtimes());
            }
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "create" => {
            // Unsupported pairs are rejected before any backend runs.
            let platform = opt_platform(p)?.unwrap_or(Platform::Ios);
            let form_factor = opt_form_factor(p)?;
            if let Some(f) = form_factor {
                Kind::new(platform, f).map_err(|e| e.to_string())?;
            }
            let created_by = crate::storage::created_by_param(p)?;
            match platform {
                Platform::Ios => {
                    let mut made = crate::ios::call(&mut s.ios, method, p)?;
                    if let (Some(tag), Some(udid)) = (created_by, made["udid"].as_str().map(str::to_owned)) {
                        // A device a lane can't tell apart from the user's own is the one cleanup
                        // must never guess about: a tag that can't be written undoes the create.
                        if let Err(e) = crate::storage::tag_created(s, &udid, tag) {
                            let undone = match dispatch(s, "delete", &json!({"device": udid, "platform": "ios"})) {
                                Ok(_) => "it was deleted again".to_owned(),
                                Err(d) => format!("deleting it again failed too ({d})"),
                            };
                            return Err(format!("created {udid} but tagging it `created_by: {tag}` failed: {e}; {undone}"));
                        }
                        made["created_by"] = json!(tag);
                    }
                    Ok(made)
                }
                Platform::Android => {
                    // Asked for, not silently dropped: a new AVD has no launchd to preset.
                    if !matches!(p.get("profile"), None | Some(Value::Null)) {
                        return Err(
                            "`create` takes `profile` for iOS devices only (on Android, call `profile` on the booted device)".into()
                        );
                    }
                    let device = crate::params::str_param(p, "device");
                    let info = s.android.backend().create_device(
                        need_str(p, "name")?,
                        need_str(p, "system_image")?,
                        form_factor,
                        device,
                        created_by,
                    )?;
                    let mut made = serde_json::to_value(info).map_err(|e| e.to_string())?;
                    if let Some(tag) = created_by {
                        made["created_by"] = json!(tag);
                    }
                    Ok(made)
                }
            }
        }
        // Need no device: resolving the default `booted` would fail with two simulators booted.
        "device_types" => {
            let platform = opt_platform(p)?;
            let mut list: Vec<DeviceTypeInfo> = if platform == Some(Platform::Android) { Vec::new() } else { ios_list(s, method)? };
            if platform != Some(Platform::Ios) {
                list.extend(sim_android::device_types());
            }
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        // An Android capture's id names its AVD (emu keeps the capture); an iOS one is a counter.
        "audio_capture_stop" if str_param(p, "capture_id").is_some_and(|id| id.starts_with(sim_android::audio::CAPTURE_ID_PREFIX)) => {
            crate::android::audio_capture_stop(&mut s.android, p)
        }
        "audio_capture_stop" => crate::ios::call(&mut s.ios, method, p),
        // Streams outlive the call: the process's own registry, which resolves `device` itself.
        m if crate::stream::is_method(m) => crate::stream::call(s, m, p),
        // Routes outlive the call: the process's own players, which resolve `device` themselves.
        m if crate::route::is_method(m) => crate::route::call(s, m, p),
        // Makes a device from a bundle; the bundle's manifest says whose.
        "import" => {
            let asked = opt_platform(p)?;
            let theirs = str_param(p, "from")
                .and_then(|from| sim_bundle::Reader::open(std::path::Path::new(from)).ok())
                .map(|bundle| bundle.manifest().platform);
            match (asked, theirs) {
                (Some(asked), Some(theirs)) if asked != theirs => {
                    Err(format!("the bundle is an {} device's, not an {} one", theirs.label(), asked.label()))
                }
                (Some(Platform::Ios), _) | (None, Some(Platform::Ios)) => crate::ios::call(&mut s.ios, method, p),
                _ => crate::android::import(&mut s.android, p),
            }
        }
        "boot_many" => boot_many_hooked(s, p, &crate::progress::Unwatched),
        // Name no device: the device set's goldens (#1100).
        "golden_ensure" | "golden_list" => {
            if opt_platform(p)? == Some(Platform::Android) {
                return Err(format!(
                    "`{method}` is iOS's: Android goldens are made with `emu -create-avd` and listed by `tooling_inventory`"
                ));
            }
            crate::ios::call(&mut s.ios, method, p)
        }
        // Resolves `device` itself: the host's sqlite3 on iOS, the guest's on Android.
        m if crate::db::is_method(m) => crate::db::call(s, m, p),
        m if crate::prefs::is_method(m) => {
            let (platform, udid) = resolve(s, p)?;
            ios_device_exists(s, platform, str_param(p, "device").unwrap_or("booted"))?;
            match platform {
                Platform::Ios => crate::prefs::call(s.prefs.backend_on(platform, &s.ios)?, platform, &udid, m, p),
                // Android's `package` alias and `bundle_id` hint, as `android::call` gives every
                // other Android method (#802).
                Platform::Android => {
                    let p = crate::params::package_alias(p)?;
                    crate::prefs::call(s.prefs.backend_on(platform, &s.ios)?, platform, &udid, m, &p)
                        .map_err(|e| crate::params::bundle_id_hint(e, &p))
                }
            }
        }
        // The device's resident UI reader (#2121); the feed `watch` polls outlives the call.
        m if crate::observe::is_method(m) => {
            let (platform, udid) = resolve(s, p)?;
            ios_device_exists(s, platform, str_param(p, "device").unwrap_or("booted"))?;
            crate::observe::call(s.observe.reader(platform), platform, &udid, m, p)
        }
        m if METHODS.iter().any(|(name, ..)| *name == m) => {
            let (platform, udid) = resolve(s, p)?;
            if !platforms(m).contains(&platform) {
                ios_device_exists(s, platform, str_param(p, "device").unwrap_or("booted"))?;
                let on: Vec<&str> = platforms(m).iter().map(|p| p.label()).collect();
                let why = match platform {
                    Platform::Android => crate::android_notify::UNSUPPORTED_WHY
                        .iter()
                        .chain(crate::android_mem::UNSUPPORTED_WHY)
                        .chain(crate::android_state::UNSUPPORTED_WHY)
                        .find(|(name, _)| *name == m)
                        .map(|(_, why)| *why),
                    Platform::Ios => None,
                };
                let why = why.map(|w| format!(": {w}")).unwrap_or_default();
                return Err(format!("`{m}` isn't available on {} devices (it works on {}){why}", platform.label(), on.join(", ")));
            }
            match platform {
                Platform::Ios => {
                    let mut p = p.clone();
                    p["device"] = Value::String(udid);
                    if m == "rename" {
                        // An AVD's id is tried before any name (see `resolve`): a simulator named
                        // like one would be reached as the AVD. The simulators' own ids are checked
                        // by the iOS backend, with the rest of the name's rules.
                        let avds: Vec<String> = s.android.backend().devices().into_iter().map(|d| d.udid).collect();
                        sim_core::device::checked_name(need_str(&p, "name")?, "", [], avds.iter().map(String::as_str))?;
                    }
                    crate::ios::call(&mut s.ios, m, &p)
                }
                Platform::Android => crate::android::call(&mut s.android, m, p, &udid),
            }
        }
        other => Err(format!("unknown method `{other}`; call `help`")),
    }
}

/// The iOS golden registry (#1100) for labeling `devices`: a test's state directory, else the
/// process's; empty when it can't be read.
fn golden_registry(s: &Session) -> sim_core::ios_golden::Registry {
    #[cfg(test)]
    if let Some(dir) = &s.fake_state_dir {
        return sim_core::ios_golden::read(dir).unwrap_or_default();
    }
    let _ = s;
    crate::ios::golden_registry()
}

/// A golden's `golden` in its `devices` entry: what it was built from and when.
fn put_golden(v: &mut Value, g: Option<&sim_core::ios_golden::Golden>) {
    if let Some(g) = g {
        v["golden"] = json!({"runtime": g.runtime, "runtime_build": g.runtime_build, "xcode": g.xcode, "created_unix": g.created_unix});
    }
}

/// A simulator's `parked` (read from its processes) and `parked_since` (its park's time, ISO 8601
/// UTC, when it has a record) in its `devices` entry.
fn put_parked(entry: &mut Value, state: Option<(bool, Option<u64>)>) {
    let (parked, since) = state.unwrap_or((false, None));
    entry["parked"] = Value::Bool(parked);
    entry["parked_since"] = since.map_or(Value::Null, |s| Value::String(crate::prefs::Date::from_unix(s as i64, 0).to_iso8601()));
}

/// `boot_many` past admission: its backend's boot window, with `hook` asked before each device
/// starts and told as each finishes. One platform per call: each backend boots its own devices
/// its own way.
fn boot_many_hooked(s: &mut Session, p: &Value, hook: &dyn crate::progress::BootHook) -> Result<Value, String> {
    let mut udids = Vec::new();
    let mut first: Option<(Platform, String)> = None;
    for q in crate::params::strings(p, "devices") {
        let (platform, udid) = resolve(s, &json!({"device": q, "platform": p.get("platform")}))?;
        match &first {
            None => first = Some((platform, q.clone())),
            Some((other, q0)) if *other != platform => {
                ios_device_exists(s, platform, &q)?;
                ios_device_exists(s, *other, q0)?;
                return Err(format!(
                    "`boot_many` boots one platform's devices per call: `{q0}` is an {} device and `{q}` an {} one",
                    other.label(),
                    platform.label()
                ));
            }
            Some(_) => {}
        }
        udids.push(udid);
    }
    match first.map(|(platform, _)| platform) {
        Some(Platform::Android) => {
            // Saved `device:` links' feeds are served first, as `boot`'s are.
            crate::camera::before_boot_many(s, &udids);
            crate::android::boot_many(&mut s.android, p, &udids, hook)
        }
        _ => {
            let mut p = p.clone();
            p["devices"] = udids.into_iter().map(Value::String).collect();
            crate::ios::boot_many_hooked(&mut s.ios, &p, hook)
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use crate::progress::{CallHooks, with_call_hooks};

    #[test]
    fn a_failed_home_record_is_reported_not_dropped() {
        assert_eq!(unrecorded_message(&Ok(())), None);
        let e = std::io::Error::other("too many open files");
        let m = unrecorded_message(&Err(e)).expect("message");
        assert!(m.contains("could not record") && m.contains("too many open files"), "{m}");
    }

    /// `call` boards a call that needs its device running for as long as it runs, on its main
    /// path (an Android `apps` here, held in a fake adb until released), and leaves once it ends:
    /// what keeps a park in this process from freezing it midway.
    #[cfg(unix)]
    #[test]
    fn a_call_that_reaches_its_device_is_aboard_while_it_runs() {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-aboard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        let avd = "aboardprobe";
        android.create(avd, "system-images;android-36;google_apis;x86_64", None).expect("create");
        let _emulator = sim_android::testing::fake_emulator(&android, avd);
        let tools = root.join("sdk/platform-tools");
        std::fs::create_dir_all(&tools).expect("platform-tools");
        let release = tools.join("release");
        sim_android::testing::write_script(
            &tools.join("adb"),
            &format!("while [ ! -f '{}' ]; do sleep 0.02; done\nexit 1\n", release.display()),
        );
        let mut s = Session::with_android(android);
        assert!(!crate::park::BOARD.flying("apps", avd));
        // The call runs here (a session stays on its thread); a watcher releases adb once it
        // sees the call aboard, or after its deadline.
        let watcher = {
            let release = release.clone();
            std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                while !crate::park::BOARD.flying("apps", avd) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let aboard = crate::park::BOARD.flying("apps", avd);
                std::fs::write(&release, "").expect("release");
                aboard
            })
        };
        let _ = call(&mut s, "apps", &json!({"device": avd, "platform": "android"}));
        assert!(watcher.join().expect("watcher"), "aboard while it runs");
        assert!(!crate::park::BOARD.flying("apps", avd), "left once it ended");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_long_mem_steps_subject_names_the_app_by_either_key() {
        for p in [json!({"device": "pixel", "bundle_id": "com.example"}), json!({"device": "pixel", "package": "com.example"})] {
            assert_eq!(subject("mem_leaks", &p), "com.example on pixel", "{p}");
        }
        assert_eq!(subject("mem_heap", &json!({"device": "pixel", "pid": 42})), "pid 42 on pixel");
        assert_eq!(subject("mem_heap", &json!({"device": "pixel"})), "pixel");
    }

    #[test]
    fn host_returns_the_snapshot_averages_and_verdict() {
        let h = call(&mut Session::default(), "host", &Value::Null).expect("host");
        assert!(h["snapshot"]["cpus"].as_u64().is_some_and(|c| c >= 1));
        assert!(h["snapshot"]["load"]["one"].as_f64().is_some_and(|l| l >= 0.0));
        assert!(h["snapshot"]["disk"]["free_bytes"].as_u64().is_some_and(|b| b > 0));
        assert!(h["snapshot"]["memory"]["level"].is_string() && h["snapshot"]["power"]["summary"].is_string());
        assert!(h["snapshot"]["thermal"]["available"].is_boolean());
        assert_eq!(h["averages"].as_array().map(Vec::len), Some(3));
        assert!(matches!(h["verdict"]["verdict"].as_str(), Some("admit" | "hold" | "backoff")));
        assert!(h["reasons"].as_array().is_some_and(|r| !r.is_empty()));
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        assert!(help.as_array().is_some_and(|a| a.iter().any(|m| m["method"] == "host" && m["platforms"] == json!(["android", "ios"]))));
    }

    #[test]
    fn devices_usage_lists_the_running_devices_without_touching_them() {
        let u = call(&mut Session::default(), "devices_usage", &Value::Null).expect("devices_usage");
        assert_eq!(u["available"], cfg!(target_os = "macos"));
        assert!(u["host"]["cpus"].as_u64().is_some_and(|c| c >= 1) && u["simee"]["id"] == "simee");
        let rows = u["devices"].as_array().expect("devices");
        for d in rows {
            assert!(matches!(d["platform"].as_str(), Some("ios" | "android")) && d["name"].is_string(), "{d}");
            assert!(d["pids"].as_u64().is_some_and(|n| n >= 1), "{d}");
            println!("{} {} {}: {} % cpu (1 s), {} bytes", d["platform"], d["kind"], d["name"], d["cpu_pct"]["1s"], d["footprint_bytes"]);
        }
        if cfg!(target_os = "macos") {
            assert!(u["samples"].as_u64().is_some_and(|n| n >= 2), "the call waits for a rate: {u}");
        }
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        assert!(
            help.as_array()
                .is_some_and(|a| a.iter().any(|m| m["method"] == "devices_usage" && m["platforms"] == json!(["android", "ios"])))
        );
    }

    #[test]
    fn help_labels_every_method_with_platforms() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        let find = |m: &str| help.as_array().and_then(|a| a.iter().find(|x| x["method"] == m)).cloned().expect(m);
        assert_eq!(find("devices")["platforms"], json!(["android", "ios"]));
        assert_eq!(find("dynamic_island")["platforms"], json!(["ios"]));
        assert_eq!(find("tap")["platforms"], json!(["android", "ios"]));
        assert_eq!(find("fold")["platforms"], json!(["android", "ios"]));
        assert_eq!(find("xr")["platforms"], json!(["android"]));
        assert_eq!(find("rotary")["platforms"], json!(["android", "ios"]));
        assert_eq!(find("rotate")["platforms"], json!(["android", "ios"]));
        assert_eq!(find("carplay")["platforms"], json!(["ios"]));
        assert_eq!(find("watch_gesture")["platforms"], json!(["ios"]));
        assert_eq!(find("pointer")["platforms"], json!(["ios"]));
        assert_eq!(find("stylus")["platforms"], json!(["android", "ios"]));
        assert!(help.as_array().expect("array").iter().all(|m| m["method"] != "pencil"), "`stylus` is the one pen method");
        assert_eq!(find("vehicle")["platforms"], json!(["android"]));
        assert!(help.as_array().expect("array").iter().all(|m| m["platforms"].as_array().is_some_and(|p| !p.is_empty())));
    }

    /// An SDK with a mobile, a Wear OS and an Android XR image, and an empty AVD home.
    fn android_session(tag: &str) -> (Session, std::path::PathBuf) {
        android_session_in(&std::env::temp_dir(), tag)
    }

    /// [`android_session`] under `/tmp`, for a fake emulator: its display socket's path must fit
    /// a unix socket address (104 bytes on macOS).
    fn short_android_session(tag: &str) -> (Session, std::path::PathBuf) {
        android_session_in(std::path::Path::new("/tmp"), tag)
    }

    fn android_session_in(base: &std::path::Path, tag: &str) -> (Session, std::path::PathBuf) {
        let root = base.join(format!("sim-api-android-{tag}-{}", std::process::id()));
        let sdk = root.join("sdk");
        for (dir, image_tag) in [
            ("android-36/google_apis/arm64-v8a", "google_apis"),
            ("android-34/android-wear/arm64-v8a", "android-wear"),
            ("android-34/google-xr/arm64-v8a", "android-xr"),
        ] {
            let d = sdk.join("system-images").join(dir);
            std::fs::create_dir_all(&d).expect("image dir");
            std::fs::write(d.join("system.img"), b"s").expect("system.img");
            std::fs::write(d.join("source.properties"), format!("AndroidVersion.ApiLevel=36\nSystemImage.TagId={image_tag}\n"))
                .expect("props");
        }
        let env = emu_avd::Env { sdk_root: Some(sdk), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        (Session::with_android(android), root)
    }

    /// What `devices` costs in the server with each device's links (#427), over a home made by
    /// `scripts/bench/android-resolve.py --make-home DIR` (docs/benchmarks.md "Android device
    /// resolution"): `SIMEE_BENCH_SDK=DIR/sdk SIMEE_BENCH_AVD_HOME=DIR/avd cargo test --release -p
    /// simee-api devices_links_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a benchmark: needs SIMEE_BENCH_SDK and SIMEE_BENCH_AVD_HOME"]
    fn devices_links_cost() {
        let (Some(sdk), Some(home)) = (std::env::var_os("SIMEE_BENCH_SDK"), std::env::var_os("SIMEE_BENCH_AVD_HOME")) else {
            panic!("set SIMEE_BENCH_SDK and SIMEE_BENCH_AVD_HOME (scripts/bench/android-resolve.py --make-home DIR)");
        };
        let env = emu_avd::Env { sdk_root: Some(sdk.into()), avd_home: home.into() };
        let mut s = Session::with_android(sim_android::Android::new(env));
        let mut measure = |label: &str, f: &mut dyn FnMut(&mut Session)| {
            f(&mut s);
            let mut ms: Vec<f64> = (0..1000)
                .map(|_| {
                    let start = std::time::Instant::now();
                    f(&mut s);
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!("{label}: p50 {:.3} ms, p95 {:.3} ms", ms[500], ms[950]);
        };
        measure("the AVD listing", &mut |s| drop(s.android.backend().listed_devices()));
        measure("every device's links, listing them", &mut |s| drop(crate::links::device_links_of(s, None)));
        measure("devices (all of it)", &mut |s| drop(call(s, "devices", &json!({"platform": "android"}))));
    }

    /// #951: a created device's home goes to the session's state directory, and to none when the
    /// test names none, never to the user's real one.
    #[test]
    fn created_homes_are_recorded_only_in_the_sessions_state_dir() {
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let params = json!({"platform": "android", "name": "rec", "system_image": mobile});
        let (mut s, root) = android_session("remember");
        call(&mut s, "create", &params).expect("create without a state dir");
        assert!(!root.join("state").exists(), "no state dir named: nothing recorded");

        let state = root.join("state");
        s.fake_state_dir = Some(state.clone());
        call(&mut s, "create", &json!({"platform": "android", "name": "rec2", "system_image": mobile})).expect("create");
        let reg = crate::tooling::registry::read(&state).expect("registry");
        assert_eq!(reg.avd_homes.len(), 1);
        assert_eq!(reg.avd_homes[0].path, root.join("avd"));
        std::fs::remove_dir_all(root).ok();
    }

    /// #427: `create {companion}` links the new device, a failed link deletes it again, and
    /// `delete` unlinks a member everywhere first.
    #[test]
    fn export_records_the_links_as_hints_and_import_returns_them_linking_nothing() {
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        let (mut s, root) = android_session("export-hints");
        // What an export reads of the image: its ABI and revision too.
        for image in ["android-34/google-xr", "android-36/google_apis"] {
            let props = root.join(format!("sdk/system-images/{image}/arm64-v8a/source.properties"));
            let mut text = std::fs::read_to_string(&props).expect("props");
            text.push_str("SystemImage.Abi=arm64-v8a\nPkg.Revision=3\n");
            std::fs::write(&props, text).expect("props");
        }
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("phone");
        call(&mut s, "create", &json!({"platform": "android", "name": "visor", "system_image": xr, "companion": "phone"})).expect("linked");
        let state = s.android.backend().device("visor").expect("visor").state_dir().expect("state dir");
        std::fs::write(state.join("userdata.img"), vec![0u8; 4096]).expect("user data");
        let hint = json!({"kind": "headset-phone", "role": "headset", "mechanism": "net-forward",
            "peers": [{"platform": "android", "name": "phone", "role": "phone", "form_factor": "phone", "runtime": mobile}]});

        let bundle = root.join("visor.tar");
        // A caller's own hints are never what is recorded.
        let out = call(&mut s, "export", &json!({"device": "visor", "to": bundle, "link_hints": [{"kind": "forged"}]})).expect("export");
        assert_eq!(out["links"], json!([hint]), "{out}");
        let imported = call(&mut s, "import", &json!({"from": bundle, "name": "visor2"})).expect("import");
        assert_eq!(imported["relink_hints"], json!([hint]), "{imported}");
        assert_eq!(call(&mut s, "links", &json!({"device": "visor2"})).expect("links"), json!([]), "an import links nothing");
        // Pin: a device in no link exports and imports with none.
        std::fs::write(s.android.backend().device("phone").expect("phone").state_dir().expect("dir").join("userdata.img"), [0u8; 16])
            .expect("user data");
        call(&mut s, "unlink", &json!({"device": "phone"})).expect("unlink");
        let plain = root.join("phone.tar");
        assert_eq!(call(&mut s, "export", &json!({"device": "phone", "to": plain})).expect("export")["links"], json!([]));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn create_links_a_companion_and_delete_unlinks_it() {
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        let (mut s, root) = android_session("companion");
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("phone");

        let err = call(&mut s, "create", &json!({"platform": "android", "name": "lost", "system_image": xr, "companion": "nobody"}))
            .expect_err("no companion");
        assert!(err.starts_with("companion `nobody`: ") && err.ends_with("; nothing was created"), "{err}");
        assert!(s.android.backend().device("lost").is_err(), "nothing was created");

        let made = call(&mut s, "create", &json!({"platform": "android", "name": "visor", "system_image": xr, "companion": "phone"}))
            .expect("created and linked");
        assert_eq!(made["udid"], "visor");
        assert_eq!(made["link"]["kind"], "headset-phone", "{made}");
        let id = made["link"]["id"].clone();
        assert_eq!(call(&mut s, "links", &json!({"device": "phone"})).expect("links")[0]["id"], id);
        // `devices` and `info` name each device's links (#427).
        let devices = call(&mut s, "devices", &json!({"platform": "android"})).expect("devices");
        let phone = devices.as_array().expect("array").iter().find(|d| d["udid"] == "phone").expect("phone").clone();
        assert_eq!(
            phone["links"],
            json!([{"id": id, "kind": "headset-phone", "role": "phone", "state": "pending",
                    "peers": [{"platform": "android", "device": "visor", "role": "headset"}]}]),
            "{phone}"
        );
        let info = call(&mut s, "info", &json!({"device": "visor"})).expect("info");
        assert_eq!(info["device"]["links"][0]["id"], id, "{info}");
        assert_eq!(info["device"]["links"][0]["role"], "headset");

        // Two phones make no link: the new one is deleted again.
        let err = call(&mut s, "create", &json!({"platform": "android", "name": "phone2", "system_image": mobile, "companion": "phone"}))
            .expect_err("two phones");
        assert!(err.starts_with("created phone2 but linking it to `phone` failed: ") && err.ends_with("; it was deleted again"), "{err}");
        assert!(s.android.backend().device("phone2").is_err(), "deleted again");

        let gone = call(&mut s, "delete", &json!({"device": "visor"})).expect("delete");
        assert_eq!(gone["unlinked"], json!([id]), "{gone}");
        assert_eq!(call(&mut s, "links", &json!({"device": "phone"})).expect("links"), json!([]), "the phone's copy went too");
        assert_eq!(call(&mut s, "delete", &json!({"device": "phone"})).expect("delete"), Value::Null, "no links: as before");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn android_devices_are_created_listed_and_routed() {
        let (mut s, root) = android_session("route");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let fold =
            call(&mut s, "create", &json!({"platform": "android", "name": "fold", "system_image": mobile, "form_factor": "foldable"}))
                .expect("foldable");
        assert_eq!((fold["platform"].as_str(), fold["form_factor"].as_str()), (Some("android"), Some("foldable")));
        let wear = "system-images;android-34;android-wear;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "watch", "system_image": wear})).expect("watch");
        let err = call(&mut s, "create", &json!({"platform": "android", "name": "p", "system_image": mobile, "profile": "automobile"}));
        assert!(err.expect_err("iOS only").starts_with("`create` takes `profile` for iOS devices only"));
        let err = call(&mut s, "create", &json!({"platform": "android", "name": "t", "system_image": wear, "form_factor": "tablet"}));
        assert!(err.expect_err("tablet from Wear").contains("boots Wear OS · Watch devices, not tablet"));
        let err = call(&mut s, "create", &json!({"platform": "android", "name": "v", "system_image": mobile, "form_factor": "vision"}));
        assert!(err.expect_err("vision from a phone image").ends_with("boots Android · Phone devices, not vision"));

        let devices = call(&mut s, "devices", &json!({"platform": "android"})).expect("devices");
        let labels: Vec<(&str, &str)> = devices
            .as_array()
            .expect("array")
            .iter()
            .map(|d| (d["udid"].as_str().unwrap_or(""), d["sub_platform"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(labels, [("fold", "android"), ("watch", "wearos")]);
        // Android only: a macOS host lists its real Apple Watch simulators as watches too.
        let watches = call(&mut s, "devices", &json!({"form_factor": "watch", "platform": "android"})).expect("watches");
        assert_eq!(watches.as_array().map(Vec::len), Some(1));
        assert_eq!(call(&mut s, "devices", &json!({"booted": true, "platform": "android"})).expect("booted"), json!([]));
        let rts = call(&mut s, "runtimes", &json!({"platform": "android"})).expect("runtimes");
        assert_eq!(rts.as_array().map(Vec::len), Some(3));

        assert_eq!(call(&mut s, "screen", &json!({"device": "watch"})).expect("screen"), json!({"width": 454, "height": 454}));
        let info = call(&mut s, "info", &json!({"device": "fold"})).expect("info");
        assert_eq!(info["profile"]["fold"]["angle"], 180.0);
        let err = call(&mut s, "dynamic_island", &json!({"device": "watch"})).expect_err("iOS-only");
        assert_eq!(err, "`dynamic_island` isn't available on Android devices (it works on iOS)");
        let err = call(&mut s, "fold", &json!({"device": "watch", "posture": "closed"})).expect_err("not a foldable");
        assert!(err.starts_with("folding needs a device with Hinge; watch is Wear OS · Watch"), "{err}");
        assert_eq!(
            call(&mut s, "fold", &json!({"device": "fold", "posture": "ajar"})).expect_err("posture"),
            "unknown posture `ajar` (closed, half-opened, opened, flipped, tent)"
        );
        assert_eq!(call(&mut s, "rotate", &json!({"device": "fold"})).expect_err("stopped"), "fold isn't running; boot it first");
        let err = call(&mut s, "rotate", &json!({"device": "fold", "orientation": "portrait"})).expect_err("iOS-only orientation");
        assert!(err.contains("`orientation` is iOS-only"), "{err}");
        let err = call(&mut s, "tap", &json!({"device": "fold", "x": 1, "y": 1, "display": "carplay"})).expect_err("no head unit");
        assert_eq!(err, "no head unit is running for this device: start one with `car_start`");
        let err = call(&mut s, "carplay", &json!({"device": "fold", "on": true})).expect_err("iOS-only");
        assert_eq!(err, "`carplay` isn't available on Android devices (it works on iOS)");
        // `platform` keeps the lookup off the simulator service, whose first start on a fresh
        // runner can outlast the test (#110).
        let missing = json!({"device": "no-such-device", "platform": "android", "x": 1, "y": 1});
        assert_eq!(call(&mut s, "tap", &missing).expect_err("missing"), "no device matches `no-such-device` (searched the Android AVDs)");
        call(&mut s, "delete", &json!({"device": "watch"})).expect("delete");
        assert_eq!(call(&mut s, "devices", &json!({"platform": "android"})).expect("devices").as_array().map(Vec::len), Some(1));
        std::fs::remove_dir_all(root).ok();
    }

    /// #1396: a turn is stored under the UDID the window looks it up by, and only for a device that exists.
    #[test]
    fn scene_set_resolves_and_checks_the_device_it_turns() {
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, root) = short_android_session("scene");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        for name in ["a", "b"] {
            call(&mut s, "create", &json!({"platform": "android", "name": name, "system_image": mobile})).expect("create");
        }
        let android = s.android.backend().clone();
        let _a = sim_android::testing::fake_emulator(&android, "a");
        let before = crate::scene::snapshot();
        for bad in ["x1", "no-such-device", "0F0F0F0F-0000-4000-8000-000000000156"] {
            let e = call(&mut s, "scene_set", &json!({"device": bad, "flip": true, "platform": "android"})).expect_err("unknown");
            assert!(e.contains("no device matches"), "{bad}: {e}");
        }
        assert_eq!(crate::scene::snapshot(), before, "a refused call stores nothing");
        let set = call(&mut s, "scene_set", &json!({"device": "booted", "platform": "android", "flip": true, "spin": 1})).expect("booted");
        assert_eq!(set["devices"]["a"], json!({"flip": true, "spin": 1}), "`booted` is stored as the UDID it is");
        assert!(set["devices"].get("booted").is_none());
        let set = call(&mut s, "scene_set", &json!({"device": "b", "platform": "android", "flip": true})).expect("by name");
        assert_eq!(set["devices"]["b"]["flip"], true);
        call(&mut s, "scene_set", &json!({"reset": true})).expect("reset");
        std::fs::remove_dir_all(root).ok();
    }

    /// #156: a device's scene is described and rendered from the scene `scene_set` keeps, with no
    /// window and no running device.
    #[test]
    fn scene_describe_and_render_follow_the_scene_with_no_window() {
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, root) = short_android_session("scene-view");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "p", "system_image": mobile})).expect("create");
        call(&mut s, "scene_set", &json!({"reset": true, "view": "front"})).expect("front");
        let ask = json!({"device": "p", "platform": "android", "width": 320, "height": 200});
        let d = call(&mut s, "scene_describe", &ask).expect("describe");
        assert_eq!((d["device"].as_str(), d["platform"].as_str()), (Some("p"), Some("android")));
        assert_eq!(d["slot"], json!({"width": 320, "height": 200}));
        assert_eq!(d["camera"]["yaw"], 0.0);
        assert_eq!(d["finish"]["choice"], "default");
        assert_eq!(d["projection"]["view_proj"].as_array().map(Vec::len), Some(16));
        let corners = d["projection"]["screen_corners"].as_array().expect("the front view sees the screen");
        assert!(corners.iter().flat_map(|c| c.as_array().expect("x, y")).all(|v| v.as_f64().is_some()));
        // Turned over, the screen faces away.
        call(&mut s, "scene_set", &json!({"device": "p", "platform": "android", "flip": true})).expect("flip");
        let d = call(&mut s, "scene_describe", &ask).expect("describe");
        assert_eq!(d["turn"], json!({"flip": true, "spin": 0}));
        assert!(d["projection"]["screen_corners"].is_null());
        // A render: the slot's size, transparent round the body, dark glass with no running device.
        let mut render = ask.clone();
        render["transparent"] = json!(true);
        let r = call(&mut s, "scene_render", &render).expect("render");
        assert_eq!((r["width"].as_u64(), r["height"].as_u64(), r["frame"].as_bool()), (Some(320), Some(200), Some(false)));
        assert!(r["frame_error"].as_str().is_some_and(|e| !e.is_empty()), "{r}");
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode(r["png"].as_str().expect("png")).expect("base64");
        let f = sim_core::frame::decode_png(&png).expect("a PNG");
        assert_eq!((f.width, f.height, f.rgba[3]), (320, 200, 0), "a clear corner");
        assert!(f.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "the body covers some of it");
        // A phone has no hinge to draw, and a size past the limits is refused.
        let e = call(&mut s, "scene_describe", &json!({"device": "p", "platform": "android", "hinge": 90})).expect_err("no hinge");
        assert!(e.contains("doesn't fold"), "{e}");
        let e = call(&mut s, "scene_render", &json!({"device": "p", "platform": "android", "width": 1})).expect_err("too small");
        assert!(e.contains("`width`"), "{e}");
        call(&mut s, "scene_set", &json!({"reset": true})).expect("reset");
        std::fs::remove_dir_all(root).ok();
    }

    /// #156: a point of the scene's picture is located on a running foldable's tilted screen, and
    /// `scene_tap` taps the device at the pixel `scene_locate` names; a point off the screen, or
    /// on a screen turned away, taps nothing.
    #[test]
    fn scene_tap_taps_the_pixel_a_point_of_the_tilted_scene_lands_on() {
        use sim_android::testing::wait_for;
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, fake, root) = running_foldable("scenetap", false);
        *fake.fold_status.lock().expect("status") = Some(
            "angle: 180\r\nposture: opened (3)\r\nfolded: false\r\nvisible: 2208x1840+0+0\r\nsize: 2208x1840\r\npostures: 1,2,3".into(),
        );
        call(&mut s, "scene_set", &json!({"reset": true, "yaw": 30, "pitch": 15})).expect("tilt");
        let slot = json!({"device": "fold", "width": 640, "height": 400});
        let d = call(&mut s, "scene_describe", &slot).expect("describe");
        assert_eq!(d["placement"]["display"], "inner", "unfolded, the frame is on the inner screen");
        // A point inside the drawn screen: the middle of its corners.
        let corners: Vec<[f64; 2]> = d["projection"]["screen_corners"]
            .as_array()
            .expect("the tilted screen faces the eye")
            .iter()
            .map(|c| [c[0].as_f64().expect("x"), c[1].as_f64().expect("y")])
            .collect();
        let at = [0, 1].map(|k| corners.iter().map(|c| c[k]).sum::<f64>() / 4.0);
        let mut ask = slot.clone();
        (ask["x"], ask["y"]) = (json!(at[0]), json!(at[1]));
        let located = call(&mut s, "scene_locate", &ask).expect("locate");
        assert_eq!((located["on_screen"].as_bool(), located["screen"]["width"].as_u64()), (Some(true), Some(2208)), "{located}");
        let (x, y) = (located["x"].as_f64().expect("x"), located["y"].as_f64().expect("y"));
        assert!((0.0..2208.0).contains(&x) && (0.0..1840.0).contains(&y), "{located}");
        ask["hold_ms"] = json!(0);
        let tapped = call(&mut s, "scene_tap", &ask).expect("tap");
        assert_eq!(tapped, located, "the tap is where the point was located");
        let wire = wait_for(&fake.display, 2);
        for (line, phase) in wire.iter().zip(["down", "up"]) {
            let parts: Vec<&str> = line.split(' ').collect();
            let (wx, wy) = (parts[1].parse::<f64>().expect("x"), parts[2].parse::<f64>().expect("y"));
            assert!((wx - x).abs() <= 1.0 && (wy - y).abs() <= 1.0 && parts[3] == phase, "{line} vs ({x}, {y})");
        }
        // The slot's corner is the stage: located nowhere, and a tap there is refused.
        let off = json!({"device": "fold", "width": 640, "height": 400, "x": 1, "y": 1});
        assert_eq!(call(&mut s, "scene_locate", &off).expect("locate")["on_screen"], false);
        assert!(call(&mut s, "scene_tap", &off).expect_err("off the screen").contains("isn't on fold's drawn screen"));
        // Turned over, the screen faces away: the same point taps nothing.
        call(&mut s, "scene_set", &json!({"device": "fold", "flip": true})).expect("flip");
        assert!(call(&mut s, "scene_tap", &ask).expect_err("turned away").contains("turned away"));
        let outside = json!({"device": "fold", "width": 640, "height": 400, "x": 700, "y": 1});
        assert!(call(&mut s, "scene_locate", &outside).expect_err("outside").contains("outside the 640x400 slot"));
        assert_eq!(fake.display.lock().expect("lines").len(), 2, "nothing but the one tap reached the device");
        call(&mut s, "scene_set", &json!({"reset": true})).expect("reset");
        std::fs::remove_dir_all(root).ok();
    }

    /// #156: `scene_set {hinge}` is the hinge drag's path: the scene keeps the drawn angle, the
    /// device folds to it, and the scene's own methods draw it there; an angle past the body's
    /// range, or a hinge on a phone, is refused and stores nothing.
    #[test]
    fn scene_set_hinge_folds_the_device_and_draws_it_there() {
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, fake, root) = running_foldable("scenehinge", false);
        call(&mut s, "scene_set", &json!({"reset": true})).expect("reset");
        let set = call(&mut s, "scene_set", &json!({"device": "fold", "hinge": 120})).expect("hinge");
        assert_eq!(set["devices"]["fold"]["hinge"], 120.0, "{set}");
        assert_eq!(set["fold"]["angle"], 120.0, "the device folded to it: {set}");
        assert!(set.get("fold_error").is_none(), "{set}");
        assert!(fake.console.lock().expect("console").iter().any(|c| c.contains("120")), "{:?}", fake.console.lock());
        let ask = json!({"device": "fold", "width": 320, "height": 200});
        assert_eq!(call(&mut s, "scene_describe", &ask).expect("describe")["placement"]["hinge"], 120.0, "drawn where the scene says");
        let mut given = ask.clone();
        given["hinge"] = json!(150);
        assert_eq!(call(&mut s, "scene_describe", &given).expect("describe")["placement"]["hinge"], 150.0, "a call's own angle wins");
        // Past the body's range, or on a body with no hinge: refused, and the scene keeps 120.
        let before = crate::scene::snapshot();
        let e = call(&mut s, "scene_set", &json!({"device": "fold", "hinge": 300})).expect_err("past the range");
        assert!(e.contains("`hinge` for"), "{e}");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("create");
        let e = call(&mut s, "scene_set", &json!({"device": "phone", "hinge": 90})).expect_err("a phone");
        assert!(e.contains("doesn't fold"), "{e}");
        assert_eq!(crate::scene::snapshot(), before, "nothing stored");
        // A device that isn't running keeps the drawn angle, and says why it didn't fold.
        call(&mut s, "create", &json!({"platform": "android", "name": "off", "system_image": mobile, "device": "pixel_fold"}))
            .expect("create");
        let set = call(&mut s, "scene_set", &json!({"device": "off", "hinge": 90})).expect("stored");
        assert_eq!(set["devices"]["off"]["hinge"], 90.0);
        assert!(set["fold_error"].as_str().is_some_and(|e| !e.is_empty()) && set.get("fold").is_none(), "{set}");
        call(&mut s, "scene_set", &json!({"reset": true})).expect("reset");
        std::fs::remove_dir_all(root).ok();
    }

    /// #1396: an iOS device named by `booted` or its name is stored as its UDID.
    #[test]
    fn a_simulator_is_picked_by_udid_name_or_booted() {
        let sim = |udid: &str, name: &str, state: &str| -> DeviceInfo {
            serde_json::from_value(json!({"udid": udid, "name": name, "state": state, "runtime_id": "r", "device_type_id": "t",
                "available": true, "platform": "ios", "form_factor": null, "sub_platform": null}))
            .expect("device")
        };
        let all = [sim("U-1", "iPhone 16", "Shutdown"), sim("U-2", "iPad", "Booted")];
        assert_eq!(pick_simulator(&all, "booted"), Ok("U-2".into()));
        assert_eq!(pick_simulator(&all, "iPhone 16"), Ok("U-1".into()));
        assert_eq!(pick_simulator(&all, "u-1"), Ok("U-1".into()));
        assert_eq!(pick_simulator(&all, "nope"), Err("no device matches `nope`".into()));
        assert!(pick_simulator(&[all[0].clone(), sim("U-3", "iPhone 16", "Shutdown")], "iPhone 16").expect_err("two").contains("several"));
    }

    /// Where there are no simulators (Linux: `ios_unavailable`), an iOS-only query is an honest "no device".
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn scene_set_on_a_host_without_simulators_says_no_device_matches() {
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = Session::default();
        let before = crate::scene::snapshot();
        for q in ["booted", "iPhone 16"] {
            let e = call(&mut s, "scene_set", &json!({"device": q, "platform": "ios", "flip": true})).expect_err("none");
            assert_eq!(e, format!("no device matches `{q}` (searched the iOS default device set)"));
        }
        assert_eq!(crate::scene::snapshot(), before);
    }

    #[test]
    fn booted_resolves_among_android_devices_by_what_runs() {
        let (mut s, root) = short_android_session("booted");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        for name in ["a", "b", "c"] {
            call(&mut s, "create", &json!({"platform": "android", "name": name, "system_image": mobile})).expect("create");
        }
        let booted = json!({"device": "booted", "platform": "android"});
        assert_eq!(resolve(&mut s, &booted), Err("no device matches `booted`".into()), "AVDs exist, none runs");
        let android = s.android.backend().clone();
        let _a = sim_android::testing::fake_emulator(&android, "a");
        assert_eq!(resolve(&mut s, &booted), Ok((Platform::Android, "a".into())));
        assert_eq!(resolve(&mut s, &json!({"device": "c", "platform": "android"})), Ok((Platform::Android, "c".into())));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_simulator_udid_is_routed_without_listing_either_platform() {
        let (mut s, root) = android_session("udid");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("phone");
        // With an AVD around, a name is resolved across both platforms; a UDID goes straight to
        // the iOS backend, which looks it up (here it would find none: the routing is the test).
        let udid = "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000";
        assert_eq!(resolve(&mut s, &json!({"device": udid})), Ok((Platform::Ios, udid.to_owned())));
        // An AVD whose name has a UDID's shape is still that AVD, and `platform` still decides.
        let avd = "1111aaaa-bbbb-cccc-dddd-eeeeffff1111";
        call(&mut s, "create", &json!({"platform": "android", "name": avd, "system_image": mobile})).expect("uuid-named avd");
        assert_eq!(resolve(&mut s, &json!({"device": avd})), Ok((Platform::Android, avd.to_owned())));
        assert!(resolve(&mut s, &json!({"device": udid, "platform": "android"})).is_err(), "no such AVD");
        // A mistyped UDID with AVDs around says "no device matches", not a platform mismatch.
        let missing = format!("no device matches `{udid}` (searched the iOS default device set and the Android AVDs)");
        let err = call(&mut s, "boot_many", &json!({"devices": ["phone", udid]})).expect_err("mixed");
        assert_eq!(err, missing);
        let err = call(&mut s, "boot_many", &json!({"devices": [udid, "phone"]})).expect_err("mixed");
        assert_eq!(err, missing);
        assert_eq!(call(&mut s, "xr", &json!({"device": udid})).expect_err("no such device"), missing);
        assert_eq!(call(&mut s, "console", &json!({"device": udid})).expect_err("no such device"), missing);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn running_android_devices_are_driven_through_every_method() {
        use base64::Engine;
        use sim_android::testing::{fake_emulator, wait_for};
        use sim_core::form_factor::FormFactor;
        // Under /tmp, not $TMPDIR: the fake display socket's path must fit a unix socket address
        // (104 bytes on macOS).
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-live-{}", std::process::id()));
        let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sdk).expect("image dir");
        std::fs::write(sdk.join("system.img"), b"s").expect("system.img");
        std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("create");
        let fake = fake_emulator(&android, "fold");
        let mut s = Session::with_android(android);
        let ok = |s: &mut Session, method: &str, params: Value| call(s, method, &params).unwrap_or_else(|e| panic!("{method}: {e}"));

        ok(&mut s, "tap", json!({"device": "fold", "x": 10, "y": 20}));
        ok(&mut s, "touch", json!({"device": "fold", "x": 5, "y": 6, "phase": "down"}));
        ok(&mut s, "button", json!({"device": "fold", "button": "home"}));
        ok(&mut s, "key", json!({"device": "fold", "usage": 0x28}));
        ok(&mut s, "location", json!({"device": "fold", "latitude": 37.5, "longitude": -122.25}));
        assert_eq!(ok(&mut s, "rotate", json!({"device": "fold"})), json!({"rotation": null}), "no adb: the guest's turn is unknown");
        assert_eq!(ok(&mut s, "fold", json!({"device": "fold", "posture": "half-opened"}))["posture"], "half-opened");
        assert_eq!(ok(&mut s, "fold", json!({"device": "fold", "angle": 170}))["angle"], 170.0);
        assert_eq!(ok(&mut s, "console", json!({"device": "fold", "command": "ping"})), json!(["I am alive!"]));
        assert_eq!(ok(&mut s, "console", json!({"device": "fold", "commands": ["frames", "ping"]})), json!(["3", "I am alive!"]));
        assert_eq!(call(&mut s, "console", &json!({"device": "fold"})).expect_err("no command"), "give `command` or `commands`");

        let shot = ok(&mut s, "screenshot", json!({"device": "fold"}));
        assert_eq!((shot["width"].as_u64(), shot["height"].as_u64()), (Some(2), Some(1)));
        let png = base64::engine::general_purpose::STANDARD.decode(shot["png"].as_str().expect("png")).expect("base64");
        assert_eq!(sim_core::frame::png_size(&png), Some((2, 1)), "the emulator's PNG, passed through");
        let path = root.join("shot.png");
        let saved = ok(&mut s, "screenshot", json!({"device": "fold", "path": path.to_str()}));
        assert_eq!(saved["width"], 2);
        assert!(std::fs::read(&path).expect("written by the emulator").starts_with(b"\x89PNG"));

        let console = wait_for(&fake.console, 13);
        for want in
            ["event send EV_KEY:KEY_HOME:1", "event send EV_KEY:KEY_HOME:0", "event send EV_KEY:28:1", "geo fix -122.25 37.5", "rotate"]
        {
            assert!(console.iter().any(|l| l == want), "{want} not in {console:?}");
        }
        assert!(console.iter().any(|l| l.starts_with("sensor set hinge-angle0 ")), "{console:?}");
        assert!(console.iter().any(|l| l == "posture 2") && console.iter().any(|l| l == "fold status"), "postures as stock: {console:?}");
        assert_eq!(wait_for(&fake.display, 3)[..3], ["touch 10 20 down", "touch 10 20 up", "touch 5 6 down"]);

        // Form-factor checks happen before anything reaches the emulator.
        let err = |s: &mut Session, method: &str, params: Value| call(s, method, &params).expect_err(method);
        // `type` with `mode: keys` on text with no US key fails before `clear` empties the field (#1120).
        let before = fake.console.lock().expect("console").len();
        let refused = err(&mut s, "type", json!({"device": "fold", "text": "a\u{e9}", "mode": "keys", "clear": true}));
        assert!(refused.contains("no key for"), "{refused}");
        assert!(err(&mut s, "type", json!({"device": "fold", "text": "a", "mode": "ime"})).contains("keys, paste or auto"));
        assert_eq!(fake.console.lock().expect("console").len(), before, "nothing reached the emulator");
        assert!(err(&mut s, "rotary", json!({"device": "fold", "ticks": 1})).starts_with("rotary input needs a device with Rotary"));
        assert!(err(&mut s, "vehicle", json!({"device": "fold"})).contains("vehicle HAL"));
        assert!(err(&mut s, "touchpad", json!({"device": "fold", "x": 1, "y": 1})).contains("no touchpad"));
        assert_eq!(err(&mut s, "rotary", json!({"device": "fold"})), "missing number parameter `ticks`");
        assert_eq!(err(&mut s, "key", json!({"device": "fold"})), "missing number parameter `usage`");
        assert!(err(&mut s, "fold", json!({"device": "fold"})).starts_with("give `folded`"));
        assert!(err(&mut s, "fold", json!({"device": "fold", "folded": null})).starts_with("give `folded`"), "null is absent");
        assert_eq!(err(&mut s, "fold", json!({"device": "fold", "folded": "yes"})), "`folded` must be true or false, not \"yes\"");
        assert!(err(&mut s, "rotate", json!({"device": "fold", "orientation": "portrait"})).contains("iOS-only"));
        std::fs::remove_dir_all(root).ok();
    }

    /// One running Pixel Fold AVD named `fold` on a fake emulator (stock's or simee's), under /tmp
    /// (the fake display socket's path must fit a unix socket address).
    fn running_foldable(tag: &str, stock: bool) -> (Session, sim_android::testing::FakeEmulator, std::path::PathBuf) {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-{tag}-{}", std::process::id()));
        let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sdk).expect("image dir");
        std::fs::write(sdk.join("system.img"), b"s").expect("system.img");
        std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android.create_device("fold", "system-images;android-36;google_apis;arm64-v8a", None, Some("pixel_fold"), None).expect("create");
        let fake = match stock {
            true => sim_android::testing::fake_stock_emulator(&android, "fold"),
            false => sim_android::testing::fake_emulator(&android, "fold"),
        };
        (Session::with_android(android), fake, root)
    }

    #[test]
    fn a_stock_run_foldable_folds_without_simees_status() {
        let (mut s, fake, root) = running_foldable("stockfold", true);
        let fold = |s: &mut Session, p: Value| call(s, "fold", &p);
        // Stock refuses simee's `fold status` (`KO: Usage: "fold"`): the answer is what was asked.
        assert_eq!(fold(&mut s, json!({"device": "fold", "folded": true})), Ok(json!({"folded": true})));
        assert_eq!(fold(&mut s, json!({"device": "fold", "posture": "opened"})).expect("posture")["posture"], "opened");
        assert_eq!(fold(&mut s, json!({"device": "fold", "angle": 90})).expect("angle")["angle"], 90.0);
        let console = sim_android::testing::wait_for(&fake.console, 3);
        assert_eq!(console, ["fold", "posture 3", "sensor set hinge-angle0 90"], "stock's own commands only");
        assert_eq!(call(&mut s, "screen", &json!({"device": "fold"})), Ok(json!({"width": 2208, "height": 1840})));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_folded_foldable_takes_points_in_the_guests_layout() {
        use sim_android::testing::wait_for;
        let (mut s, fake, root) = running_foldable("folded", false);
        let ok = |s: &mut Session, method: &str, params: Value| call(s, method, &params).unwrap_or_else(|e| panic!("{method}: {e}"));
        // Unfolded (simee's status: the whole screen), points pass through.
        *fake.fold_status.lock().expect("status") = Some(
            "angle: 180\r\nposture: opened (3)\r\nfolded: false\r\nvisible: 2208x1840+0+0\r\nsize: 2208x1840\r\npostures: 1,2,3".into(),
        );
        assert_eq!(ok(&mut s, "screen", json!({"device": "fold"})), json!({"width": 2208, "height": 1840}));
        ok(&mut s, "touch", json!({"device": "fold", "x": 1000, "y": 1000, "phase": "down"}));
        assert_eq!(wait_for(&fake.display, 1), ["touch 1000 1000 down"]);
        // Folded, the guest lays out for the outer screen (uiautomator's bounds) while the frames
        // and the display socket's touches are its 949x1840 region of the scanout.
        *fake.fold_status.lock().expect("status") =
            Some("angle: 0\r\nposture: closed (1)\r\nfolded: true\r\nvisible: 949x1840+629+0\r\nsize: 1080x2092\r\npostures: 1,2,3".into());
        assert_eq!(ok(&mut s, "screen", json!({"device": "fold"})), json!({"width": 1080, "height": 2092}));
        ok(&mut s, "tap", json!({"device": "fold", "x": 1080, "y": 2092, "hold_ms": 0}));
        ok(&mut s, "touch", json!({"device": "fold", "x": 540, "y": 1046, "phase": "up"}));
        assert_eq!(
            wait_for(&fake.display, 4)[1..],
            ["touch 949 1840 down", "touch 949 1840 up", "touch 474 920 up"],
            "whole pixels on the wire"
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// Per-call cost of a device method among many AVDs (the API resolves `device` on every call).
    ///     cargo test --release -p simee-api api_call_latency -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn api_call_latency() {
        use sim_android::testing::fake_emulator;
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-bench-{}", std::process::id()));
        let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sdk).expect("image dir");
        std::fs::write(sdk.join("system.img"), b"s").expect("system.img");
        std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        for i in 0..20 {
            android.create(&format!("avd{i:02}"), "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        let _fake = fake_emulator(&android, "avd07");
        let mut s = Session::with_android(android);
        let n = 200;
        for (method, params) in
            [("screen", json!({"device": "avd07"})), ("touch", json!({"device": "avd07", "x": 1, "y": 2, "phase": "down"}))]
        {
            let start = std::time::Instant::now();
            for _ in 0..n {
                call(&mut s, method, &params).expect(method);
            }
            println!("api {method:<6}: {:.3} ms per call (20 AVDs)", start.elapsed().as_secs_f64() * 1000.0 / f64::from(n));
        }
        std::fs::remove_dir_all(root).ok();
    }

    /// An `adb` in the session's SDK that says every device has booted (no real adb runs).
    fn fake_adb(root: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        let dir = root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        let adb = dir.join("adb");
        std::fs::write(&adb, "#!/bin/sh\necho 1\n").expect("adb");
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn boot_many_clone_settle_and_profile_work_on_both_platforms() {
        let (mut s, root) = android_session("boot-many");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        // A listing resolves no device (it resolved the default `booted`, which fails with two booted).
        assert!(call(&mut s, "device_types", &Value::Null).is_ok_and(|t| t.is_array()));
        // Android's hardware is listed with or without a platform; asked for iOS, none.
        let android = call(&mut s, "device_types", &json!({"platform": "android"})).expect("android types");
        assert!(android.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|t| t["platform"] == "android")), "{android}");
        let ios = call(&mut s, "device_types", &json!({"platform": "ios"})).expect("ios types");
        assert!(ios.as_array().is_some_and(|a| a.iter().all(|t| t["platform"] == "ios")), "{ios}");
        let help = call(&mut s, "help", &Value::Null).expect("help");
        let row = |m: &str| help.as_array().and_then(|a| a.iter().find(|x| x["method"] == m)).cloned().expect(m);
        for m in ["boot_many", "clone", "settle", "profile", "device_types"] {
            assert_eq!(row(m)["platforms"], json!(["android", "ios"]), "{m}");
        }
        // Both need a running device.
        let err = call(&mut s, "settle", &json!({"device": "pixel"})).expect_err("not booted");
        assert_eq!(err, "pixel isn't booted");
        let err = call(&mut s, "profile", &json!({"device": "pixel", "name": "slim"})).expect_err("not booted");
        assert_eq!(err, "pixel isn't booted");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn android_boot_many_checks_its_parameters_before_starting_anything() {
        let (mut s, root) = android_session("boot-many-params");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let many = |extra: Value| {
            let mut p = json!({"devices": ["pixel"]});
            p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            p
        };
        for (extra, want) in [
            (
                json!({"settle": true}),
                "`boot_many` takes `settle` for iOS devices only (an Android boot waits for sys.boot_completed; call `settle` after it",
            ),
            (
                json!({"profile": "slim"}),
                "`boot_many` takes `profile` for iOS devices only (on Android, call `profile` on the booted device)",
            ),
            (json!({"env": {"A": "1"}}), "`boot_many` takes `env` for iOS devices only"),
            (json!({"park_spare": 1}), "`boot_many` takes `park_spare` for iOS devices only"),
            (json!({"concurrency": 0}), "concurrency must be at least 1"),
            (json!({"first_port": 80}), "first_port must be a console port from "),
        ] {
            let err = call(&mut s, "boot_many", &many(extra.clone())).expect_err("refused");
            assert!(err.starts_with(want), "{extra}: {err}");
        }
        // An unknown name with no `platform` would list every simulator too, and the simulator
        // service's first start on a fresh runner can outlast the test (#110).
        let err = call(&mut s, "boot_many", &json!({"devices": ["pixel", "nope"], "platform": "android"})).expect_err("unknown");
        assert_eq!(err, "no device matches `nope` (searched the Android AVDs)");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "settle": true})).expect_err("iOS-only parameter");
        assert!(err.starts_with("`boot` takes `settle` for iOS devices only"), "{err}");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "profile": "slim"})).expect_err("iOS-only parameter");
        assert!(err.starts_with("`boot` takes `profile` for iOS devices only"), "{err}");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "audio": "yes"})).expect_err("not a boolean");
        assert!(err.starts_with("`audio` must be true or false"), "{err}");
        let boot = METHODS.iter().find(|m| m.0 == "boot").expect("boot");
        assert!(boot.1.contains("Android: audio?(false)"), "{}", boot.1);
        // Parking is a simulator's (an emulator's guest clock would jump).
        for m in ["park", "unpark"] {
            let err = call(&mut s, m, &json!({"device": "pixel"})).expect_err("iOS only");
            assert!(err.starts_with(&format!("`{m}` isn't available on Android devices")), "{err}");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn an_unparked_result_says_so_and_a_listing_says_whether_each_simulator_is_parked() {
        assert_eq!(with_flag(Value::Null, "unparked", true), json!({"unparked": true}));
        assert_eq!(with_flag(json!({"pid": 7}), "unparked", true), json!({"pid": 7, "unparked": true}));
        assert_eq!(with_flag(json!(["a"]), "unparked", true), json!(["a"]), "a list has nowhere to say it");
        // A read left parked says so in an object, and leaves nothing as nothing.
        assert_eq!(with_flag(json!({"device": {}}), "parked", false), json!({"device": {}, "parked": true}));
        assert_eq!(with_flag(Value::Null, "parked", false), Value::Null);
        // The passive marker is taken off before the method sees its parameters.
        let marked = json!({"device": "X", crate::PASSIVE: true});
        let (rest, passive) = take_passive(&marked);
        assert!(passive && rest.get(crate::PASSIVE).is_none() && rest["device"] == "X");
        let plain = json!({"device": "X"});
        let (rest, passive) = take_passive(&plain);
        assert!(!passive && matches!(rest, std::borrow::Cow::Borrowed(_)));
        let mut entry = json!({"udid": "U"});
        put_parked(&mut entry, Some((true, Some(1_795_000_000))));
        assert_eq!(entry, json!({"udid": "U", "parked": true, "parked_since": "2026-11-18T11:06:40Z"}));
        put_parked(&mut entry, None);
        assert_eq!((&entry["parked"], &entry["parked_since"]), (&json!(false), &Value::Null));
        // Not a device method, or none parked: a call is routed as before, with no unpark.
        let mut s = Session::default();
        assert_eq!(ensure_unparked(&mut s, "help", &json!({}), false), Ok(Prior::Untouched));
        assert_eq!(ensure_unparked(&mut s, "stream_stop", &json!({"stream_id": "s1"}), false), Ok(Prior::Untouched));
        for m in ["park", "unpark"] {
            assert_eq!(platforms(m), [Platform::Ios]);
            let schema = crate::input_schema(m).expect(m);
            assert!(schema["properties"]["set"].is_object(), "{m} takes the device set");
        }
    }

    #[test]
    fn android_boot_many_reports_each_device_like_ios() {
        use sim_android::testing::fake_emulator;
        let (mut s, root) = short_android_session("bm-run");
        fake_adb(&root);
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        // Running already: boot_many waits for it (console and adb answer) and starts nothing.
        let _fake = fake_emulator(s.android.backend(), "pixel");
        let r = call(&mut s, "boot_many", &json!({"devices": ["pixel"], "concurrency": 2, "timeout_s": 20})).expect("boot_many");
        assert_eq!((r["concurrency"].as_u64(), r["failed"].as_u64(), r["unsettled"].as_u64()), (Some(2), Some(0), Some(0)), "{r}");
        let d = &r["devices"][0];
        assert_eq!(d["device"], "pixel");
        let port = d["console_port"].as_u64().expect("port");
        assert_eq!(d["serial"], json!(format!("emulator-{port}")));
        assert!(d["boot_s"].as_f64().is_some_and(|s| s < 20.0), "{d}");
        assert!(d.get("error").is_none());
        std::fs::remove_dir_all(root).ok();
    }

    /// #1495: a device `boot_many` booted is recorded as used now, in the session's state dir, and
    /// `storage` takes that as its last use; with no state dir named, nothing is written.
    #[test]
    fn booted_devices_are_recorded_for_storage() {
        use sim_android::testing::fake_emulator;
        let (mut s, root) = short_android_session("bm-used");
        fake_adb(&root);
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let _fake = fake_emulator(s.android.backend(), "pixel");
        let boot = json!({"devices": ["pixel"], "timeout_s": 20});
        call(&mut s, "boot_many", &boot).expect("boot_many without a state dir");
        assert!(!root.join("state").exists(), "no state dir named: nothing recorded");

        s.fake_state_dir = Some(root.join("state"));
        s.fake_processes = Some(Some(Vec::new()));
        let unix = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let start = unix();
        call(&mut s, "boot_many", &boot).expect("boot_many");
        let record = root.join("state/storage/booted.json");
        let booted = sim_core::storage::parse_booted(&std::fs::read_to_string(&record).expect("the boot record")).expect("parses");
        let at = booted.get("android:pixel").copied().expect("pixel recorded");
        assert!((start..=unix()).contains(&at), "recorded at the boot: {at}");
        // A boot later than the AVD's own files (which the fake emulator touched just now) is its
        // last use; one in the same second leaves the tool's record.
        let at = at + 3600;
        std::fs::write(&record, json!({"android:pixel": at}).to_string()).expect("write");
        let listed = call(&mut s, "storage", &json!({"platform": "android", "kinds": ["device"], "sizes": false})).expect("storage");
        let pixel = listed["items"].as_array().expect("items").iter().find(|i| i["id"] == "pixel").expect("pixel listed").clone();
        assert_eq!((pixel["last_used_unix"].as_u64(), pixel["last_used_from"].as_str()), (Some(at), Some("simee")), "{pixel:#}");

        // A record that doesn't parse costs only the last use: storage answers, and says so.
        std::fs::write(root.join("state/storage/booted.json"), "{broken").expect("write");
        let listed = call(&mut s, "storage", &json!({"platform": "android", "kinds": ["device"], "sizes": false})).expect("storage");
        let notes = listed["notes"].to_string();
        assert!(notes.contains("boot record couldn't be read"), "{notes}");
        std::fs::remove_dir_all(root).ok();
    }

    /// A host with `total_gib` of memory, 59% free, 16 CPUs at load 2, and its verdict (thermal
    /// `serious` holds it).
    pub(crate) fn fake_host(total_gib: u64, thermal: Option<sim_host::ThermalState>) -> HostState {
        use sim_host::{Level, MemReading, Reading, Thresholds, decide};
        let reading = Reading {
            load1: Some(2.0),
            cpus: 16,
            mem: Some(MemReading { available_bytes: None, level: Level::Normal }),
            thermal,
            power: None,
        };
        HostState {
            cpus: 16,
            load1: Some(2.0),
            memory_total_bytes: Some(total_gib << 30),
            memory_available_bytes: None,
            memory_free_pct: Some(59.0),
            now: decide(&reading, &Thresholds::default()),
            basis: None,
        }
    }

    const SERIOUS: Option<sim_host::ThermalState> = Some(sim_host::ThermalState::Serious);

    /// A session on an SDK and AVD home under `dir` holding an AVD `pixel`, on a host whose
    /// thermal state holds every boot: a `boot` with `admission: "wait"` waits until canceled
    /// (`shutdown`'s server child, which makes one per connection on the same files).
    pub(crate) fn held_android_session(dir: &std::path::Path) -> Session {
        let (mut s, root) = android_session_in(dir, "held");
        fake_adb(&root);
        s.fake_host = Some(fake_host(64, SERIOUS));
        if !root.join("avd/pixel.ini").exists() {
            let mobile = "system-images;android-36;google_apis;arm64-v8a";
            call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        }
        s
    }

    #[test]
    fn admission_check_predicts_what_new_devices_cost() {
        let mut s = Session { fake_host: Some(fake_host(64, None)), ..Session::default() };
        let a = call(&mut s, "admission_check", &json!({"platform": "android", "count": 3})).expect("check");
        assert_eq!(a["verdict"], "admit", "{a}");
        let p = &a["predicted"];
        assert_eq!(
            (p["subject"].as_str(), p["devices"].as_u64(), p["admissible"].as_u64()),
            (Some("3 more Android phone devices"), Some(3), Some(3))
        );
        assert_eq!(p["costs"][0]["count"], 3);
        assert_eq!(p["boot_memory_bytes"], 3 * 3_764_000_000u64);
        assert_eq!(p["memory_used_pct"], json!({"now": 41.0, "after": 57.4}));
        assert!(
            a["reasons"][0].as_str().is_some_and(|r| r.starts_with("3 more Android phone devices would take memory used from 41% to 57%"))
        );
        // Twelve phones overfill a 64 GiB host (107% used, a load of 32 against 24): the first 8 fit.
        let full = call(&mut s, "admission_check", &json!({"platform": "android", "count": 12})).expect("check");
        assert_eq!((full["verdict"].as_str(), full["predicted"]["admissible"].as_u64()), (Some("backoff"), Some(8)), "{full}");
        let watch = call(&mut s, "admission_check", &json!({"platform": "ios", "form_factor": "watch"})).expect("watch");
        assert!(watch["predicted"]["costs"][0]["source"].as_str().is_some_and(|x| x.contains("a watch isn't measured yet")), "{watch}");
        // The parameters are checked.
        let mut refused = |p: Value| call(&mut s, "admission_check", &p).expect_err("refused");
        assert_eq!(refused(json!({})), "give `platform`: ios or android");
        assert_eq!(refused(json!({"platform": "android", "count": 0})), "count must be a whole number from 1 to 1000");
        assert!(refused(json!({"platform": "android", "form_factor": "toaster"})).starts_with("unknown form factor `toaster`"));
        if let Some((f, pl, _)) = matrix().into_iter().find(|(_, _, k)| k.is_err()) {
            assert!(!refused(json!({"platform": pl, "form_factor": f})).is_empty());
        }
        // On the real host: a verdict and its reasons, whatever the host's state.
        let real = call(&mut Session::default(), "admission_check", &json!({"platform": "ios"})).expect("real host");
        assert!(matches!(real["verdict"].as_str(), Some("admit" | "hold" | "backoff")) && real["reasons"][0].is_string(), "{real}");
    }

    #[test]
    fn the_admission_modes() {
        use sim_host::admission::seed;
        let judged = |total_gib, thermal| {
            admit(&fake_host(total_gib, thermal), &[Item { platform: Platform::Android, form_factor: None }], 1, seed, &Limits::default())
        };
        let (admits, holds) = (judged(64, None), judged(64, SERIOUS));
        assert_eq!((admits.verdict, holds.verdict), (Verdict::Admit, Verdict::Hold));
        for mode in [Mode::Ignore, Mode::Wait] {
            assert_eq!((gate(mode, &admits), gate(mode, &holds)), (Ok(()), Ok(())), "{mode:?} never refuses");
        }
        assert_eq!(gate(Mode::Refuse, &admits), Ok(()));
        let err = gate(Mode::Refuse, &holds).expect_err("refused");
        assert!(
            err.starts_with("admission hold: thermal: ") && err.ends_with("(nothing was done; admission \"ignore\" goes ahead anyway)"),
            "{err}"
        );
        let mode = |m: &str, p: Value| admission_mode(m, &p);
        assert_eq!(mode("boot", json!({})), Ok(Mode::Ignore));
        assert_eq!(mode("boot_many", json!({"admission": "wait"})), Ok(Mode::Wait));
        assert_eq!(mode("clone", json!({"admission": "refuse"})), Ok(Mode::Refuse));
        assert_eq!(
            mode("create", json!({"admission": "wait"})),
            Err("`create` takes admission ignore or refuse; wait paces boots (`boot`, `boot_many`)".into())
        );
        assert_eq!(mode("boot", json!({"admission": "later"})), Err("unknown admission `later` (ignore, refuse or wait)".into()));
        assert_eq!(mode("boot", json!({"admission": true})), Err("admission must be ignore, refuse or wait, not true".into()));
        assert_eq!(wait_options(&json!({})).map(|w| w.timeout), Ok(Wait::DEFAULT_TIMEOUT));
        assert_eq!(wait_options(&json!({"admission_timeout_s": 7})).map(|w| w.timeout), Ok(Duration::from_secs(7)));
    }

    #[test]
    fn create_and_clone_return_admission_and_refuse_creates_nothing() {
        let (mut s, root) = short_android_session("adm-create");
        s.fake_host = Some(fake_host(64, SERIOUS));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let create = |extra: Value| {
            let mut p = json!({"platform": "android", "name": "fold", "system_image": mobile, "form_factor": "foldable"});
            p.as_object_mut().expect("object").extend(extra.as_object().cloned().unwrap_or_default());
            p
        };
        let err = call(&mut s, "create", &create(json!({"admission": "refuse"}))).expect_err("refused");
        assert!(err.starts_with("admission hold: thermal: "), "{err}");
        assert!(s.android.devices().is_empty(), "a refusal creates nothing");
        assert!(call(&mut s, "create", &create(json!({"admission": "wait"}))).is_err());
        // Ignore (the default) creates it and says what booting it would do.
        let d = call(&mut s, "create", &create(json!({}))).expect("created");
        assert_eq!((d["udid"].as_str(), d["form_factor"].as_str()), (Some("fold"), Some("foldable")));
        let a = &d["admission"];
        assert_eq!((a["verdict"].as_str(), a["predicted"]["costs"][0]["form_factor"].as_str()), (Some("hold"), Some("foldable")), "{a}");
        assert!(a["reasons"][0].as_str().is_some_and(|r| r.starts_with("thermal: ")), "{a}");
        // Clone judges the template's kind before it copies anything.
        let err = call(&mut s, "clone", &json!({"device": "fold", "name": "copy", "admission": "refuse"})).expect_err("refused");
        assert!(err.starts_with("admission hold: "), "{err}");
        s.fake_host = Some(fake_host(64, None));
        let err = call(&mut s, "clone", &json!({"device": "fold", "name": "copy", "admission": "refuse"})).expect_err("never booted");
        assert_eq!(err, "fold has no simee user data yet (boot it once with emu, then stop it)", "admitted: the clone itself answers");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn boot_and_boot_many_refuse_or_wait_on_a_busy_host() {
        use sim_android::testing::fake_emulator;
        let (mut s, root) = short_android_session("adm-boot");
        fake_adb(&root);
        s.fake_host = Some(fake_host(64, SERIOUS));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let many = |extra: Value| {
            let mut p = json!({"devices": ["pixel"], "timeout_s": 20});
            p.as_object_mut().expect("object").extend(extra.as_object().cloned().unwrap_or_default());
            p
        };
        let err = call(&mut s, "boot_many", &many(json!({"admission": "refuse"}))).expect_err("refused");
        assert!(err.starts_with("admission hold: thermal: "), "{err}");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "admission": "refuse"})).expect_err("refused");
        assert!(err.starts_with("admission hold: "), "{err}");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "admission": "wait", "admission_timeout_s": 0})).expect_err("timed out");
        assert!(err.starts_with("admission: the host didn't admit the boot within 0 s (hold: thermal: "), "{err}");
        // Waiting past the timeout starts nothing and says so per device.
        let r = call(&mut s, "boot_many", &many(json!({"admission": "wait", "admission_timeout_s": 0}))).expect("paced");
        assert_eq!((r["failed"].as_u64(), r["pacing"]["timed_out"].as_bool()), (Some(1), Some(true)), "{r}");
        let e = r["devices"][0]["error"].as_str().expect("error");
        assert!(e.starts_with("not started: the host didn't admit it within 0 s of waiting (hold: thermal: "), "{e}");
        assert_eq!(r["pacing"]["steps"][0]["started"], 0);
        assert!(s.android.backend().device("pixel").expect("pixel").running.is_none(), "nothing was started");
        // A device that runs already costs nothing: admitted on the same busy host, at once.
        let _fake = fake_emulator(s.android.backend(), "pixel");
        let r = call(&mut s, "boot_many", &many(json!({"admission": "wait"}))).expect("running");
        assert_eq!((r["failed"].as_u64(), r["admission"]["verdict"].as_str()), (Some(0), Some("admit")), "{r}");
        assert_eq!((r["pacing"]["steps"][0]["started"].as_u64(), r["pacing"]["waited_s"].as_f64()), (Some(1), Some(0.0)), "{r}");
        assert_eq!(r["devices"][0]["device"], "pixel");
        let b = call(&mut s, "boot", &json!({"device": "pixel", "timeout_s": 20, "admission": "refuse"})).expect("running");
        assert_eq!((b["admission"]["verdict"].as_str(), b["admission"]["predicted"]["devices"].as_u64()), (Some("admit"), Some(0)), "{b}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn boot_companions_are_refused_or_waited_on_as_one_group() {
        use sim_android::testing::fake_emulator;
        let (mut s, root) = short_android_session("adm-comp");
        fake_adb(&root);
        s.fake_host = Some(fake_host(64, SERIOUS));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "other", "system_image": xr})).expect("headset");
        call(&mut s, "link", &json!({"devices": ["other", "pixel"], "ports": {"other": [8080]}})).expect("linked");
        // `pixel` runs already (it costs nothing); the group's one device to start is held, so the call is refused.
        let _fake = fake_emulator(s.android.backend(), "pixel");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "companions": true, "timeout_s": 20, "admission": "refuse"}))
            .expect_err("the group is refused");
        assert!(err.starts_with("admission hold: "), "{err}");
        assert!(s.android.backend().device("other").expect("other").running.is_none(), "nothing was started");
        // A wait that times out waits for the whole group, and starts none of it.
        let err = call(&mut s, "boot", &json!({"device": "pixel", "companions": true, "admission": "wait", "admission_timeout_s": 0}))
            .expect_err("timed out");
        assert!(err.starts_with("admission: the host didn't admit pixel and the devices linked to it within 0 s"), "{err}");
        assert!(err.ends_with("nothing was booted"), "{err}");
        // Pin: `ignore` judges nothing up front; the companion's own boot is what fails here (no emulator to run).
        let r = call(&mut s, "boot", &json!({"device": "pixel", "companions": true, "timeout_s": 1})).expect("the device runs");
        assert_eq!(r["companions"][0]["device"], "other", "{r}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_group_past_the_ceiling_is_refused_whole_even_when_the_phone_alone_fits() {
        let (mut s, root) = short_android_session("adm-group-ceiling");
        fake_adb(&root);
        let dir = farm_dir("group-ceiling");
        s.fake_host = Some(fake_host(64, None));
        s.fake_farm_dir = Some(dir.clone());
        s.fake_running = Some(Vec::new());
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "other", "system_image": xr})).expect("headset");
        call(&mut s, "link", &json!({"devices": ["other", "pixel"], "ports": {"other": [8080]}})).expect("linked");
        call(&mut s, "farm_ceiling", &json!({"ceiling": 1})).expect("set");
        // The phone boots first and its headset after it: the two are judged together.
        let err = call(&mut s, "boot", &json!({"device": "pixel", "companions": true, "timeout_s": 20, "admission": "refuse"}))
            .expect_err("two devices past a ceiling of one");
        assert!(err.starts_with("admission hold: ceiling: 2 more devices"), "{err}");
        for name in ["pixel", "other"] {
            assert!(s.android.backend().device(name).expect(name).running.is_none(), "{name} was not started");
        }
        // boot_many: a linked pair whose members are both listed waits as one unit, never the phone alone.
        let r = call(&mut s, "boot_many", &json!({"devices": ["other", "pixel"], "admission": "wait", "admission_timeout_s": 0}))
            .expect("paced");
        let devices: Vec<(&str, &str)> = r["devices"]
            .as_array()
            .expect("devices")
            .iter()
            .map(|d| (d["device"].as_str().unwrap_or(""), d["error"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(devices.iter().map(|d| d.0).collect::<Vec<_>>(), ["pixel", "other"], "phone first: {r}");
        for (name, error) in &devices {
            assert!(error.starts_with("not started: the host didn't admit it and the devices linked to it within 0 s"), "{name}: {error}");
        }
        for name in ["pixel", "other"] {
            assert!(s.android.backend().device(name).expect(name).running.is_none(), "{name} was not started");
        }
        // Pin: the phone listed alone is no group; the ceiling admits it, so it is started.
        let r = call(&mut s, "boot_many", &json!({"devices": ["pixel"], "admission": "wait", "admission_timeout_s": 0, "timeout_s": 1}))
            .expect("paced");
        let e = r["devices"][0]["error"].as_str().unwrap_or("");
        assert!(!e.starts_with("not started"), "admitted and started: {r}");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(root).ok();
    }

    /// A phone `pixel` and the headset `other` linked to it, on a host that holds every boot.
    fn held_headset_and_phone(tag: &str) -> (Session, std::path::PathBuf) {
        let (mut s, root) = short_android_session(tag);
        fake_adb(&root);
        s.fake_host = Some(fake_host(64, SERIOUS));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "other", "system_image": xr})).expect("headset");
        call(&mut s, "link", &json!({"devices": ["other", "pixel"], "ports": {"other": [8080]}})).expect("linked");
        (s, root)
    }

    #[test]
    fn a_refused_main_device_starts_none_of_its_companions() {
        let (mut s, root) = held_headset_and_phone("adm-comp-main");
        // The headset's phone boots before it: both are judged first, so a refusal starts neither.
        let err = call(&mut s, "boot", &json!({"device": "other", "companions": true, "timeout_s": 20, "admission": "refuse"}))
            .expect_err("refused");
        assert!(err.starts_with("admission hold: "), "{err}");
        for name in ["pixel", "other"] {
            assert!(s.android.backend().device(name).expect(name).running.is_none(), "{name} was not started");
        }
        // Pin: the same call with no companions is refused the same way.
        let alone = call(&mut s, "boot", &json!({"device": "other", "admission": "refuse"})).expect_err("refused");
        assert!(alone.starts_with("admission hold: "), "{alone}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_ceiling_that_admits_the_main_device_alone_refuses_it_with_the_phone_it_needs_first() {
        let (mut s, root) = short_android_session("adm-comp-ceiling");
        fake_adb(&root);
        let dir = farm_dir("comp-ceiling");
        // The host admits; only the farm's ceiling of one device limits the set of two.
        s.fake_host = Some(fake_host(64, None));
        s.fake_farm_dir = Some(dir.clone());
        s.fake_running = Some(Vec::new());
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "other", "system_image": xr})).expect("headset");
        call(&mut s, "link", &json!({"devices": ["other", "pixel"], "ports": {"other": [8080]}})).expect("linked");
        call(&mut s, "farm_ceiling", &json!({"ceiling": 1})).expect("set");
        let err = call(&mut s, "boot", &json!({"device": "other", "companions": true, "timeout_s": 20, "admission": "refuse"}))
            .expect_err("two devices past a ceiling of one");
        assert!(
            err.starts_with("admission hold: ceiling: 2 more devices would make 2 running devices, over the farm's ceiling of 1"),
            "{err}"
        );
        for name in ["pixel", "other"] {
            assert!(s.android.backend().device(name).expect(name).running.is_none(), "{name} was not started");
        }
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_canceled_boot_with_companions_says_nothing_was_booted_only_when_so() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut s, root) = held_headset_and_phone("adm-comp-cancel");
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let (seen, set) = (flag.clone(), flag.clone());
        let hooks = CallHooks {
            canceled: Box::new(move || seen.load(Ordering::Relaxed)),
            progress: Box::new(move |m| {
                if m.total.is_none() {
                    set.store(true, Ordering::Relaxed);
                }
            }),
        };
        let err = with_call_hooks(hooks, || call(&mut s, "boot", &json!({"device": "other", "companions": true, "admission": "wait"})))
            .expect_err("canceled");
        assert!(err.contains("canceled") && err.ends_with("nothing was booted"), "the phone never started either: {err}");
        for name in ["pixel", "other"] {
            assert!(s.android.backend().device(name).expect(name).running.is_none(), "{name} was not started");
        }
        std::fs::remove_dir_all(root).ok();
    }

    /// A host that admits at most `room` devices starting together, and records what boots and
    /// what shuts down. `main` fails to boot with `main_error`, or when the call was canceled.
    struct SetFake {
        room: usize,
        running: Vec<&'static str>,
        judged: Vec<Vec<String>>,
        booted: Vec<String>,
        /// The `admission` each boot was asked with.
        asked: Vec<String>,
        shut_down: Vec<String>,
        main: &'static str,
        main_error: Option<&'static str>,
        cancel_after_boot_of: Option<&'static str>,
    }

    impl SetFake {
        fn new(room: usize, main: &'static str) -> SetFake {
            SetFake {
                room,
                running: Vec::new(),
                judged: Vec::new(),
                booted: Vec::new(),
                asked: Vec::new(),
                shut_down: Vec::new(),
                main,
                main_error: None,
                cancel_after_boot_of: None,
            }
        }
    }

    impl SetHost for SetFake {
        fn running(&mut self, _: Platform, id: &str) -> bool {
            self.running.contains(&id)
        }

        fn admit(&mut self, mode: Mode, name: &str, ids: &[(Platform, String)]) -> Result<Option<Value>, String> {
            if mode == Mode::Ignore {
                return Ok(None);
            }
            let starting: Vec<String> =
                ids.iter().filter(|(_, id)| !self.running.contains(&id.as_str())).map(|(_, id)| id.clone()).collect();
            self.judged.push(starting.clone());
            if starting.len() > self.room {
                return Err(match mode {
                    Mode::Refuse => format!("admission hold: ceiling: {} devices start and the room is {}", starting.len(), self.room),
                    _ => format!("admission: the host didn't admit {name} and the devices linked to it within 0 s; nothing was booted"),
                });
            }
            Ok(Some(json!({"admission": {"verdict": "admit", "starting": starting}})))
        }

        fn boot(&mut self, q: &Value) -> Result<Value, String> {
            let id = q["device"].as_str().unwrap_or(self.main).to_owned();
            self.asked.push(q["admission"].as_str().unwrap_or("").to_owned());
            // The main device's own call names no platform: it is `own`, which the test builds so.
            if id == self.main {
                if call_canceled() {
                    return Err("`boot` was canceled before booting main; nothing was done".into());
                }
                if let Some(e) = self.main_error {
                    return Err(e.into());
                }
            }
            self.booted.push(id.clone());
            if self.cancel_after_boot_of == Some(id.as_str()) {
                // The cancel arrives between the phone and the main device, as a client's does.
                call_progress("cancel");
            }
            Ok(json!({"device": id}))
        }

        fn shut_down(&mut self, c: &crate::links::Companion) -> Result<(), String> {
            self.shut_down.push(c.id.clone());
            Ok(())
        }
    }

    fn companion(id: &str, role: &str) -> crate::links::Companion {
        crate::links::Companion { platform: Platform::Android, id: id.into(), name: id.into(), role: role.into() }
    }

    fn set_call(host: &mut SetFake, mode: Mode) -> Result<Value, String> {
        let main = (Platform::Android, host.main.to_owned());
        let p = json!({"device": host.main, "companions": true, "admission": mode_name(mode)});
        boot_set(host, &p, mode, &main, &[companion("phone", "phone")], &[companion("watch", "watch")])
    }

    fn mode_name(mode: Mode) -> &'static str {
        match mode {
            Mode::Ignore => "ignore",
            Mode::Refuse => "refuse",
            Mode::Wait => "wait",
        }
    }

    #[test]
    fn a_host_that_admits_part_of_the_group_starts_none_of_it() {
        // Room for two devices: `other` with its phone is admitted, the group with its watch too is not.
        for mode in [Mode::Refuse, Mode::Wait] {
            let mut host = SetFake::new(2, "other");
            let err = set_call(&mut host, mode).expect_err("the group doesn't fit");
            assert_eq!(host.judged, [["phone", "other", "watch"]], "{mode:?}: one verdict on the whole group, in boot order");
            assert!(host.booted.is_empty() && host.shut_down.is_empty(), "{mode:?}: nothing started or undone: {:?}", host.booted);
            let want =
                if mode == Mode::Refuse { "admission hold: ceiling: 3 devices start" } else { "admission: the host didn't admit other" };
            assert!(err.starts_with(want), "{mode:?}: {err}");
        }
        // With the phone running already, the group to start is `other` and its watch, which fit.
        for mode in [Mode::Refuse, Mode::Wait] {
            let mut host = SetFake::new(2, "other");
            host.running.push("phone");
            let done = set_call(&mut host, mode).expect("admitted");
            assert_eq!(host.judged, [["other", "watch"]], "{mode:?}");
            assert_eq!(host.booted, ["phone", "other", "watch"], "{mode:?}: dependency order");
            assert_eq!(host.asked, ["ignore"; 3], "{mode:?}: admitted once, as a group");
            assert_eq!(done["admission"]["starting"], json!(["other", "watch"]), "{mode:?}: the group's admission is the call's: {done}");
            let own: Vec<&Value> = done["companions"].as_array().expect("companions").iter().filter_map(|c| c.get("admission")).collect();
            assert!(own.is_empty(), "{mode:?}: members carry none of their own: {done}");
        }
        // Pin: `ignore` judges nothing up front.
        let mut host = SetFake::new(1, "other");
        set_call(&mut host, Mode::Ignore).expect("boots");
        assert!(host.judged.is_empty());
        assert_eq!(host.booted, ["phone", "other", "watch"]);
    }

    #[test]
    fn a_boot_canceled_after_the_phone_booted_shuts_the_phone_down_and_boots_nothing_after() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let (seen, set) = (flag.clone(), flag.clone());
        let hooks = CallHooks {
            canceled: Box::new(move || seen.load(Ordering::Relaxed)),
            progress: Box::new(move |_| set.store(true, Ordering::Relaxed)),
        };
        let mut host = SetFake::new(8, "other");
        host.cancel_after_boot_of = Some("phone");
        let err = with_call_hooks(hooks, || set_call(&mut host, Mode::Ignore)).expect_err("canceled at the main device");
        assert_eq!(host.booted, ["phone"], "the main device and the watch never booted");
        assert_eq!(host.shut_down, ["phone"], "the phone this call started is undone");
        assert!(err.contains("canceled") && err.contains("`phone` (phone) shut down again"), "{err}");
        assert!(!err.contains("nothing was done"), "something was, and was undone: {err}");
        // Pin: a phone that was running before the call isn't this call's to shut down.
        let flag = std::sync::Arc::new(AtomicBool::new(true));
        let seen = flag.clone();
        let hooks = CallHooks { canceled: Box::new(move || seen.load(Ordering::Relaxed)), progress: Box::new(|_| ()) };
        let mut host = SetFake::new(8, "other");
        host.running.push("phone");
        let err = with_call_hooks(hooks, || set_call(&mut host, Mode::Ignore)).expect_err("canceled");
        assert!(host.shut_down.is_empty(), "{:?}", host.shut_down);
        assert_eq!(err, "`boot` was canceled before booting main; nothing was done", "unchanged: nothing of this call's was started");
    }

    #[test]
    fn a_main_device_that_fails_to_boot_takes_back_the_phone_it_started_and_a_failed_phone_leaves_nothing_to_take_back() {
        let mut host = SetFake::new(8, "other");
        host.main_error = Some("boot failed");
        let err = set_call(&mut host, Mode::Ignore).expect_err("main fails");
        assert_eq!(host.booted, ["phone"]);
        assert_eq!(host.shut_down, ["phone"]);
        assert!(err.starts_with("boot failed; its companions were booted first, and `phone` (phone) shut down again"), "{err}");
        // The watch is after the main device: it never boots, and a main device with no phone started fails plainly.
        let mut host = SetFake::new(8, "other");
        host.main_error = Some("boot failed");
        host.running.push("phone");
        assert_eq!(set_call(&mut host, Mode::Ignore), Err("boot failed".into()));
        assert!(host.shut_down.is_empty());
    }

    #[test]
    fn a_main_device_that_fails_after_its_companions_booted_shuts_them_down_and_says_so() {
        let phone = crate::links::Companion { platform: Platform::Android, id: "U-1".into(), name: "pixel".into(), role: "phone".into() };
        let stuck = crate::links::Companion { id: "U-2".into(), name: "tablet".into(), ..phone.clone() };
        let mut stopped = Vec::new();
        let e = undo_companions(
            std::slice::from_ref(&phone),
            "admission: the host didn't admit the boot within 0 s (hold: thermal); nothing was booted",
            |c| {
                stopped.push(c.id.clone());
                Ok(())
            },
        );
        assert_eq!(stopped, ["U-1"]);
        assert!(e.contains("the host didn't admit") && !e.contains("nothing was booted"), "{e}");
        assert!(e.contains("`pixel` (U-1) shut down again"), "{e}");
        // One that can't be shut down is reported as running.
        let e = undo_companions(&[phone, stuck], "boot failed", |c| if c.id == "U-2" { Err("no console".into()) } else { Ok(()) });
        assert!(
            e.contains("`pixel` (U-1) shut down again") && e.contains("still running") && e.contains("`tablet` (U-2): no console"),
            "{e}"
        );
    }

    #[test]
    fn a_canceled_wait_stops_promptly_boots_nothing_and_says_what_it_waited_on() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut s, root) = short_android_session("adm-cancel");
        fake_adb(&root);
        s.fake_host = Some(fake_host(64, SERIOUS));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let heard = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        // The caller cancels as soon as it hears what the call waits on.
        let hooks = || {
            let (flag, heard) = (Arc::new(AtomicBool::new(false)), heard.clone());
            let seen = flag.clone();
            CallHooks {
                canceled: Box::new(move || seen.load(Ordering::Relaxed)),
                progress: Box::new(move |m| {
                    // Only what it waits on (a note counts nothing), not its steps.
                    if m.total.is_none() {
                        heard.lock().expect("heard").push(m.message.clone());
                        flag.store(true, Ordering::Relaxed);
                    }
                }),
            }
        };
        let t = std::time::Instant::now();
        let err =
            with_call_hooks(hooks(), || call(&mut s, "boot", &json!({"device": "pixel", "admission": "wait"}))).expect_err("canceled");
        assert!(err.starts_with("admission: canceled after waiting 0.") && err.ends_with("nothing was booted"), "{err}");
        let r =
            with_call_hooks(hooks(), || call(&mut s, "boot_many", &json!({"devices": ["pixel"], "timeout_s": 20, "admission": "wait"})))
                .expect("a result");
        assert!(t.elapsed() < Duration::from_secs(3), "stopped between polls, not at the 5 s poll or the 600 s timeout: {:?}", t.elapsed());
        let e = r["devices"][0]["error"].as_str().expect("error");
        assert!(e.starts_with("not started: canceled while waiting"), "{e}");
        assert_eq!((r["failed"].as_u64(), r["pacing"]["timed_out"].as_bool()), (Some(1), Some(false)), "{r}");
        assert!(s.android.backend().device("pixel").expect("pixel").running.is_none(), "nothing was booted");
        let heard = heard.lock().expect("heard");
        assert!(heard.len() >= 2 && heard.iter().all(|m| m.contains("waiting at") && m.contains("hold: thermal: ")), "{heard:?}");
        // The hooks are gone after the call: a later call on this thread is not canceled.
        assert!(!call_canceled());
        std::fs::remove_dir_all(root).ok();
    }

    /// A farm directory of its own under /tmp, for one test.
    fn farm_dir(tag: &str) -> std::path::PathBuf {
        let d = std::path::Path::new("/tmp").join(format!("sim-api-farm-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        d
    }

    fn running_rows(n: usize) -> Vec<Value> {
        (0..n).map(|i| json!({"id": format!("dev{i}"), "platform": "android", "form_factor": "phone"})).collect()
    }

    #[test]
    fn the_ceiling_is_off_until_set_shared_by_every_client_and_holds_boots_past_it() {
        let dir = farm_dir("ceiling");
        let client = || Session {
            fake_host: Some(fake_host(64, None)),
            fake_farm_dir: Some(dir.clone()),
            fake_running: Some(running_rows(2)),
            ..Session::default()
        };
        let (mut a, mut b) = (client(), client());
        let check = json!({"platform": "android", "count": 1});
        // Off by default: admission is what it was.
        let before = call(&mut a, "admission_check", &check).expect("check");
        let unfarmed = call(&mut Session { fake_host: Some(fake_host(64, None)), ..Session::default() }, "admission_check", &check);
        assert_eq!(Ok(before.clone()), unfarmed, "no ceiling: the same verdict as without a farm");
        assert_eq!(before["verdict"], "admit");
        let st = call(&mut a, "farm_status", &json!({})).expect("status");
        assert_eq!((st["ceiling"].clone(), st["running"].as_u64(), st["queue"].clone()), (Value::Null, Some(2), json!([])), "{st}");
        let android = st["headroom"].as_array().and_then(|h| h.iter().find(|r| r["platform"] == "android")).expect("android");
        assert_eq!((android["verdict"].as_str(), android["admissible"].as_u64()), (Some("admit"), Some(10)), "{android}");
        assert_eq!(call(&mut a, "farm_ceiling", &json!({})).expect("read"), json!({"ceiling": null}));
        // Set by one client, read and applied by the other.
        assert_eq!(call(&mut a, "farm_ceiling", &json!({"ceiling": 3})).expect("set"), json!({"ceiling": 3}));
        let partly = call(&mut b, "admission_check", &json!({"platform": "android", "count": 2})).expect("check");
        assert_eq!((partly["verdict"].as_str(), partly["predicted"]["admissible"].as_u64()), (Some("hold"), Some(1)), "{partly}");
        assert!(partly["reasons"][0].as_str().is_some_and(|r| r.starts_with("ceiling: 2 more Android phone devices would make 4")));
        assert_eq!(call(&mut b, "admission_check", &check).expect("one fits")["verdict"], "admit");
        call(&mut b, "farm_ceiling", &json!({"ceiling": 2})).expect("set");
        let full = call(&mut a, "admission_check", &check).expect("check");
        assert_eq!(full["verdict"], "hold");
        assert_eq!(full["reasons"][0], "ceiling: 2 devices run and the farm's ceiling is 2 (farm_ceiling)");
        let st = call(&mut a, "farm_status", &json!({})).expect("status");
        let android = st["headroom"].as_array().and_then(|h| h.iter().find(|r| r["platform"] == "android")).expect("android");
        assert_eq!((st["ceiling"].as_u64(), android["verdict"].as_str(), android["admissible"].as_u64()), (Some(2), Some("hold"), Some(0)));
        // 0 clears it, for both.
        assert_eq!(call(&mut b, "farm_ceiling", &json!({"ceiling": 0})).expect("clear")["ceiling"], Value::Null);
        assert_eq!(call(&mut a, "admission_check", &check).expect("check"), before);
        assert!(call(&mut a, "farm_ceiling", &json!({"ceiling": "six"})).is_err());
        // Without a state directory there is nothing to set, and the status says so.
        let mut none = Session { fake_host: Some(fake_host(64, None)), fake_running: Some(Vec::new()), ..Session::default() };
        assert_eq!(call(&mut none, "farm_ceiling", &json!({"ceiling": 2})), Err(crate::farm::NO_STATE.to_owned()));
        assert_eq!(call(&mut none, "farm_status", &json!({})).expect("status")["dir"], Value::Null);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_refused_boot_past_the_ceiling_does_nothing() {
        let (mut s, root) = short_android_session("farm-refuse");
        fake_adb(&root);
        let dir = farm_dir("refuse");
        s.fake_host = Some(fake_host(64, None));
        s.fake_farm_dir = Some(dir.clone());
        s.fake_running = Some(running_rows(1));
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        call(&mut s, "farm_ceiling", &json!({"ceiling": 1})).expect("set");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "admission": "refuse"})).expect_err("refused");
        assert!(err.starts_with("admission hold: ceiling: 1 devices run and the farm's ceiling is 1"), "{err}");
        let err = call(&mut s, "boot_many", &json!({"devices": ["pixel"], "admission": "refuse"})).expect_err("refused");
        assert!(err.starts_with("admission hold: ceiling: "), "{err}");
        assert!(s.android.backend().device("pixel").expect("pixel").running.is_none(), "nothing was started");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_waiting_boot_takes_its_turn_behind_another_process() {
        let (mut s, root) = short_android_session("farm-queue");
        fake_adb(&root);
        let dir = farm_dir("queue");
        // A host that admits: only the queue holds the boot.
        s.fake_host = Some(fake_host(64, None));
        s.fake_farm_dir = Some(dir.clone());
        s.fake_running = Some(Vec::new());
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        // Another process's boot is queued first: its own handle on the directory, as a process has.
        let other = sim_host::farm::Farm::at(&dir);
        let entry = sim_host::farm::Entry {
            pid: 4242,
            method: "boot".into(),
            subject: "1 more iOS phone device".into(),
            devices: vec!["X".into()],
        };
        let mut first = other.join(entry).expect("first");
        first.booting().expect("booting");
        let err = call(&mut s, "boot", &json!({"device": "pixel", "admission": "wait", "admission_timeout_s": 0})).expect_err("held");
        assert!(
            err.starts_with("admission: the host didn't admit the boot within 0 s (hold: queue: 1 boot ahead of this one (first: pid 4242's boot of X, booting for "),
            "{err}"
        );
        let r = call(&mut s, "boot_many", &json!({"devices": ["pixel"], "admission": "wait", "admission_timeout_s": 0})).expect("paced");
        let e = r["devices"][0]["error"].as_str().expect("error");
        assert!(e.starts_with("not started: the host didn't admit it within 0 s of waiting (hold: queue: 1 boot ahead"), "{e}");
        // The ones that gave up left the queue; the other process's boot is still there, booting.
        let st = call(&mut s, "farm_status", &json!({})).expect("status");
        let q = st["queue"].as_array().expect("queue");
        assert_eq!(q.len(), 1, "{st}");
        assert_eq!((q[0]["position"].as_u64(), q[0]["pid"].as_u64(), q[0]["state"].as_str()), (Some(1), Some(4242), Some("booting")));
        // A boot that waits, seen from a second client while it waits: second in line.
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let (root, dir) = (root.clone(), dir.clone());
            std::thread::spawn(move || {
                let (mut w, _) = android_session_in(std::path::Path::new("/tmp"), "farm-queue");
                let _ = root;
                w.fake_host = Some(fake_host(64, None));
                w.fake_farm_dir = Some(dir);
                w.fake_running = Some(Vec::new());
                tx.send(()).ok();
                call(&mut w, "boot", &json!({"device": "pixel", "admission": "wait", "admission_timeout_s": 30, "timeout_s": 1}))
            })
        };
        rx.recv().expect("started");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let q = loop {
            let q = call(&mut s, "farm_status", &json!({})).expect("status")["queue"].clone();
            if q.as_array().is_some_and(|q| q.len() == 2) || std::time::Instant::now() > deadline {
                break q;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(q[0]["pid"], 4242, "{q}");
        assert_eq!(
            (q[1]["position"].as_u64(), q[1]["state"].as_str(), q[1]["devices"].clone()),
            (Some(2), Some("waiting"), json!(["pixel"]))
        );
        // The first boot ends: the waiting one is the head, admitted, and starts booting (here it
        // fails, with no emulator to run: past admission, not held by it).
        drop(first);
        let done = waiter.join().expect("joined");
        if let Err(e) = &done {
            assert!(!e.starts_with("admission"), "it got past the queue: {e}");
        }
        let st = call(&mut s, "farm_status", &json!({})).expect("status");
        assert_eq!(st["queue"], json!([]), "a finished boot leaves the queue: {st}");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_failed_chunk_fails_its_devices_and_keeps_the_ones_already_booted() {
        let ok = json!({"devices": [{"device": "a", "boot_s": 1.0}], "failed": 0, "unsettled": 1});
        let ids = vec![vec!["a".to_owned()], vec!["b".to_owned(), "c".to_owned()]];
        let (devices, failed, unsettled) = merge_chunks(&[Ok(ok.clone()), Err("no console ports left".into())], &ids).expect("partial");
        assert_eq!((failed, unsettled), (2, 1));
        assert_eq!(devices[0]["device"], "a");
        assert_eq!(
            devices[1..]
                .iter()
                .map(|d| (d["device"].as_str(), d["error"].as_str().is_some_and(|e| e.contains("no console ports left"))))
                .collect::<Vec<_>>(),
            [(Some("b"), true), (Some("c"), true)]
        );
        // Every chunk failing is still the call's error; none started is an empty result.
        assert_eq!(merge_chunks(&[Err("plan".into()), Err("later".into())], &ids), Err("plan".into()));
        assert_eq!(merge_chunks(&[], &[]), Ok((vec![], 0, 0)));
    }

    /// A boot time in [`FakeFleet::ms`] that lasts until the fleet is `released`.
    const HOLD: u64 = u64::MAX;

    /// `boot_many`'s threads boot in the caller's iOS device set, not the default one: a device
    /// made in `--set DIR` was "no device matches" when the boot looked it up again.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_fleets_sessions_keep_the_callers_ios_device_set() {
        let mut s = Session::default();
        s.ios.use_set(Ok(Some("/farm/sims".into())));
        let fleet = Fleet::of(&mut s);
        assert_eq!(fleet.session().ios.set(), Ok(Some("/farm/sims".into())));
        s.ios.use_set(Err("relative".into()));
        assert_eq!(Fleet::of(&mut s).session().ios.set(), Err("relative".into()), "an unusable set stays unusable");
    }

    /// A fleet whose device `d<i>` takes `ms[i]` milliseconds to boot (none past the end; [`HOLD`]
    /// until `released`), booting `boot_many`'s devices in a sliding window as the backends do. It
    /// records each `boot_many` call's devices, each device it started and each it shut down.
    /// `live` are the devices running or booting now (another caller may add one at any time): a
    /// device's turn finds it live and waits on it, or finds it off and launches it, as the
    /// backends do.
    #[derive(Default)]
    struct FakeFleet {
        ms: Vec<u64>,
        released: std::sync::atomic::AtomicBool,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
        begun: std::sync::Mutex<Vec<String>>,
        shut: std::sync::Mutex<Vec<String>>,
        live: std::sync::Mutex<std::collections::BTreeSet<String>>,
        /// How long a shutdown takes; one that takes any time releases the held boots first.
        shut_ms: u64,
        /// The answer to a `boot_many`, instead of booting its devices.
        fail: Option<String>,
        /// `(when, who)`: as `when` begins booting, another call brings `who` up.
        goes_live: Option<(&'static str, &'static str)>,
        /// Boots that have returned (held ones once released).
        returned: std::sync::atomic::AtomicUsize,
    }

    impl FakeFleet {
        fn with_live(self, ids: &[&str]) -> Self {
            self.live.lock().expect("live").extend(ids.iter().map(|id| (*id).to_owned()));
            self
        }

        /// Launches `id` unless it is live already (`ask` says whether it may), then waits for it.
        fn launch_and_boot(&self, id: &str, ask: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
            if !self.live.lock().expect("live").contains(id) {
                ask()?;
                self.live.lock().expect("live").insert(id.to_owned());
            }
            self.boot(id);
            Ok(())
        }

        fn boot(&self, id: &str) {
            self.begun.lock().expect("begun").push(id.to_owned());
            if let Some((_, who)) = self.goes_live.filter(|(when, _)| *when == id) {
                self.live.lock().expect("live").insert(who.to_owned());
            }
            let ms = id.strip_prefix('d').and_then(|n| n.parse::<usize>().ok()).and_then(|i| self.ms.get(i).copied()).unwrap_or(0);
            if ms == HOLD {
                while !self.released.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            } else {
                std::thread::sleep(Duration::from_millis(ms));
            }
            self.returned.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    impl Booter for FakeFleet {
        fn run(&self, _: &str, p: &Value) -> Result<Value, String> {
            let id = str_param(p, "device").unwrap_or("").to_owned();
            self.launch_and_boot(&id, crate::progress::launching)?;
            Ok(json!({"devices": [{"device": id, "boot_s": 1.0}], "failed": 0, "unsettled": 0}))
        }

        fn boot_many(&self, p: &Value, hook: &dyn BootHook) -> Result<Value, String> {
            let ids = crate::params::strings(p, "devices");
            self.calls.lock().expect("calls").push(ids.clone());
            if let Some(e) = &self.fail {
                return Err(e.clone());
            }
            let k = p["concurrency"].as_u64().unwrap_or(1) as usize;
            let next = std::sync::atomic::AtomicUsize::new(0);
            let results = std::sync::Mutex::new(vec![Value::Null; ids.len()]);
            let t0 = std::time::Instant::now();
            std::thread::scope(|scope| {
                for _ in 0..k.clamp(1, ids.len().max(1)) {
                    scope.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(id) = ids.get(i) else { break };
                            if let Err(why) = hook.start(i) {
                                results.lock().expect("results")[i] = json!({"device": id, "error": why});
                                continue;
                            }
                            let started_s = t0.elapsed().as_secs_f64();
                            let booted = self.launch_and_boot(id, || hook.launching(i));
                            let done_s = t0.elapsed().as_secs_f64();
                            let d = match booted {
                                Ok(()) => json!({"device": id, "boot_s": done_s - started_s, "started_s": started_s, "done_s": done_s}),
                                Err(why) => json!({"device": id, "error": why}),
                            };
                            hook.finished(i, &d);
                            results.lock().expect("results")[i] = d;
                        }
                    });
                }
            });
            let devices = results.into_inner().expect("results");
            let failed = devices.iter().filter(|d| d.get("error").is_some()).count();
            Ok(json!({"concurrency": k, "all_s": t0.elapsed().as_secs_f64(), "devices": devices, "failed": failed, "unsettled": 0}))
        }

        fn shut_down(&self, _: Platform, ids: &[String]) {
            if self.shut_ms > 0 {
                self.released.store(true, std::sync::atomic::Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(self.shut_ms));
            }
            let mut live = self.live.lock().expect("live");
            for id in ids {
                live.remove(id);
            }
            self.shut.lock().expect("shut").extend(ids.iter().cloned());
        }
    }

    /// Android devices `d0`.. of which those in `running` run already.
    fn targets(n: usize, running: &[usize]) -> Vec<Target> {
        (0..n)
            .map(|i| Target {
                udid: format!("d{i}"),
                item: Item { platform: Platform::Android, form_factor: None },
                running: running.contains(&i),
            })
            .collect()
    }

    /// Hooks that record every step and cancel once `cancel_at` says so of a step.
    fn watching(
        heard: &std::sync::Arc<std::sync::Mutex<Vec<crate::Progress>>>,
        cancel_at: impl Fn(&crate::Progress) -> bool + 'static,
    ) -> (CallHooks, std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>) {
        let canceled_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (heard, at, seen) = (heard.clone(), canceled_at.clone(), canceled_at.clone());
        let hooks = CallHooks {
            canceled: Box::new(move || seen.lock().expect("at").is_some()),
            progress: Box::new(move |p| {
                heard.lock().expect("heard").push(p.clone());
                let mut at = at.lock().expect("at");
                if at.is_none() && cancel_at(p) {
                    *at = Some(std::time::Instant::now());
                }
            }),
        };
        (hooks, canceled_at)
    }

    fn counts(heard: &std::sync::Mutex<Vec<crate::Progress>>) -> Vec<(String, u64, Option<u64>)> {
        heard.lock().expect("heard").iter().map(|p| (p.phase.clone(), p.done, p.total)).collect()
    }

    #[test]
    fn a_boot_many_refills_its_window_as_each_device_finishes_watched_or_not() {
        // d0 takes 0.9 s, d1..d5 0.15 s each, two at a time: in one window d1..d5 boot one after
        // another beside d0 (all of it ~0.9 s); in waves of two it would take 0.9 + 0.15 + 0.15 s.
        let ms = vec![900, 150, 150, 150, 150, 150];
        for watched in [false, true] {
            let fleet = std::sync::Arc::new(FakeFleet { ms: ms.clone(), ..Default::default() });
            let heard = std::sync::Arc::default();
            let mut tally = Tally { done: 0, failed: 0, total: 6 };
            let run = |tally: &mut Tally| boot_window(&fleet, &json!({}), &targets(6, &[]), 2, tally);
            let r =
                if watched { with_call_hooks(watching(&heard, |_| false).0, || run(&mut tally)) } else { run(&mut tally) }.expect("booted");
            assert_eq!(fleet.calls.lock().expect("calls").len(), 1, "one window for every device (watched: {watched})");
            let devices = r["devices"].as_array().expect("devices");
            assert_eq!(
                devices.iter().map(|d| d["device"].as_str().unwrap_or("")).collect::<Vec<_>>(),
                ["d0", "d1", "d2", "d3", "d4", "d5"]
            );
            let at = |i: usize, k: &str| devices[i][k].as_f64().expect("time");
            // In a window, d2 takes d1's slot the moment d1 finishes, while d0 still boots; in waves
            // it would wait for d0 too. (d5 isn't used: a loaded runner stretched the 0.15 s boots
            // to 0.3 s, so five of them outlast d0's 0.9 s even in a window.)
            assert!(at(2, "started_s") < at(0, "done_s"), "d2 started as d1 finished, not after d0 (watched: {watched}): {r}");
            assert!(at(2, "started_s") - at(1, "done_s") < 0.2, "d2 started when d1 finished (watched: {watched}): {r}");
            // The window property is the line above (in waves, d5 would start only after d0 is
            // done). An absolute wall-clock bound isn't asserted: a loaded CI runner stretched d0's
            // 0.9 s to 1.02 s and the whole run past any tight bound.
            assert_eq!((r["failed"].as_u64(), r.get("canceled")), (Some(0), None), "{r}");
            assert_eq!((tally.done, tally.failed), (6, 0));
            let steps = counts(&heard);
            if watched {
                // Each device done as it finishes, the count only rising, ending at all of them.
                assert!(steps.iter().all(|s| s.0 == "booted" && s.2 == Some(6)), "{steps:?}");
                assert!(steps.windows(2).all(|w| w[0].1 < w[1].1) && steps.last().map(|s| s.1) == Some(6), "{steps:?}");
                assert!(steps.len() >= 3, "heard while it ran, not only at the end: {steps:?}");
            } else {
                assert!(steps.is_empty(), "nobody to tell: {steps:?}");
            }
            assert!(fleet.shut.lock().expect("shut").is_empty());
        }
        // A backend that refuses the call (a parameter) makes it the call's error.
        let refused =
            std::sync::Arc::new(FakeFleet { fail: Some("`boot_many` takes `settle` for iOS devices only".into()), ..Default::default() });
        let heard = std::sync::Arc::default();
        let (hooks, _) = watching(&heard, |_| false);
        let err =
            with_call_hooks(hooks, || boot_window(&refused, &json!({}), &targets(4, &[]), 2, &mut Tally { done: 0, failed: 0, total: 4 }));
        assert_eq!(err.expect_err("refused"), "`boot_many` takes `settle` for iOS devices only");
    }

    #[test]
    fn a_canceled_boot_many_returns_the_devices_done_and_shuts_down_the_ones_it_was_booting() {
        // Ten devices four at a time: d0..d3 take 50 ms, the rest hold until released; d5 was
        // running already. Canceled at 300 ms: d0..d3 are done, d4..d7 booting, d8 and d9 not
        // started.
        let fleet = std::sync::Arc::new(
            FakeFleet { ms: vec![50, 50, 50, 50, HOLD, HOLD, HOLD, HOLD, HOLD, HOLD], ..Default::default() }.with_live(&["d5"]),
        );
        let heard = std::sync::Arc::default();
        let (hooks, canceled_at) = watching(&heard, |_| false);
        let at = canceled_at.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            *at.lock().expect("at") = Some(std::time::Instant::now());
        });
        let mut tally = Tally { done: 0, failed: 0, total: 10 };
        let r = with_call_hooks(hooks, || boot_window(&fleet, &json!({}), &targets(10, &[5]), 4, &mut tally)).expect("partial");
        let took = canceled_at.lock().expect("at").expect("canceled").elapsed();
        assert!(took < Duration::from_secs(1), "stopped {took:?} after the cancel");
        assert_eq!((r["canceled"].as_bool(), r["failed"].as_u64()), (Some(true), Some(6)), "{r}");
        let devices = r["devices"].as_array().expect("devices");
        assert!(devices[..4].iter().all(|d| d.get("error").is_none() && d["boot_s"].is_number()), "the four done are returned: {r}");
        let errors: Vec<&str> = devices[4..].iter().map(|d| d["error"].as_str().unwrap_or("")).collect();
        assert!(errors[0].contains("shut down") && errors[1].contains("left as it was"), "{errors:?}");
        assert!(errors[2].contains("shut down") && errors[3].contains("shut down"), "{errors:?}");
        assert_eq!(errors[4..], ["not started: boot_many was canceled"; 2]);
        // The ones this call started that were still booting are shut down at once; d5 isn't touched.
        assert_eq!(*fleet.shut.lock().expect("shut"), ["d4", "d6", "d7"]);
        let last = heard.lock().expect("heard").last().cloned().expect("a step");
        assert_eq!((last.phase.as_str(), last.done, last.total), ("canceled", 4, Some(10)));
        assert_eq!(last.message, "canceled with 4 of 10 done; shut down 3 it was booting");
        // Released, the window starts nothing more, and its devices that come up after the cancel
        // are shut down again (a shutdown that came before the boot had begun would miss them).
        fleet.released.store(true, std::sync::atomic::Ordering::Relaxed);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fleet.shut.lock().expect("shut").len() < 6 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut late = fleet.shut.lock().expect("shut")[3..].to_vec();
        late.sort();
        assert_eq!(late, ["d4", "d6", "d7"]);
        std::thread::sleep(Duration::from_millis(50));
        let mut begun = fleet.begun.lock().expect("begun").clone();
        begun.sort();
        assert_eq!(begun, ["d0", "d1", "d2", "d3", "d4", "d5", "d6", "d7"], "d8 and d9 never started");
        assert_eq!(fleet.calls.lock().expect("calls").len(), 1);
    }

    /// Hooks that record every step and cancel `ms` milliseconds from now.
    fn canceling_after(heard: &std::sync::Arc<std::sync::Mutex<Vec<crate::Progress>>>, ms: u64) -> CallHooks {
        let (hooks, canceled_at) = watching(heard, |_| false);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            *canceled_at.lock().expect("at") = Some(std::time::Instant::now());
        });
        hooks
    }

    /// Releases `fleet`'s held boots and waits until every boot begun has returned and `n`
    /// devices are shut down (or 10 s), then a little longer for any more: the caller's thread
    /// decides what to shut down just after its boot returns.
    fn shut_after_release(fleet: &FakeFleet, n: usize) -> Vec<String> {
        fleet.released.store(true, std::sync::atomic::Ordering::Relaxed);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let waiting = || {
            fleet.returned.load(std::sync::atomic::Ordering::Acquire) < fleet.begun.lock().expect("begun").len()
                || fleet.shut.lock().expect("shut").len() < n
        };
        while waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(100));
        let mut shut = fleet.shut.lock().expect("shut").clone();
        shut.sort();
        shut
    }

    #[test]
    fn a_canceled_boot_many_never_shuts_down_a_device_another_call_started() {
        // d0 (50 ms) and d1 this call launches; d2 was off when it was admitted, but another call
        // boots it as d0 begins, so before this call's window reaches it (as d0 finishes).
        // Canceled at 200 ms, waiting on d1 and d2: only d1, which this call booted, is shut down.
        let fleet = std::sync::Arc::new(FakeFleet { ms: vec![50, HOLD, HOLD], goes_live: Some(("d0", "d2")), ..Default::default() });
        let heard = std::sync::Arc::default();
        let hooks = canceling_after(&heard, 200);
        let mut tally = Tally { done: 0, failed: 0, total: 3 };
        let r = with_call_hooks(hooks, || boot_window(&fleet, &json!({}), &targets(3, &[]), 2, &mut tally)).expect("partial");
        let errors: Vec<&str> = r["devices"].as_array().expect("devices").iter().map(|d| d["error"].as_str().unwrap_or("")).collect();
        assert_eq!(errors[0], "", "{r}");
        assert!(errors[1].contains("shut down") && errors[2].contains("left as it was"), "{errors:?}");
        assert_eq!(*fleet.shut.lock().expect("shut"), ["d1"]);
        let last = heard.lock().expect("heard").last().cloned().expect("a step");
        assert_eq!(last.message, "canceled with 1 of 3 done; shut down 1 it was booting");
        // Both come up later: d1 is shut down again, d2 never.
        assert_eq!(shut_after_release(&fleet, 2), ["d1", "d1"]);
        assert!(fleet.live.lock().expect("live").contains("d2"));
    }

    #[test]
    fn a_canceled_boot_many_counts_done_what_its_devices_say_at_the_cancel() {
        // Both still booting at the cancel; the shutdown takes 200 ms, and both come up during it.
        // The final step counts what `devices` says: none done.
        let fleet = std::sync::Arc::new(FakeFleet { ms: vec![HOLD, HOLD], shut_ms: 200, ..Default::default() });
        let heard = std::sync::Arc::default();
        let hooks = canceling_after(&heard, 100);
        let mut tally = Tally { done: 0, failed: 0, total: 2 };
        let r = with_call_hooks(hooks, || boot_window(&fleet, &json!({}), &targets(2, &[]), 2, &mut tally)).expect("partial");
        let devices = r["devices"].as_array().expect("devices");
        assert!(devices.iter().all(|d| d["error"].as_str().is_some_and(|e| e.contains("shut down"))), "{r}");
        assert_eq!(r["failed"].as_u64(), Some(2));
        let last = heard.lock().expect("heard").last().cloned().expect("a step");
        assert_eq!((last.phase.as_str(), last.done, last.total), ("canceled", 0, Some(2)));
        assert_eq!(last.message, "canceled with 0 of 2 done; shut down 2 it was booting");
        assert_eq!((tally.done, tally.failed), (0, 0));
    }

    #[test]
    fn a_watched_boot_canceled_while_another_call_boots_its_device_leaves_it_up() {
        // d0 was off when this `boot` was admitted; another call booted it since. Canceled while
        // this call waits on it: it isn't shut down, then or once it comes up.
        let fleet = std::sync::Arc::new(FakeFleet { ms: vec![HOLD], ..Default::default() }.with_live(&["d0"]));
        let heard = std::sync::Arc::default();
        let hooks = canceling_after(&heard, 100);
        let err =
            with_call_hooks(hooks, || boot_one(&fleet, json!({"device": "d0"}), "d0".into(), Platform::Android)).expect_err("canceled");
        assert_eq!(err, "boot was canceled while it waited on d0, which this call hadn't booted (another had), so it was left as it was");
        assert!(fleet.shut.lock().expect("shut").is_empty());
        assert_eq!(shut_after_release(&fleet, 0), Vec::<String>::new());
    }

    #[test]
    fn a_watched_boot_canceled_mid_boot_shuts_down_the_device_it_started() {
        let fleet = std::sync::Arc::new(FakeFleet { ms: vec![HOLD], ..Default::default() });
        let heard = std::sync::Arc::default();
        // Canceled 100 ms into the boot.
        let (hooks, canceled_at) = watching(&heard, |_| false);
        let at = canceled_at.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            *at.lock().expect("at") = Some(std::time::Instant::now());
        });
        let err =
            with_call_hooks(hooks, || boot_one(&fleet, json!({"device": "d0"}), "d0".into(), Platform::Android)).expect_err("canceled");
        assert!(canceled_at.lock().expect("at").expect("canceled").elapsed() < Duration::from_secs(1));
        assert_eq!(err, "boot was canceled while d0 was booting; this call had started it, so it was shut down");
        assert_eq!(*fleet.shut.lock().expect("shut"), ["d0"]);
        fleet.released.store(true, std::sync::atomic::Ordering::Relaxed);
        // Not canceled: the boot's own result.
        let fleet = std::sync::Arc::new(FakeFleet::default());
        let (hooks, _) = watching(&heard, |_| false);
        let r = with_call_hooks(hooks, || boot_one(&fleet, json!({"device": "d1"}), "d1".into(), Platform::Android)).expect("booted");
        assert_eq!(r["devices"][0]["device"], "d1");
        assert!(fleet.shut.lock().expect("shut").is_empty());
    }

    #[test]
    fn watched_lifecycle_methods_report_their_phases_and_undo_a_canceled_create() {
        let (mut s, root) = android_session("watched");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let create = json!({"platform": "android", "name": "made", "system_image": mobile});
        let heard = std::sync::Arc::default();
        let (hooks, _) = watching(&heard, |_| false);
        let made = with_call_hooks(hooks, || call(&mut s, "create", &create)).expect("created");
        assert_eq!(made["udid"], "made");
        assert_eq!(counts(&heard), [("creating".into(), 0, Some(1)), ("created".into(), 1, Some(1))]);
        assert_eq!(heard.lock().expect("heard")[1].message, "created made");
        // Canceled while the create ran (the flag is up after its first look): the device it made
        // is deleted and the call fails saying so.
        let looks = std::cell::Cell::new(0);
        let hooks = CallHooks {
            canceled: Box::new(move || {
                looks.set(looks.get() + 1);
                looks.get() > 1
            }),
            progress: Box::new(|_| {}),
        };
        let again = json!({"platform": "android", "name": "half", "system_image": mobile});
        let err = with_call_hooks(hooks, || call(&mut s, "create", &again)).expect_err("canceled");
        assert_eq!(err, "`create` was canceled: it had made half, which was deleted");
        assert!(s.android.backend().device("half").is_err(), "deleted");
        // Install: checked, then installed; canceled before it starts, nothing is done.
        heard.lock().expect("heard").clear();
        let apk = root.join("app.apk");
        std::fs::write(&apk, vec![0u8; 2_000_000]).expect("apk");
        let install = json!({"device": "made", "path": apk.to_str()});
        let (hooks, _) = watching(&heard, |p| p.phase == "checking");
        let err = with_call_hooks(hooks, || call(&mut s, "install", &install)).expect_err("canceled");
        assert!(err.starts_with("`install` was canceled before installing ") && err.ends_with("(2.0 MB); nothing was done"), "{err}");
        assert_eq!(counts(&heard), [("checking".into(), 0, Some(2))]);
        heard.lock().expect("heard").clear();
        let (hooks, _) = watching(&heard, |_| false);
        let err = with_call_hooks(hooks, || call(&mut s, "install", &install)).expect_err("not running");
        assert!(!err.is_empty());
        assert_eq!(counts(&heard), [("checking".into(), 0, Some(2)), ("installing".into(), 1, Some(2))], "no step for a failure");
        // Unwatched (the CLI), the same calls report nothing and behave as before.
        assert!(call(&mut s, "create", &again).is_ok());
        std::fs::remove_dir_all(root).ok();
    }

    /// Whether `v` fits `schema`, as far as [`crate::output_schema`] writes them (type, enum,
    /// properties, required, items, additionalProperties, anyOf): the path to the first misfit.
    pub(crate) fn misfit(schema: &Value, v: &Value, at: &str) -> Option<String> {
        if let Some(alts) = schema["anyOf"].as_array() {
            return if alts.iter().any(|a| misfit(a, v, at).is_none()) { None } else { Some(format!("{at}: none of anyOf fits {v}")) };
        }
        let kind = match v {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        let types: Vec<&str> = match &schema["type"] {
            Value::String(t) => vec![t.as_str()],
            Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !types.is_empty() && !types.contains(&kind) {
            return Some(format!("{at}: {kind} isn't {types:?}"));
        }
        if schema["enum"].as_array().is_some_and(|e| !e.contains(v)) {
            return Some(format!("{at}: {v} isn't one of {}", schema["enum"]));
        }
        match v {
            Value::Array(items) => items.iter().enumerate().find_map(|(i, item)| misfit(&schema["items"], item, &format!("{at}[{i}]"))),
            Value::Object(fields) => {
                let missing =
                    schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).find(|k| !fields.contains_key(*k));
                if let Some(k) = missing {
                    return Some(format!("{at}: no `{k}`"));
                }
                fields.iter().find_map(|(k, field)| {
                    let sub = schema["properties"].get(k).or_else(|| schema.get("additionalProperties"))?;
                    misfit(sub, field, &format!("{at}.{k}"))
                })
            }
            _ => None,
        }
    }

    /// What the methods return fits what their output schemas say, on fake Android devices and for
    /// the listings every host answers.
    #[test]
    fn results_fit_their_output_schemas() {
        use sim_android::testing::fake_emulator;
        let (mut s, root) = short_android_session("outputs");
        fake_adb(&root);
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        let created = call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let mut checked = vec![("create", created)];
        let _fake = fake_emulator(s.android.backend(), "pixel");
        let d = "pixel";
        for (method, p) in [
            ("help", json!({})),
            ("identity", json!({})),
            ("host", json!({})),
            ("devices_usage", json!({})),
            ("form_factors", json!({})),
            ("devices", json!({})),
            ("runtimes", json!({"platform": "android"})),
            ("screen", json!({"device": d})),
            ("screenshot", json!({"device": d})),
            ("contrast_check", json!({"device": d})),
            ("info", json!({"device": d})),
            ("apps", json!({"device": d})),
            ("launch", json!({"device": d, "bundle_id": "com.example.app"})),
            ("tap", json!({"device": d, "x": 1, "y": 2})),
            ("swipe", json!({"device": d, "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 1})),
            ("scroll", json!({"device": d, "x": 100, "y": 200, "dx": 0, "dy": 50})),
            ("pinch", json!({"device": d, "direction": "out", "duration_ms": 20})),
            ("multi_touch", json!({"device": d, "action": "tap"})),
            ("drag_path", json!({"device": d, "points": [{"x": 10, "y": 10}, {"x": 20, "y": 30, "duration_ms": 20}]})),
            ("drag_and_drop", json!({"device": d, "from": {"x": 10, "y": 10}, "to": {"x": 20, "y": 300}})),
            ("type", json!({"device": d, "text": "a"})),
            ("button", json!({"device": d, "button": "back"})),
            ("location", json!({"device": d, "latitude": 1.0, "longitude": 2.0})),
            ("rotate", json!({"device": d})),
            ("console", json!({"device": d, "command": "help"})),
            ("boot_many", json!({"devices": [d], "timeout_s": 20})),
            ("boot_many", json!({"devices": [d], "timeout_s": 20, "admission": "wait"})),
            ("boot", json!({"device": d, "timeout_s": 20})),
            ("admission_check", json!({"platform": "android", "count": 2})),
        ] {
            if let Ok(v) = call(&mut s, method, &p) {
                checked.push((method, v));
            }
        }
        for (method, v) in &checked {
            let schema = crate::output_schema(method).expect(method);
            assert_eq!(misfit(&schema, v, method), None, "{method} returned {v}");
        }
        let names: Vec<&str> = checked.iter().map(|(m, _)| *m).collect();
        for method in [
            "help",
            "identity",
            "host",
            "devices_usage",
            "form_factors",
            "devices",
            "create",
            "screen",
            "info",
            "tap",
            "scroll",
            "admission_check",
            "boot",
        ] {
            assert!(names.contains(&method), "{method} wasn't checked: {names:?}");
        }
        // The check can fail.
        assert!(misfit(&crate::output_schema("screen").expect("screen"), &json!({"width": "1"}), "screen").is_some());
        assert!(misfit(&crate::output_schema("tap").expect("tap"), &json!([]), "tap").is_some());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn boot_many_takes_one_platform_per_call() {
        let (mut s, root) = android_session("boot-many-mixed");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": mobile})).expect("pixel");
        let ios = crate::ios::selection_infos(&mut s.ios).unwrap_or_default();
        if let Some(sim) = ios.first() {
            let err = call(&mut s, "boot_many", &json!({"devices": ["pixel", sim.udid]})).expect_err("mixed");
            assert_eq!(
                err,
                format!("`boot_many` boots one platform's devices per call: `pixel` is an Android device and `{}` an iOS one", sim.udid)
            );
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn android_clones_come_from_a_stopped_golden() {
        let (mut s, root) = short_android_session("clone");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "golden", "system_image": mobile})).expect("golden");
        let err = call(&mut s, "clone", &json!({"device": "golden", "name": "farm-1"})).expect_err("never booted");
        assert_eq!(err, "golden has no simee user data yet (boot it once with emu, then stop it)");
        // As if it had booted under simee once and stopped.
        let disks = emu_avd::state_dir(&root.join("avd/golden.avd"));
        std::fs::create_dir_all(&disks).expect("simee");
        std::fs::write(disks.join("userdata.img"), b"settled").expect("userdata");
        let clone = call(&mut s, "clone", &json!({"device": "golden", "name": "farm-1"})).expect("clone");
        assert_eq!((clone["udid"].as_str(), clone["platform"].as_str()), (Some("farm-1"), Some("android")));
        assert_eq!(std::fs::read(emu_avd::state_dir(&root.join("avd/farm-1.avd")).join("userdata.img")).expect("cloned"), b"settled");
        assert!(call(&mut s, "clone", &json!({"device": "golden"})).expect_err("no name").contains("name"));
        // A running golden is refused before anything is copied.
        let _fake = sim_android::testing::fake_emulator(s.android.backend(), "golden");
        let err = call(&mut s, "clone", &json!({"device": "golden", "name": "farm-2"})).expect_err("running");
        assert_eq!(err, "golden must be shut down to clone it");
        call(&mut s, "delete", &json!({"device": "farm-1"})).expect("delete the clone");
        std::fs::remove_dir_all(root).ok();
    }

    /// The bundle methods (#421) and `fold`/`rotate` are on both platforms; the generated docs would follow a change
    /// silently, so this pins it.
    #[test]
    fn the_bundle_methods_are_on_both_platforms() {
        for method in ["export", "import", "fold", "rotate"] {
            assert!(METHODS.iter().any(|(m, ..)| *m == method), "{method} is in the table");
            assert_eq!(platforms(method), Platform::ALL, "{method}");
        }
    }

    #[test]
    fn android_devices_export_to_bundles_and_import_under_new_names() {
        let (mut s, root) = short_android_session("bundle");
        let sys = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::write(
            sys.join("source.properties"),
            "Pkg.Revision=7\nAndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\nSystemImage.Abi=arm64-v8a\n",
        )
        .expect("props");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "golden", "system_image": mobile})).expect("golden");
        let to = root.join("golden.tar");
        let err = call(&mut s, "export", &json!({"device": "golden", "to": to})).expect_err("never booted");
        assert!(err.contains("no simee user data"), "{err}");
        let disks = emu_avd::state_dir(&root.join("avd/golden.avd"));
        std::fs::create_dir_all(&disks).expect("simee");
        std::fs::write(disks.join("userdata.img"), b"settled").expect("userdata");
        let ex = call(&mut s, "export", &json!({"device": "golden", "to": to})).expect("export");
        assert_eq!(ex["summary"]["form"].as_str(), Some("tar"));
        assert_eq!(ex["identity"]["android"]["api"], "36");
        assert_eq!((ex["captures"]["ram"].as_bool(), ex["resume"].as_str()), (Some(false), Some("cold-boot")));
        let im = call(&mut s, "import", &json!({"from": to, "name": "copy"})).expect("import");
        assert_eq!((im["device"]["udid"].as_str(), im["device"]["platform"].as_str()), (Some("copy"), Some("android")));
        assert_eq!((im["exported_as"].as_str(), im["guest_identity"]["on_import"].as_str()), (Some("golden"), Some("duplicated")));
        assert_eq!((im["mismatch"].is_null(), im["dropped"].as_array().map(Vec::len)), (true, Some(0)));
        let bad = call(&mut s, "import", &json!({"from": to, "name": "copy3", "allow_mismatch": "yes"})).expect_err("bool");
        assert!(bad.contains("allow_mismatch"), "{bad}");
        assert_eq!(std::fs::read(emu_avd::state_dir(&root.join("avd/copy.avd")).join("userdata.img")).expect("imported"), b"settled");
        let err = call(&mut s, "import", &json!({"from": to, "name": "copy2", "platform": "ios"})).expect_err("ios");
        assert_eq!(err, "the bundle is an Android device's, not an iOS one");
        // A running device is refused before anything is written.
        let _fake = sim_android::testing::fake_emulator(s.android.backend(), "golden");
        let err = call(&mut s, "export", &json!({"device": "golden", "to": root.join("again.tar")})).expect_err("running");
        assert_eq!(err, "golden must be shut down to export it");
        assert!(!root.join("again.tar").exists());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn android_xr_devices_take_xr_controls() {
        let (mut s, root) = android_session("xr");
        let xr = "system-images;android-34;google-xr;arm64-v8a";
        let headset = call(&mut s, "create", &json!({"platform": "android", "name": "headset", "system_image": xr})).expect("headset");
        assert_eq!((headset["form_factor"].as_str(), headset["sub_platform"].as_str()), (Some("vision"), Some("androidxr")));
        let wear = "system-images;android-34;android-wear;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "watch", "system_image": wear})).expect("watch");
        assert_eq!(call(&mut s, "screen", &json!({"device": "headset"})).expect("screen"), json!({"width": 2560, "height": 2558}));
        let visions = call(&mut s, "devices", &json!({"form_factor": "vision", "platform": "android"})).expect("visions");
        assert_eq!(visions.as_array().map(Vec::len), Some(1));

        let rotate = json!({"device": "headset", "action": "rotate", "x": 0, "y": 0.5, "z": 0});
        assert_eq!(call(&mut s, "xr", &rotate).expect_err("stopped"), "headset isn't running; boot it first");
        let err = call(&mut s, "xr", &json!({"device": "watch", "action": "recenter"})).expect_err("not XR");
        assert_eq!(err, "XR controls need an Android XR device; watch is Wear OS · Watch");
        let err = call(&mut s, "xr", &json!({"device": "headset", "action": "teleport"})).expect_err("unknown action");
        assert!(err.starts_with("xr: unknown variant `teleport`"), "{err}");
        let err = call(&mut s, "xr", &json!({"device": "headset", "action": "options", "environment": "day"})).expect_err("missing");
        assert!(err.contains("missing field `passthrough`"), "{err}");

        // The headset has no touchpad (the display glasses do); parameters are checked first.
        let mut pad = |p: Value| call(&mut s, "touchpad", &p);
        let err = pad(json!({"device": "headset", "x": 1, "y": 2})).expect_err("no touchpad");
        assert!(err.starts_with("headset has no touchpad"), "{err}");
        assert_eq!(pad(json!({"device": "headset", "x": 1})).expect_err("y"), "missing number parameter `y`");
        assert_eq!(pad(json!({"device": "headset", "x": -1, "y": 2})).expect_err("negative"), "`x` must be a whole number");
        assert_eq!(
            pad(json!({"device": "headset", "x": 1, "y": 2, "to_x": 3})).expect_err("half a swipe"),
            "a swipe needs both `to_x` and `to_y`"
        );
        assert_eq!(
            pad(json!({"device": "headset", "x": 1, "y": 2, "phase": "hold"})).expect_err("phase"),
            "unknown phase `hold` (down, move, up, tap)"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn vehicle_is_for_automotive_devices() {
        let (mut s, root) = android_session("vehicle");
        let car = root.join("sdk/system-images/android-34/android-automotive/arm64-v8a");
        std::fs::create_dir_all(&car).expect("image dir");
        std::fs::write(car.join("system.img"), b"s").expect("system.img");
        std::fs::write(car.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=android-automotive\n").expect("props");
        let made = call(
            &mut s,
            "create",
            &json!({"platform": "android", "name": "car", "system_image": "system-images;android-34;android-automotive;arm64-v8a"}),
        )
        .expect("car");
        assert_eq!(made["form_factor"], "auto");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("phone");

        let err = call(&mut s, "vehicle", &json!({"device": "phone"})).expect_err("not a car");
        assert!(err.starts_with("the vehicle HAL needs a device with Automotive head unit; phone is Android · Phone"), "{err}");
        let err = call(&mut s, "vehicle", &json!({"device": "car", "property": "warp", "value": 1})).expect_err("unknown property");
        assert!(err.contains("unknown vehicle property `warp`"), "{err}");
        let err = call(&mut s, "vehicle", &json!({"device": "car", "property": "gear", "value": "fast"})).expect_err("bad value");
        assert!(err.contains("isn't a Int32 value for GEAR_SELECTION"), "{err}");
        assert_eq!(call(&mut s, "vehicle", &json!({"device": "car", "value": 1})).expect_err("no property"), "give the `property` to set");
        let err = call(&mut s, "vehicle", &json!({"device": "car", "property": "gear", "value": "drive"})).expect_err("stopped");
        assert_eq!(err, "car isn't running; boot it first");
        let err = call(&mut s, "vehicle", &json!({"device": "car", "property": "speed", "area_id": [1]})).expect_err("bad area");
        assert_eq!(err, "`area_id` must be a 32-bit number");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn form_factors_lists_the_matrix_with_reasons() {
        let mut s = Session::default();
        let all = call(&mut s, "form_factors", &Value::Null).expect("matrix");
        assert_eq!(all.as_array().map(Vec::len), Some(14));
        let fold = call(&mut s, "form_factors", &json!({"form_factor": "foldable"})).expect("foldable");
        let ios = fold.as_array().and_then(|a| a.iter().find(|x| x["platform"] == "ios")).expect("ios row");
        // The iPhone Duo: iOS's foldable, closed on its outer screen.
        assert_eq!((ios["supported"].as_bool(), ios["sub_platform"].as_str()), (Some(true), Some("ios")));
        assert_eq!(ios["profile"]["fold"]["folded_width"], 1398);
        let watch = call(&mut s, "form_factors", &json!({"form_factor": "watch", "platform": "ios"})).expect("watch");
        assert_eq!(watch[0]["sub_platform"], "watchos");
        assert_eq!(watch[0]["inputs"][1]["label"], "Digital Crown");
        assert_eq!(watch[0]["profile"]["shape"], "rounded");
        let xr = call(&mut s, "form_factors", &json!({"form_factor": "vision", "platform": "android"})).expect("Android XR");
        assert_eq!((xr[0]["supported"].as_bool(), xr[0]["sub_platform"].as_str()), (Some(true), Some("androidxr")));
        assert_eq!(xr[0]["inputs"][0]["label"], "Eye tracking");
        assert_eq!((xr[0]["profile"]["width"].as_u64(), xr[0]["profile"]["height"].as_u64()), (Some(2560), Some(2558)));
        assert!(all.as_array().expect("rows").iter().all(|r| r["supported"] == true), "every pair exists: {all}");
        let err = call(&mut s, "form_factors", &json!({"form_factor": "laptop"})).expect_err("unknown");
        assert!(err.contains("phone, tablet, foldable, watch, tv, auto, vision"), "{err}");
        assert!(call(&mut s, "devices", &json!({"platform": "windows"})).expect_err("unknown").contains("android or ios"));
        // An iOS foldable passes the matrix; whether `y` is one is the device type's to say.
        let err = call(&mut s, "create", &json!({"name": "x", "device_type": "y", "runtime": "z", "form_factor": "foldable"}));
        assert!(!err.expect_err("no such type").contains("not supported on iOS"));
    }

    /// The parameters a dispatcher's "missing" error names: "missing number parameter `x`",
    /// "xr: missing field `action`", "give `angle` (0-180) or `posture`". Empty for any other error.
    fn missing_names(error: &str) -> Vec<String> {
        let tail = if let Some(at) = error.find("missing ") {
            &error[at..]
        } else if error.starts_with("give `") {
            error
        } else {
            return Vec::new();
        };
        let mut ticks = tail.split('`').skip(1).step_by(2).map(str::to_owned);
        if tail.starts_with("give") { ticks.collect() } else { ticks.next().into_iter().collect() }
    }

    /// A value of the type the schema gives a parameter, to get past its "missing" error.
    fn dummy(schema: &Value) -> Value {
        if let Some(first) = schema["enum"].get(0).or(schema["examples"].get(0)) {
            return first.clone();
        }
        match schema["type"].as_str() {
            Some("number" | "integer") => json!(1),
            Some("boolean") => json!(true),
            Some("array") => json!(["a"]),
            Some("object") => json!({}),
            _ => json!("a"),
        }
    }

    /// What probing one method on one dispatcher found.
    #[derive(Debug, PartialEq)]
    enum Probe {
        /// The dispatcher checked this method's parameters: every parameter it reported missing is
        /// required or a member of a group of alternatives, a call with the schema's required
        /// fields (and one member of each group it asked for) wasn't refused for a missing one,
        /// and dropping any required field made it say that field was missing (or the call worked).
        Probed,
        /// The dispatcher refused before it read parameters (no such hardware, a platform or form
        /// factor it doesn't serve, a state): nothing is known.
        Unprobed(String),
    }

    /// Parameters that keep a probe from waiting: with none, `settle` polls the fake guest for its
    /// whole default timeout (it never quiets) and `shake` plays its full second. The probe is about which parameters a method
    /// requires, not what they do.
    fn quick(method: &str) -> Vec<(&'static str, Value)> {
        match method {
            "settle" => vec![("window_s", json!(0)), ("cpu_pct", json!(1000)), ("timeout_s", json!(30))],
            "shake" => vec![("duration_ms", json!(0))],
            // Without a platform these also ask the Apple tooling, which runs `xcodes` over the network.
            "tooling_inventory" | "tooling_check" | "storage" => vec![("platform", json!("android"))],
            // A plan (the default dry run) over Android's stubs: it deletes nothing.
            "reclaim" => vec![("platform", json!("android")), ("broken", json!(true))],
            // A pinch needs one of direction, scale or both distances; none is required alone.
            "pinch" => vec![("direction", json!("out")), ("duration_ms", json!(1))],
            // Its press and target are points, not the empty object the schema's type gives.
            "drag_and_drop" => vec![("from", json!({"x": 10, "y": 10})), ("to", json!({"x": 10, "y": 300}))],
            _ => Vec::new(),
        }
    }

    /// Drives `method` on the Android dispatcher, on the running fake device `device`, from the
    /// schema's required fields.
    fn probe_android(s: &mut Session, method: &str, device: &str) -> Probe {
        let schema = crate::input_schema(method).expect("schema");
        let members: Vec<String> = crate::schema::one_of(method).into_iter().flatten().collect();
        let required: Vec<String> =
            schema["required"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        let mut params = json!({});
        if schema["properties"].get("device").is_some() {
            params["device"] = json!(device);
        }
        for name in required.iter().filter(|n| *n != "device") {
            params[name] = dummy(&schema["properties"][name]);
        }
        for (name, value) in quick(method) {
            assert!(schema["properties"].get(name).is_some(), "`{method}` has no `{name}` to keep its probe quick");
            params[name] = value;
        }
        // Give the parameters the dispatcher asks for beyond the required ones: each must be a member of
        // a group of alternatives, or the schema leaves out something every call needs.
        let mut added: Vec<String> = Vec::new();
        let mut last = call(s, method, &params);
        for _ in 0..8 {
            let Err(error) = &last else { break };
            let names = missing_names(error);
            let fresh: Vec<&String> = names.iter().filter(|n| params.get(n.as_str()).is_none()).collect();
            let Some(&first) = fresh.first() else { break };
            for name in &names {
                assert!(
                    required.contains(name) || members.contains(name),
                    "`{method}` refuses a call with its required fields {required:?} for a missing `{name}` ({error}): the schema must require it or group it"
                );
            }
            params[first] = dummy(&schema["properties"][first]);
            added.push(first.clone());
            last = call(s, method, &params);
        }
        for group in crate::schema::one_of(method) {
            let given = added.iter().filter(|n| group.contains(n)).count();
            assert!(given <= 1, "`{method}` needed more than one of {group:?}: they are not alternatives");
        }
        assert!(added.iter().all(|n| members.contains(n)), "`{method}`: {added:?}");
        let refused = last
            .as_ref()
            .err()
            .is_some_and(|e| !missing_names(e).is_empty() && missing_names(e).iter().all(|n| params.get(n.as_str()).is_none()));
        assert!(!refused, "`{method}` still refuses {params} for a missing parameter: {last:?}");
        // Drop each required field in turn: the dispatcher must say it is missing, or (when the whole
        // call was refused before parameters) tell nothing.
        let mut confirmed = 0;
        let others: Vec<&String> = required.iter().filter(|n| *n != "device").collect();
        for name in &others {
            let mut without = params.clone();
            without.as_object_mut().map(|o| o.remove(name.as_str()));
            match call(s, method, &without) {
                Ok(_) => panic!("`{method}` works without `{name}`, but its schema requires it"),
                Err(error) if missing_names(&error).contains(name) => confirmed += 1,
                Err(_) => {}
            }
        }
        if last.is_ok() || (!others.is_empty() && confirmed == others.len()) {
            Probe::Probed
        } else {
            Probe::Unprobed(format!("{:?}", last.err()))
        }
    }

    /// Methods the Android dispatcher serves that this test must not run, and why.
    const NOT_RUN_ON_ANDROID: &[(&str, &str)] = &[
        ("erase", "refuses a running device, and reads no parameters"),
        (
            "observe",
            "takes only `device` and starts the device's UI reader, which the shared fake adb can't run: observe/tests.rs runs it on a fake reader",
        ),
        ("watch", "every parameter is optional and it starts the device's UI reader: observe/tests.rs runs it on a fake reader"),
        (
            "accessibility",
            "every parameter is optional, so it would read the fake adb's host sh: android_settings.rs runs it on a fake guest",
        ),
        ("accessibility_reset", "it takes no parameters: android_settings.rs runs it on a fake guest"),
        (
            "crash_reports",
            "runs `dumpsys dropbox` in the guest, which the shared fake adb's host sh lacks: android_crash.rs runs it on a fake guest",
        ),
        (
            "record_start",
            "starts an encoder on the device's frames and writes a recording: record.rs runs it on fakes and on the synthetic display",
        ),
        (
            "record_stop",
            "with `device` it always refuses, naming the takes; with `id` it needs a take: record/ring_tests.rs and tests.rs run both",
        ),
        ("record_save", "needs an armed ring, which starts an encoder: record/ring_tests.rs runs it on fakes"),
        ("farm_ceiling", "writes the host's farm state: the farm tests run it on a directory of their own"),
        ("boot", "starts or stops emulators: the fake's advertisement names this process"),
        ("boot_many", "starts emulators"),
        (
            "scene_play",
            "wants a `script`, a `demo`, `stop` or `status`, none required alone, and plays on a clock: scene_play/tests.rs runs it",
        ),
        ("shutdown", "signals the advertised process, which is this one"),
        ("delete", "refuses a running device before it reads parameters"),
        ("create", "its required parameters depend on `platform`, and it creates a device"),
        ("clone", "creates a device from a golden that has booted"),
        ("ls", "without a path it lists the device's `/`, in no app's container; android_files.rs runs it on the files fake"),
        ("du", "without a path it sizes the device's `/`, in no app's container; android_files.rs runs it on the files fake"),
        (
            "car_start",
            "every parameter is optional (read by `start_options`), and the call needs the DHU, Android Auto and its server: android_car.rs runs it on a fake DHU",
        ),
        ("car_stop", "it takes only `device` and needs a head unit: android_car.rs runs it on a fake DHU"),
        ("kill", "the probe's pid is 1, init, which kill refuses without force (its own tests read its parameters)"),
        ("link", "takes `devices`, not `device`, and a headset-phone pair: links.rs runs it on its fakes"),
        ("link_status", "refuses a device in no link before it reads more: links.rs runs it on its fakes"),
        ("mem_leaks", "needs a running app (the probe's `a` is no package): android_mem.rs runs it on the fake"),
        (
            "profile_vm",
            "every parameter is optional, and it samples a running emu's vCPUs for whole seconds: android_vm_profile.rs tests its options and report",
        ),
        ("mem_heap", "needs a running app (the probe's `a` is no package): android_mem.rs runs it on the fake"),
        ("mem_vmmap", "needs a running app (the probe's `a` is no package): android_mem.rs runs it on the fake"),
        ("mem_meminfo", "needs a running app (the probe's `a` is no package): android_mem.rs runs it on the fake"),
        ("mem_alloc_sites", "needs a running app (the probe's `a` is no package): android_mem.rs runs it on the fake"),
        (
            "network_flows",
            "every parameter is optional, and it lists the inspection proxy's log, which needs network_inspect on: android_net.rs runs it",
        ),
        (
            "network_mock",
            "its rules are read as the mock rule format, and they go to the inspection proxy network_inspect starts: android_net.rs runs it",
        ),
        ("network_mocks", "it lists the inspection proxy's rules, which needs network_inspect on: android_net.rs runs it"),
        (
            "network_breakpoints",
            "its rules are read as the breakpoint format, and they go to the inspection proxy network_inspect starts: android_net.rs runs it",
        ),
        ("network_paused", "it lists what the inspection proxy's breakpoints hold, which needs network_inspect on: android_net.rs runs it"),
        (
            "network_release",
            "it names a hold the inspection proxy's breakpoints made, which needs network_inspect on: android_net.rs runs it",
        ),
    ];

    /// The parameters an iOS dispatcher arm reads with `need_*` or reports missing, found in its
    /// source: the iOS backend only builds on macOS, so on other hosts this is the nearest thing to
    /// running it. Arms that hand `p` to a helper (`tap_samples(p)`) read nothing here; the Android
    /// probe covers the helpers the platforms share.
    fn ios_arm_reads(source: &str, method: &str) -> Vec<String> {
        let quoted = format!("\"{method}\"");
        let starts_arm = |line: &str| line.starts_with("        \"") && line.contains("=>") && !line.starts_with("         ");
        let mut reads = Vec::new();
        let mut in_arm = false;
        for line in source.lines() {
            if starts_arm(line) {
                in_arm = line.split("=>").next().is_some_and(|names| names.split('|').any(|n| n.trim() == quoted));
            } else if line.starts_with("        _ =>") || line.starts_with("        other =>") || line == "    }" {
                in_arm = false;
            }
            if !in_arm {
                continue;
            }
            for marker in ["need_str(p, \"", "need_f64(p, \"", "need_bool(p, \"", "parameter `", "missing parameter `"] {
                let mut rest = line;
                while let Some(at) = rest.find(marker) {
                    rest = &rest[at + marker.len()..];
                    let end = rest.find(['"', '`']).unwrap_or(rest.len());
                    let name = rest[..end].to_owned();
                    if !name.is_empty() && !reads.contains(&name) {
                        reads.push(name);
                    }
                }
            }
        }
        reads
    }

    /// Every method's schema agrees with its dispatchers about what is required:
    ///
    /// - Android: each method its dispatcher serves is driven on a running fake device, in both
    ///   directions ([`Probe::Probed`]). A method the dispatcher refuses before reading parameters
    ///   isn't counted as probed; each such one is listed here with why, and a method that stops
    ///   needing to be listed fails until it is taken off.
    /// - iOS: its dispatcher only builds on macOS, and the Linux stub refuses every device method
    ///   before reading parameters, so the iOS arms' own `need_*` reads are scanned from the source:
    ///   each must be required or in a group of alternatives in the schema.
    #[test]
    fn the_schema_requires_what_the_dispatchers_require() {
        use sim_android::testing::fake_emulator;
        use sim_core::form_factor::FormFactor;
        // The tooling, perf, recording, environment and finish methods keep state: in this process's
        // own folders, never the user's, and with or without a `HOME` (#1580).
        crate::isolate_for_tests();
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-schema-{}", std::process::id()));
        let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sdk).expect("image dir");
        std::fs::write(sdk.join("system.img"), b"s").expect("system.img");
        std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        // A watch and a car: the methods that need their hardware are refused on a foldable before
        // their parameters are read.
        for (dir, tag, build_prop) in [
            ("android-34/android-wear/arm64-v8a", "android-wear", ""),
            ("android-34-ext9/android-automotive/arm64-v8a", "android-automotive", "ro.product.name=sdk_car_arm64\n"),
        ] {
            let d = root.join("sdk/system-images").join(dir);
            std::fs::create_dir_all(&d).expect("image dir");
            std::fs::write(d.join("system.img"), b"s").expect("system.img");
            std::fs::write(d.join("source.properties"), format!("AndroidVersion.ApiLevel=34\nSystemImage.TagId={tag}\n")).expect("props");
            if !build_prop.is_empty() {
                std::fs::write(d.join("build.prop"), build_prop).expect("build.prop");
            }
        }
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("create");
        android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        android.create("car", "system-images;android-34-ext9;android-automotive;arm64-v8a", None).expect("car");
        // The app methods run adb: the fake one, so the probe never reaches a host's.
        sim_android::testing::fake_adb(&android);
        // The tooling methods read the SDK's repository manifests: fresh ones in the download cache
        // keep them off the network (curl would run for each method otherwise).
        let sdk_handle = emu_sdk::Sdk::new(root.join("sdk")).expect("sdk");
        for (url, body) in [
            (emu_sdk::repository_url(), include_str!("../../emu-sdk/testdata/repository2-3.xml")),
            (
                emu_sdk::sites_url(),
                r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1"></common:site-list>"#,
            ),
        ] {
            let cache = sdk_handle.cache_path(&url);
            std::fs::create_dir_all(cache.parent().expect("downloads")).expect("downloads dir");
            std::fs::write(cache, body).expect("manifest");
        }
        // One fake emulator is advertised at a time (its advertisement is named for this process).
        let mut fakes = vec![fake_emulator(&android, "fold")];
        let mut advertised = "fold";
        let backend = android.clone();
        let mut s = Session::with_android(android);

        let (mut probed, mut unprobed) = (Vec::new(), Vec::new());
        for (method, ..) in METHODS {
            if !platforms(method).contains(&Platform::Android) || NOT_RUN_ON_ANDROID.iter().any(|(m, _)| m == method) {
                continue;
            }
            let device = match *method {
                "rotary" => "watch",
                "vehicle" => "car",
                _ => "fold",
            };
            if device != advertised {
                fakes.push(fake_emulator(&backend, device));
                advertised = device;
            }
            match probe_android(&mut s, method, device) {
                Probe::Probed => probed.push(*method),
                Probe::Unprobed(why) => unprobed.push((*method, why)),
            }
        }
        assert!(
            unprobed.is_empty(),
            "the Android dispatcher refused these before reading their parameters, so nothing is known: {unprobed:?}"
        );
        // The probe reaches parameter checks (a method it didn't would be in `unprobed`).
        for method in [
            "tap",
            "swipe",
            "scroll",
            "touch",
            "button",
            "type",
            "key",
            "select",
            "location",
            "rotate",
            "rotary",
            "fold",
            "console",
            "touchpad",
            "stylus",
            "xr",
            "vehicle",
            "screen",
            "screenshot",
            "info",
            "devices",
        ] {
            assert!(probed.contains(&method), "{method} should be probed: {probed:?}");
        }
        for (method, _) in NOT_RUN_ON_ANDROID {
            assert!(METHODS.iter().any(|(m, ..)| m == method), "{method} is not a method");
        }

        // The iOS dispatcher's reads, from its source.
        let source = include_str!("ios.rs");
        let mut scanned = 0;
        for (method, ..) in METHODS {
            if !platforms(method).contains(&Platform::Ios) {
                continue;
            }
            let schema = crate::input_schema(method).expect("schema");
            let members: Vec<String> = crate::schema::one_of(method).into_iter().flatten().collect();
            let reads = ios_arm_reads(source, method);
            scanned += usize::from(!reads.is_empty());
            for name in reads.iter().filter(|n| *n != "device") {
                let required = schema["required"].as_array().is_some_and(|r| r.iter().any(|v| v == name.as_str()));
                // A parameter only iOS reads (`create`'s `device_type`) is optional in the schema and says so.
                let ios_only = schema["properties"][name]["description"].as_str().is_some_and(|d| d.contains("iOS only"));
                assert!(
                    required || members.contains(name) || ios_only,
                    "the iOS `{method}` arm reads `{name}` as required, but its schema doesn't ({reads:?})"
                );
            }
        }
        // The scan finds real reads: `launch`'s bundle id, `defaults_write`'s key.
        assert!(ios_arm_reads(source, "launch").contains(&"bundle_id".to_owned()));
        assert!(ios_arm_reads(source, "defaults_write").contains(&"domain".to_owned()));
        assert!(scanned >= 20, "{scanned} methods with reads");
        std::fs::remove_dir_all(root).ok();
    }

    /// The memory tools (#183) take an app by bundle id or pid; `mem_leaks`, `mem_heap` and
    /// `mem_vmmap` run on both platforms (#415), `mem_history` only on iOS, refused on an Android
    /// device with the platform it works on and why.
    #[test]
    fn memory_tools_take_an_app_and_mem_history_is_ios_only() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        let (mut s, root) = android_session("mem");
        let mobile = "system-images;android-36;google_apis;arm64-v8a";
        call(&mut s, "create", &json!({"platform": "android", "name": "phone", "system_image": mobile})).expect("phone");
        for method in ["mem_leaks", "mem_heap", "mem_vmmap", "mem_history"] {
            let row = help.as_array().and_then(|a| a.iter().find(|m| m["method"] == method)).unwrap_or_else(|| panic!("{method}"));
            let err = call(&mut s, method, &json!({"device": "phone", "bundle_id": "com.example"})).expect_err(method);
            if method == "mem_history" {
                assert_eq!(row["platforms"], json!(["ios"]), "{method}");
                assert!(err.starts_with("`mem_history` isn't available on Android devices (it works on iOS): "), "{err}");
            } else {
                // Android runs it: a device that isn't booted is the refusal.
                assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
                assert!(err.contains("isn't running"), "{method}: {err}");
            }
            let schema = crate::input_schema(method).expect("schema");
            assert_eq!(crate::schema::one_of(method), [["bundle_id", "pid"]], "{method}");
            assert_eq!(schema["properties"]["pid"]["type"], "integer", "{method}");
            assert_eq!(schema["properties"]["raw"]["type"], "boolean", "{method}");
        }
        // Both platforms take the same parameters; what only one reads says so.
        let leaks = crate::input_schema("mem_leaks").expect("schema");
        assert_eq!(leaks["properties"]["timeout_s"]["default"], 120);
        let heap = crate::input_schema("mem_heap").expect("schema");
        assert_eq!(
            (heap["properties"]["gc_first"]["description"].as_str(), heap["properties"]["gc_first"]["default"].as_bool()),
            (Some("Android only"), Some(true))
        );
        assert_eq!(heap["properties"]["record"]["type"], "string");
        let history = crate::input_schema("mem_history").expect("schema");
        assert_eq!(history["required"], json!(["device", "address"]));
        let launch = crate::input_schema("launch").expect("schema");
        assert_eq!(launch["properties"]["malloc_stack_logging"]["type"], "boolean");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn goldens_are_labeled_and_their_options_checked() {
        let g = sim_core::ios_golden::Golden {
            udid: "U-1".into(),
            name: "simee golden iPhone 17 iOS 27.2".into(),
            device_type: "com.apple.CoreSimulator.SimDeviceType.iPhone-17".into(),
            runtime: "com.apple.CoreSimulator.SimRuntime.iOS-27-2".into(),
            runtime_build: "24B8117".into(),
            xcode: None,
            created_unix: 7,
            set: None,
        };
        let mut v = json!({"udid": "U-1"});
        put_golden(&mut v, Some(&g));
        assert_eq!(v["golden"]["runtime_build"], "24B8117");
        let mut plain = json!({"udid": "U-2"});
        put_golden(&mut plain, None);
        assert!(plain.get("golden").is_none());
        let (mut s, root) = android_session("golden-options");
        let e = call(&mut s, "boot_many", &json!({"devices": ["pixel"], "count": 2})).expect_err("count alone");
        assert!(e.contains("`count` goes with `clone_from`"), "{e}");
        let e = call(&mut s, "boot_many", &json!({"clone_from": "g", "count": 2, "platform": "android"})).expect_err("android");
        assert!(e.contains("iOS golden"), "{e}");
        let e = call(&mut s, "golden_ensure", &json!({"device_type": "x", "runtime": "y", "platform": "android"})).expect_err("android");
        assert!(e.contains("iOS's"), "{e}");
        let _ = std::fs::remove_dir_all(root);
    }
}
