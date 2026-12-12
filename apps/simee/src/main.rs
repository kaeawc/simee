//! simee: create, boot and drive iOS simulator devices and Android emulator devices.
//!
//! Every device command is a call into the API's method table (`sim-api`), the same code the
//! socket server and the desktop window run; this file only parses arguments and prints results.
//! When a server (`simee serve`) of this build and environment answers on the default socket,
//! commands go to it, so they reuse its service connection and per-device input connections;
//! otherwise (and always for `boot`, see `sim_api::IN_CALLER`) they run in this process. The
//! output is the same either way.

mod a11y_cli;
mod autostart;
mod create_cli;
mod desktop_cli;
mod doctor;
mod fast_args;
mod license_cli;
mod mcp_install;
mod mcp_safety;
mod memory_cli;
mod observe_cli;
mod perf_cli;
mod prefs_cli;
mod record_cli;
mod storage_cli;
mod stream_cli;
mod tooling_cli;

use std::io::Write;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use sim_core::device::DeviceInfo;
use sim_core::screenshot::Format;

#[derive(Parser)]
#[command(name = "simee", version, about = "Create, boot and drive iOS simulator and Android emulator devices")]
struct Cli {
    /// Run the command in this process even when a server is listening on the default socket
    /// (also `SIMEE_IN_PROCESS=1`).
    #[arg(long)]
    in_process: bool,
    /// When no server answers on the socket, start `simee serve` there (detached, recorded in the
    /// state directory) and send this and later commands to it (also `SIMEE_AUTOSTART=1`). See
    /// docs/cli.md "Auto-start".
    #[arg(long)]
    autostart: bool,
    /// Say on stderr where each command runs and, when not on the server, why (also
    /// `SIMEE_VERBOSE=1`). `SIMEE_REQUIRE_SERVER=1` makes a command that could have gone to a
    /// server fail instead of running here.
    #[arg(long, global = true)]
    verbose: bool,
    /// The iOS device set to work in: a directory of simulators, as `simctl --set` takes (`create`
    /// makes it). Its devices boot with no Simulator.app window. Default: `$SIMEE_IOS_DEVICE_SET`,
    /// else the default set; `--set ''` is the default set. For `serve` and `mcp`, set
    /// `SIMEE_IOS_DEVICE_SET` instead.
    #[arg(long, global = true, value_name = "DIR")]
    set: Option<String>,
    /// Act as this lease owner (`device-lease`): a device another owner has leased refuses this
    /// command's mutating calls unless it names that owner. Also `SIMEE_LEASE_OWNER`.
    #[arg(long, global = true, value_name = "NAME", env = "SIMEE_LEASE_OWNER")]
    owner: Option<String>,
    #[command(subcommand)]
    command: Cmd,
}

/// Which CPU an iOS settle wait judges (`settle_foreground`).
/// What `simee scene` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum SceneAction {
    Describe,
    Render,
    Locate,
    Tap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum SettleCpu {
    All,
    Foreground,
}

/// How `boot` and `boot_many` heed the host's admission verdict (the API's `admission`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum AdmissionMode {
    /// Boot regardless; the verdict is only reported (the API's default).
    Ignore,
    /// Fail fast, booting nothing, when the host can't take the boot.
    Refuse,
    /// Queue behind earlier boots until the host can take it (bounded by `--admission-timeout`).
    Wait,
}

impl AdmissionMode {
    fn name(self) -> &'static str {
        match self {
            Self::Ignore => "ignore",
            Self::Refuse => "refuse",
            Self::Wait => "wait",
        }
    }
}

/// `simee vision`'s arguments, a struct of their own for the reason `UiUpdatesArgs` gives.
#[derive(clap::Args)]
struct VisionArgs {
    device: String,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
    command: Vec<String>,
}

/// `simee ui-updates`'s arguments. A struct of their own, not fields of a `Cmd` variant: clap
/// builds every variant's arguments in one generated function, and in a debug build each one
/// grows that function's stack frame, which a rejected argument's error walks through (the
/// Windows test thread overflowed at 2 MB).
#[derive(clap::Args)]
struct UiUpdatesArgs {
    device: String,
    /// The app's bundle id (iOS) or package (Android).
    app: String,
    /// iOS: trace (default; the app launched with --ui-trace) or instruments. Android:
    /// inspector (default: simee's agent, a debuggable app) or trace (the runtime's own trace
    /// sections in a Perfetto capture, any app).
    #[arg(long)]
    source: Option<String>,
    /// The window in seconds (default 5; at most 300; Android's trace source: at most 120).
    #[arg(long)]
    duration: Option<f64>,
    /// How many nodes to list (default 50).
    #[arg(long)]
    top: Option<u64>,
    /// Android: a minified app's R8 mapping.txt on this host (inspector).
    #[arg(long)]
    mapping: Option<String>,
    /// Print the result as JSON.
    #[arg(long)]
    json: bool,
}

/// `simee link`'s arguments (boxed in [`Cmd`]: a debug build's parser frames are large).
#[derive(clap::Args)]
struct LinkArgs {
    /// The devices to link (two or more); none with --link.
    #[arg(num_args = 1.., required_unless_present = "link")]
    devices: Vec<String>,
    /// Name the link kind: watch-phone, car-phone, headset-phone or network.
    #[arg(long)]
    kind: Option<String>,
    /// A link that exists already, by id, to set up again.
    #[arg(long)]
    link: Option<String>,
    /// iOS watch-phone: make the watch the phone's active one.
    #[arg(long)]
    active: bool,
    /// headset-phone on Android: a port a device listens on, `<device>=<port>` (repeat for more).
    #[arg(long = "port", value_name = "DEVICE=PORT")]
    ports: Vec<String>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct UnlinkArgs {
    link: Option<String>,
    #[arg(long)]
    device: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct LinksArgs {
    #[arg(long)]
    device: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    /// pending, active or broken.
    #[arg(long)]
    state: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct LinkStatusArgs {
    link: Option<String>,
    #[arg(long)]
    device: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// List devices.
    #[command(visible_alias = "devices")]
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// Only booted devices.
        #[arg(long)]
        booted: bool,
        /// Only this platform's devices: android or ios.
        #[arg(long)]
        platform: Option<String>,
        /// Only this form factor: phone, tablet, foldable, watch, tv, auto, vision.
        #[arg(long)]
        form_factor: Option<String>,
    },
    /// This host against the support matrix: chip, macOS, Xcode, Hypervisor.framework, the host's
    /// health, and which features are on or off and why (docs/development.md "Support matrix").
    Doctor {
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// Run the fixes that need no sudo or Apple ID (installs of Android's SDK pieces), after one
        /// confirmation, then check again.
        #[arg(long)]
        fix: bool,
        /// Answer `--fix`'s confirmation.
        #[arg(long, short = 'y', requires = "fix")]
        yes: bool,
    },
    /// Open the desktop window of this simee's version: one installed beside simee or in its
    /// package's prefix, else (macOS) one in /Applications or ~/Applications, else one fetched
    /// earlier into the state directory, else the release's build, downloaded with the host's curl
    /// after the tooling policy's download class agrees (a prompt; `--yes` answers it), checked
    /// against its SHA-256 and unpacked there. Returns once the window is starting.
    #[command(alias = "desktop")]
    Ui(desktop_cli::DesktopArgs),
    /// Every form factor on every platform: sub-platform and inputs, or why it's unsupported.
    FormFactors {
        #[arg(long)]
        json: bool,
        /// Only this platform: android or ios.
        #[arg(long)]
        platform: Option<String>,
    },
    /// List installed runtimes.
    Runtimes {
        #[arg(long)]
        json: bool,
    },
    /// List device types.
    DeviceTypes {
        #[arg(long)]
        json: bool,
    },
    /// Create a device; prints its UDID (an Android device's UDID is its AVD name).
    ///
    /// iOS: `create NAME DEVICE_TYPE [RUNTIME]`. Android: `create NAME [--system-image
    /// system-images;android-36;google_apis;arm64-v8a]`. Left out, the runtime is the newest
    /// installed one of the device type's OS and the system image is the newest installed one that
    /// fits the form factor (the host ABI first); stderr says which was picked.
    Create {
        name: String,
        /// iOS device type (name or identifier).
        device_type: Option<String>,
        /// iOS runtime: a name, an identifier, or a bare version (`26.5`, `26`, `iOS 26`: the
        /// newest match). Default: the newest installed runtime of the device type's OS.
        runtime: Option<String>,
        /// ios or android. Default: android when --system-image is given, else ios.
        #[arg(long)]
        platform: Option<String>,
        /// Android system image, as an SDK package or a path. Default: the newest installed image
        /// that fits the form factor (the host ABI first). Implies --platform android.
        #[arg(long)]
        system_image: Option<String>,
        /// Fail unless the device type or system image is this form factor; shapes a new AVD.
        #[arg(long)]
        form_factor: Option<String>,
        /// Android: the hardware a new AVD follows, as avdmanager's `-d` (foldables: pixel_fold,
        /// surface_duo).
        #[arg(long)]
        device: Option<String>,
        /// iOS: write a named set of daemons off before the first boot (`automobile`: wallpaper,
        /// widgets and Live Activities, as AutoMobile provisions a simulator; or `slim`).
        #[arg(long)]
        profile: Option<String>,
        /// Link the new device to this one (`simee link`); a link that fails deletes it again.
        #[arg(long)]
        companion: Option<String>,
        /// The link's kind with --companion (watch-phone, headset-phone, ...), inferred when left out.
        #[arg(long, requires = "companion")]
        kind: Option<String>,
        /// Tag the device as made by this (`test`, `lane`), so `simee reclaim --created-by` can tell
        /// it from your own devices. Scripts set `SIMEE_CREATED_BY` once instead.
        #[arg(long, env = "SIMEE_CREATED_BY")]
        created_by: Option<String>,
        /// Install what the device needs and is missing first, after one confirmation: Android's
        /// system image (`--system-image 36` is API 36 on the default tag and this host's ABI) or an
        /// iOS runtime (`tooling setup`).
        #[arg(long)]
        install: bool,
        /// With --install, take the confirmation of an Android system image as given (scripts). An iOS
        /// runtime's setup plan is always shown and asked of a person.
        #[arg(long, short = 'y', requires = "install")]
        yes: bool,
        /// With --install, accept the license of what is downloaded (the Android Software Development Kit
        /// License for most packages), which a run with no terminal or with --yes needs to download at
        /// all. `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` does the same.
        #[arg(long, requires = "install")]
        accept_android_sdk_license: bool,
        /// Boot the device once it is made and wait for it, as `simee boot` does.
        #[arg(long)]
        boot: bool,
        /// Android: the screen, `WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI` (default: the form factor's).
        #[arg(long, value_name = "WxH[@DPI]")]
        lcd: Option<String>,
        /// Android: guest RAM in MiB.
        #[arg(long, value_name = "MIB")]
        ram_mb: Option<u64>,
        /// Android: the Dalvik heap limit in MiB (`vm.heapSize`).
        #[arg(long, value_name = "MIB")]
        heap_mb: Option<u64>,
        /// Android: guest CPU cores.
        #[arg(long)]
        cores: Option<u64>,
        /// Android: the user data partition in MiB.
        #[arg(long, value_name = "MIB")]
        disk_mb: Option<u64>,
    },
    /// Delete a device and its data, unlinking it from every device it is linked to first.
    Delete { device: String },
    /// Boot a device and wait until it finishes booting.
    Boot {
        device: String,
        /// Environment for the device's launchd, `KEY=VALUE` (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Inject the network shaper into every process; shape later with `network_shape`.
        #[arg(long)]
        shaped: bool,
        /// Seconds the boot may take until the first frame; on iOS the simulator service's own calls included.
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        /// iOS: also wait until the device is quiet (its processes' foreground CPU under 10 % of a
        /// core for 10 s) and print the timings. A device booted but not settled in time prints
        /// "booted, not settled" and still exits 0.
        #[arg(long)]
        settle: bool,
        /// iOS: seconds the settle wait may take after the boot (default 600).
        #[arg(long)]
        settle_timeout: Option<u64>,
        /// iOS: which CPU the settle wait judges: `all`, or `foreground` (background-QoS work on
        /// the efficiency cores doesn't count). Default: foreground.
        #[arg(long, value_enum)]
        settle_cpu: Option<SettleCpu>,
        /// iOS: turn off a named set of daemons once booted (`slim`, or `automobile`: AutoMobile's defaults).
        #[arg(long)]
        profile: Option<String>,
        /// Android: play the device's audio on the host's default output (silent otherwise).
        #[arg(long)]
        audio: bool,
        /// Android: link the back camera to this source first, as `camera link --back` does (and
        /// keep it for later boots).
        #[arg(long, value_name = "SOURCE")]
        camera_back: Option<String>,
        /// Android: link the front camera to this source first, as `camera link --front` does.
        #[arg(long, value_name = "SOURCE")]
        camera_front: Option<String>,
        /// Android: start emu with a virtio-balloon (free memory given back to the host; its
        /// driver loads at boot, no root).
        #[arg(long)]
        balloon: bool,
        /// Android: once the device settles, the balloon holds this many MiB (implies --balloon).
        #[arg(long, value_name = "MIB")]
        balloon_mib: Option<u64>,
        /// Android: boot without loading a snapshot.
        #[arg(long)]
        cold: bool,
        /// Android: reset the device's user data before booting.
        #[arg(long)]
        wipe_data: bool,
        /// Android: the renderer (`auto`, `host`, `swiftshader_indirect`, `angle_indirect`, `guest`, ...).
        #[arg(long)]
        gpu: Option<String>,
        /// Android: guest RAM in MiB for this boot.
        #[arg(long, value_name = "MIB")]
        memory_mb: Option<u64>,
        /// Android: guest CPU cores for this boot.
        #[arg(long)]
        cores: Option<u64>,
        /// Also boot the devices it is linked to (`simee links`): its phone first, then its watches
        /// and headsets. A companion that fails to boot is reported, not fatal.
        #[arg(long)]
        companions: bool,
        /// What to do when the host lacks headroom: `ignore` (the default: boot and report it),
        /// `refuse` (fail fast, booting nothing) or `wait` (queue until it fits).
        #[arg(long, value_enum)]
        admission: Option<AdmissionMode>,
        /// Seconds `--admission wait` waits for headroom (default 600).
        #[arg(long, value_name = "SECONDS", requires = "admission")]
        admission_timeout: Option<u64>,
        /// iOS: how far to wait: `booted` (the default) or `ui` (also until SpringBoard's screen
        /// reads, after any settle wait; prints ui_s and the path that read it).
        #[arg(long, value_name = "booted|ui")]
        ready: Option<String>,
    },
    /// Boot several devices of one platform, a few at a time, and print each one's timings.
    /// Exits non-zero only when a device failed to boot (one that booted but didn't settle in
    /// time is counted in `unsettled`).
    BootMany {
        #[arg(required_unless_present = "clone_from")]
        devices: Vec<String>,
        /// iOS: make --count clones of this golden (`simee golden ensure`) and boot those instead of
        /// named devices.
        #[arg(long, value_name = "GOLDEN", conflicts_with = "devices", requires = "count")]
        clone_from: Option<String>,
        /// iOS: how many clones of --clone-from to make and boot.
        #[arg(long, value_name = "N", requires = "clone_from")]
        count: Option<u64>,
        /// Boots in flight at once (default: a quarter of the host's CPUs, at least 2).
        #[arg(short = 'j', long)]
        concurrency: Option<u64>,
        /// Seconds each device's boot may take.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// iOS: wait until each device is quiet (the default; kept for older scripts).
        #[arg(long, hide = true, conflicts_with = "no_settle")]
        settle: bool,
        /// iOS: don't wait until each device is quiet (a slot then bounds only the boot call).
        #[arg(long)]
        no_settle: bool,
        /// iOS: seconds each settle wait may take after the boot (default 600, more above K=4).
        #[arg(long)]
        settle_timeout: Option<u64>,
        /// iOS: which CPU each settle wait judges: `all`, or `foreground`. Default: foreground.
        #[arg(long, value_enum)]
        settle_cpu: Option<SettleCpu>,
        /// iOS: turn off a named set of daemons on each device (`slim`, or `automobile`: AutoMobile's defaults).
        #[arg(long)]
        profile: Option<String>,
        /// Android: the first console port to hand out (default 5554).
        #[arg(long)]
        first_port: Option<u16>,
        /// Android: start each emu with a virtio-balloon (as `boot --balloon`).
        #[arg(long)]
        balloon: bool,
        /// Android: once each device settles, its balloon holds this many MiB (implies --balloon).
        #[arg(long, value_name = "MIB")]
        balloon_mib: Option<u64>,
        /// Park the last N devices once they settle (warm spares at about 0 CPU; see `park`).
        /// Android: each spare is settled after its boot, then its guest's clock frozen.
        #[arg(long, value_name = "N")]
        park_spare: Option<u64>,
        /// What to do when the host lacks headroom: `ignore` (the default: boot and report it),
        /// `refuse` (fail fast, booting nothing) or `wait` (queue until it fits).
        #[arg(long, value_enum)]
        admission: Option<AdmissionMode>,
        /// Seconds `--admission wait` waits for headroom (default 600).
        #[arg(long, value_name = "SECONDS", requires = "admission")]
        admission_timeout: Option<u64>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Park a booted, settled spare so it costs the host about no CPU until `unpark` or a device
    /// command that needs it running (it frees no memory unless the host is under memory pressure). iOS: SIGSTOP its processes, never its launchd_sim (`info`,
    /// `processes` and screenshots leave it parked). Android (simee's emu): freeze the guest's
    /// clock (`info` and thumbnails leave it parked). Worth it for a spare that idles more than
    /// about 5 minutes; tools outside simee hang on it while parked.
    Park {
        device: String,
        /// Park a device that isn't settled (its work stops where it is).
        #[arg(long)]
        force: bool,
        /// Android: inflate the balloon (a device booted with --balloon) to this many MiB before
        /// the freeze; `unpark` gives the prior target back.
        #[arg(long, value_name = "MIB")]
        balloon_mib: Option<u64>,
    },
    /// Lease a device (Android and iOS): while an owner holds it, other owners' mutating calls on it
    /// are refused with `device_owned_by_other` naming the holder (reads still work). The lease lives
    /// in the server (`simee serve`); it ends at its ttl or on `release`. Name the owner with
    /// `--owner` (or `SIMEE_LEASE_OWNER`); later commands pass it to act as the holder.
    DeviceLease {
        device: String,
        /// What to do.
        #[arg(value_parser = ["acquire", "renew", "release", "force", "status"], default_value = "status")]
        action: String,
        /// Seconds the lease lasts from now (default 60, at most 3600).
        #[arg(long, value_name = "SECONDS")]
        ttl: Option<f64>,
    },
    /// Android: list what a device lease changed (`journal`), or with `--revert` put it back
    /// (`journal_revert`). The journal lives in the server (`simee serve`).
    Journal {
        device: String,
        /// Put back what the journal recorded, newest first, instead of listing it.
        #[arg(long)]
        revert: bool,
        /// With `--revert`: only the entries after this seq.
        #[arg(long, value_name = "SEQ", requires = "revert")]
        to_seq: Option<u64>,
        /// Show the recorded values (they can hold user data); listing only.
        #[arg(long, conflicts_with = "revert")]
        reveal: bool,
    },
    /// Unpark a device and wait until it is ready. iOS: SIGCONT what `park` stopped. Android:
    /// resume the guest's clock, wait for adb's shell, and step its wall clock by the time frozen.
    Unpark {
        device: String,
        /// Return once continued, without waiting for the device to answer.
        #[arg(long)]
        no_ready: bool,
        /// Seconds to wait for readiness.
        #[arg(long, default_value_t = 30)]
        ready_timeout: u64,
    },
    /// Wait until a booted device is quiet (an Android guest: its own processes, over adb); prints how long that took.
    Settle {
        device: String,
        #[arg(long, default_value_t = 600)]
        timeout: u64,
        /// Which CPU to judge: `all`, or `foreground` (background-QoS work doesn't count). Default: foreground.
        #[arg(long, value_enum)]
        settle_cpu: Option<SettleCpu>,
        /// iOS: `ui` first waits until SpringBoard's screen reads, then for quiet (default `booted`).
        #[arg(long, value_name = "booted|ui")]
        ready: Option<String>,
        /// iOS, with `--ready ui`: which path reads the screen: `native` (the accessibility helper),
        /// `stock` (simctl bootstatus and io screenshot) or `auto` (native, else stock).
        #[arg(long, requires = "ready")]
        backend: Option<String>,
    },
    /// The device's frame rate, intervals and long frames from the always-on frame monitor (#665).
    Frames {
        device: String,
        /// The window for intervals and long frames, in seconds (at most 10; default 5).
        #[arg(long)]
        window: Option<f64>,
        /// Print a line every second until interrupted.
        #[arg(long)]
        watch: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Which UI of a running app updated over a window (iOS: SwiftUI views; Android: Compose
    /// composables): totals, the nodes that re-ran most, and what the source couldn't see. Drive
    /// the app meanwhile.
    UiUpdates(UiUpdatesArgs),
    /// Turn a named set of daemons off on a booted device (`slim`, iOS also `automobile`; Android: packages, `pm disable-user`), or back on with --undo.
    Profile {
        device: String,
        name: String,
        /// Re-enable the profile's daemons (iOS: they run again from the next boot; Android: at once).
        #[arg(long)]
        undo: bool,
    },
    /// Create a device as a copy of a shut-down one (iOS: a simulator; Android: an AVD from a
    /// golden booted once under simee); prints its UDID (an AVD's name).
    Clone {
        template: String,
        name: String,
        /// Tag the device as made by this (`test`, `lane`), so `simee reclaim --created-by` can tell
        /// it from your own devices. Scripts set `SIMEE_CREATED_BY` once instead.
        #[arg(long, env = "SIMEE_CREATED_BY")]
        created_by: Option<String>,
    },
    /// Pack a shut-down device into a portable bundle (a .tar file, else a new directory) with no
    /// host path in it; prints its sizes. Android: an AVD's simee disks; iOS: a simulator's data
    /// directory, without its caches.
    Export { device: String, to: String },
    /// Pack one app into a portable bundle (a .tar file, else a new directory): `--include` names
    /// the parts (binary, data, prefs, external; default binary and data). Android: the APKs and
    /// the data directory as tar with owner and mode, over run-as or root (`--root` lets it run
    /// `adb root`); iOS: the app, its data container and its groups. Prints the bundle's path, parts
    /// and size.
    AppExport {
        device: String,
        bundle_id: String,
        to: String,
        #[arg(long, value_delimiter = ',')]
        include: Vec<String>,
        #[arg(long)]
        root: bool,
    },
    /// Put an app bundle into a device of its platform: installs the binary when the bundle has
    /// one, replaces the app's data (Android: owner and SELinux label fixed for this device).
    AppImport {
        device: String,
        from: String,
        #[arg(long)]
        root: bool,
    },
    /// Create device `name` from a bundle, on the platform the bundle names; prints its UDID (an
    /// AVD's name). Android: its system image found by content; iOS: its runtime by identifier
    /// and build. Its apps see the exported device (Android: ro.serialno, android_id; iOS: the
    /// keychain and app data).
    Import {
        from: String,
        name: String,
        /// Use another installed revision of the same system image (API level, tag, ABI).
        #[arg(long)]
        allow_mismatch: bool,
        /// Tag the device as made by this (`test`, `lane`), so `simee reclaim --created-by` can tell
        /// it from your own devices. Scripts set `SIMEE_CREATED_BY` once instead.
        #[arg(long, env = "SIMEE_CREATED_BY")]
        created_by: Option<String>,
    },
    /// Shut a device down.
    Shutdown {
        device: String,
        /// iOS: for a device stuck in Creating, Shutting Down or Unknown: ask the service whatever
        /// the state, then stop the device's own launchd_sim and its process tree (no other device's).
        #[arg(long)]
        force: bool,
    },
    /// Erase all content and settings (device must be shut down).
    Erase { device: String },
    /// Return a booted device to its baseline in place (#2464): `capture` records it, `apply`
    /// uninstalls apps installed since, clears the baseline apps' data and puts settings back.
    Reset {
        device: String,
        /// capture, apply, status or forget.
        #[arg(default_value = "apply")]
        action: String,
        /// An app left alone (never uninstalled or cleared); repeat for more.
        #[arg(long)]
        keep: Vec<String>,
        /// Reset the AutoMobile driver too (by default it is kept, with its accessibility service).
        #[arg(long)]
        no_keep_driver: bool,
    },
    /// Save the screen as a PNG (full size), or scaled and as JPEG.
    Screenshot {
        device: String,
        /// Where to write the image; `-` writes it to stdout. A `.jpg` or `.jpeg` path is JPEG unless `--format` says otherwise (a note on stderr says so).
        path: String,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use), `carplay` for an iPhone's CarPlay screen.
        #[arg(long, default_value = "main")]
        display: String,
        /// Shrink each side by this factor (over 0, at most 1).
        #[arg(long, conflicts_with = "max_size", value_parser = sim_core::screenshot::parse_scale)]
        scale: Option<f64>,
        /// Shrink so the longest side is at most this many pixels (0: full size).
        #[arg(long)]
        max_size: Option<u64>,
        /// `png` (default) or `jpeg`.
        #[arg(long)]
        format: Option<String>,
        /// JPEG quality, 1-100 (default 80).
        #[arg(long)]
        quality: Option<u64>,
        /// Show the screen as a viewer with this vision sees it: protanopia, deuteranopia, tritanopia, achromatopsia or blur.
        #[arg(long)]
        simulate: Option<String>,
        /// How strongly `--simulate` applies, 0-1 (default 1).
        #[arg(long, requires = "simulate")]
        severity: Option<f64>,
        /// Which path takes it: `native` (simee's own), `stock` (adb or simctl) or `auto` (native, else stock).
        #[arg(long)]
        backend: Option<String>,
    },
    /// The screen's safe area for its orientation now: insets and the cutout in pixels and
    /// points, and where they came from (os: Android's window manager; measured: what iOS
    /// reported for the device type; model: simee's screen model).
    SafeArea {
        device: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Save the device's last kept frame at low resolution (a PNG at most 240 pixels on its long
    /// side), and print how old it is. A running device with none kept yet is captured now. A
    /// device that is off answers with the frame kept before it shut down.
    Thumbnail {
        device: String,
        /// Where to write the PNG.
        path: String,
        /// Capture it first when the device is running (never boots one).
        #[arg(long)]
        refresh: bool,
        /// The longest side in pixels, 16-1024 (default 240).
        #[arg(long)]
        max_size: Option<u64>,
    },
    /// Tap at a point, in pixels from the top-left of the upright screen (as a screenshot shows it).
    Tap {
        device: String,
        x: f64,
        y: f64,
        /// Hold time in milliseconds (default: the platform's, Android 8, iOS 10).
        #[arg(long)]
        hold: Option<u64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use), `carplay` for an iPhone's CarPlay screen.
        #[arg(long, default_value = "main")]
        display: String,
    },
    /// Swipe between two points, in pixels.
    Swipe {
        device: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        /// Duration in milliseconds.
        #[arg(long, default_value_t = 300)]
        duration: u64,
        /// Pause at the end before lifting (a drag rather than a flick).
        #[arg(long)]
        settle: bool,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use), `carplay` for an iPhone's CarPlay screen.
        #[arg(long, default_value = "main")]
        display: String,
        /// iOS: the touch comes in from this screen edge (top, bottom, left, right), as a drag from
        /// Simulator.app's bezel: `--edge bottom` from the bottom goes home.
        #[arg(long)]
        edge: Option<String>,
    },
    /// Scroll what is at a point by --dx/--dy pixels (dy > 0 scrolls down, dx > 0 right), with
    /// touch drags that rest before each lift (no fling), or on an iPad as a trackpad does. Prints
    /// how many strokes it took, or that it scrolled as a trackpad.
    #[command(allow_negative_numbers = true)]
    Scroll {
        device: String,
        x: f64,
        y: f64,
        /// Pixels to scroll down (negative: up).
        #[arg(long)]
        dy: Option<f64>,
        /// Pixels to scroll right (negative: left).
        #[arg(long)]
        dx: Option<f64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use), `carplay` for an iPhone's CarPlay screen.
        #[arg(long, default_value = "main")]
        display: String,
    },
    /// Pinch with two fingers about a point (default: the screen's center): --scale 2 zooms in,
    /// 0.5 out (or --direction in|out, --distance-start/--distance-end in pixels); --rotation
    /// turns the fingers too.
    #[command(allow_negative_numbers = true)]
    Pinch {
        device: String,
        /// The end distance as a multiple of the start's.
        #[arg(long)]
        scale: Option<f64>,
        /// in (fingers together) or out (apart).
        #[arg(long)]
        direction: Option<String>,
        /// Degrees to turn along the way, -360 to 360.
        #[arg(long)]
        rotation: Option<f64>,
        /// The center, in pixels.
        #[arg(long, num_args = 2, value_names = ["X", "Y"])]
        at: Option<Vec<f64>>,
        /// The fingers' distance apart at the start, in pixels.
        #[arg(long)]
        distance_start: Option<f64>,
        /// The fingers' distance apart at the end, in pixels.
        #[arg(long)]
        distance_end: Option<f64>,
        /// The pinch's duration (1-10000; default 300).
        #[arg(long)]
        duration_ms: Option<u64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use).
        #[arg(long, default_value = "main")]
        display: String,
    },
    /// Several fingers in a row about a point (default: the screen's center) tap, long-press or
    /// swipe toward --direction (2-5 fingers).
    #[command(allow_negative_numbers = true)]
    MultiTouch {
        device: String,
        /// tap, long-press or swipe.
        action: String,
        /// How many fingers (default 2).
        #[arg(long)]
        fingers: Option<u32>,
        /// The center of the row, in pixels.
        #[arg(long, num_args = 2, value_names = ["X", "Y"])]
        at: Option<Vec<f64>>,
        /// swipe: up, down, left or right.
        #[arg(long)]
        direction: Option<String>,
        /// swipe: how far the fingers travel, in pixels.
        #[arg(long)]
        distance: Option<f64>,
        /// Pixels between neighboring fingers.
        #[arg(long)]
        spacing: Option<f64>,
        /// long-press: the hold (500-3000, default 1000); swipe: the travel time.
        #[arg(long)]
        duration_ms: Option<u64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use).
        #[arg(long, default_value = "main")]
        display: String,
    },
    /// Drag one finger along points: X1 Y1 X2 Y2 [X3 Y3 ...] (2-100 points, in pixels).
    #[command(allow_negative_numbers = true)]
    DragPath {
        device: String,
        /// The points' coordinates, X Y pairs.
        #[arg(required = true, num_args = 4.., value_names = ["X", "Y"])]
        points: Vec<f64>,
        /// Each segment's duration (default 200).
        #[arg(long)]
        segment_ms: Option<u64>,
        /// Hold at the first point before moving (up to 3000).
        #[arg(long)]
        hold_ms: Option<u64>,
        /// Hold at the last point before lifting (up to 3000).
        #[arg(long)]
        release_hold_ms: Option<u64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use).
        #[arg(long, default_value = "main")]
        display: String,
    },
    /// Drag and drop: press at FROM_X FROM_Y long enough to pick the item up, drag to TO_X TO_Y,
    /// pause, release (in pixels).
    #[command(allow_negative_numbers = true)]
    DragAndDrop {
        device: String,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        /// The press before the drag (600-3000, default 600).
        #[arg(long)]
        hold_ms: Option<u64>,
        /// The drag's travel time (300-2000, default 500).
        #[arg(long)]
        duration_ms: Option<u64>,
        /// The pause on the target before release (100-3000, default 200).
        #[arg(long)]
        release_hold_ms: Option<u64>,
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use).
        #[arg(long, default_value = "main")]
        display: String,
        /// iOS: `true` lets home-screen icons drag first (iOS 27.2 pauses them: a shim in
        /// SpringBoard clears that, restarting SpringBoard once); `false` takes the shim out.
        #[arg(long)]
        icon_drags: Option<bool>,
    },
    /// Press a hardware button: home, lock (power), side, siri, apple-pay, action (iOS); back,
    /// volume-up, volume-down, recents, menu (Android); up, down, left, right, select, play-pause
    /// (TV remotes: the Siri Remote on Apple TV, where menu and back are its Menu button).
    Button {
        device: String,
        button: String,
        /// Hold time in milliseconds (default: Android 8; iOS 10 for home and lock on an iPhone or iPad, else 80).
        #[arg(long)]
        hold: Option<u64>,
    },
    /// Type text on the hardware keyboard (US layout).
    Type { device: String, text: String },
    /// Press a key: a number is a HID usage (page 7), e.g. 40 for Return; on Android a name is a
    /// KEYCODE_* (WAKEUP, APP_SWITCH, MEDIA_NEXT) or a combination (CTRL+C, META+A).
    Key {
        device: String,
        key: String,
        /// Read KEY as an Android keycode even when it is a number (26 is KEYCODE_POWER).
        #[arg(long)]
        keycode: bool,
        /// A modifier held first (Android): CTRL, ALT, SHIFT, META, FN, SYM or any keycode; repeat it for more.
        #[arg(long = "modifier")]
        modifiers: Vec<String>,
        /// Hold it as a long press (Android; 1 s unless --hold).
        #[arg(long)]
        long_press: bool,
        /// Hold time in milliseconds (Android keycodes).
        #[arg(long)]
        hold: Option<u64>,
        /// Which path presses it (Android keycodes): `native` (emu's keyboard), `stock` (adb shell input) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Open a URL. iOS prints the app in front once `--route app`'s app is (null for `auto`); Android prints the app in front.
    OpenUrl {
        device: String,
        url: String,
        /// iOS: `app` delivers an https link to --bundle-id as a universal link (its domain approved first), `auto` as the system routes it.
        #[arg(long)]
        route: Option<String>,
        /// iOS: the app a `--route app` link is for.
        #[arg(long)]
        bundle_id: Option<String>,
    },
    /// Android: send an intent (am start, broadcast or startservice).
    Intent {
        device: String,
        /// start, broadcast or service.
        #[arg(long, default_value = "start")]
        kind: String,
        #[arg(long)]
        action: Option<String>,
        /// The data URI.
        #[arg(long)]
        data: Option<String>,
        /// The MIME type.
        #[arg(long = "type")]
        mime: Option<String>,
        /// A category; repeat it for more.
        #[arg(long = "category")]
        categories: Vec<String>,
        /// package/class, as `am -n`.
        #[arg(long)]
        component: Option<String>,
        /// Restrict to this package (`am -p`).
        #[arg(long = "package")]
        bundle_id: Option<String>,
        /// Extras as a JSON object: {"k": "v", "n": 3, "b": true, "t": {"type": "uri", "value": "content://x"}}.
        #[arg(long)]
        extras: Option<String>,
        /// A flag (FLAG_ACTIVITY_NEW_TASK or a number); repeat it for more.
        #[arg(long = "flag")]
        flags: Vec<String>,
        /// A user id, `current` or `all`.
        #[arg(long)]
        user: Option<String>,
        /// Wait for the launch and report it (start only).
        #[arg(long)]
        wait: bool,
        /// `native` (simee's guest agent), `stock` (adb) or `auto` (native, falling back to stock).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android 12+: get, set, verify or reset a package's app links.
    AppLinks {
        device: String,
        bundle_id: String,
        /// get, set, verify or reset.
        action: String,
        /// A domain to set (repeat it), or `all`.
        #[arg(long = "domain")]
        domains: Vec<String>,
        /// selected, unselected, verified, approved, denied, no_response or a code (set).
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        user: Option<u32>,
        /// `native` (simee's guest agent), `stock` (adb) or `auto` (native, falling back to stock).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Install an .app bundle.
    Install {
        device: String,
        path: String,
        /// Skip the copy when the device already has the identical build; prints the result as JSON.
        #[arg(long)]
        if_changed: bool,
        /// Clear the app's data after the install or skip (Android: `pm clear`); prints the result as JSON.
        #[arg(long)]
        reset_data: bool,
    },
    /// Uninstall an app.
    Uninstall { device: String, bundle_id: String },
    /// Launch an app; prints its pid.
    Launch {
        device: String,
        bundle_id: String,
        /// iOS: insert the SwiftUI tracer, so `ui_updates` can count the app's view body evaluations.
        #[arg(long)]
        ui_trace: bool,
        /// Record allocation stacks, so the `mem_leaks` method reports each leak's stack
        /// (Android: a userdebug image, root).
        #[arg(long)]
        malloc_stack_logging: bool,
        /// Android: start this activity of the app (`.Main`, `com.example.app.Main` or `com.example.app/.Main`), not its launcher activity.
        #[arg(long)]
        activity: Option<String>,
        /// Android: wait until the app is the one in front.
        #[arg(long)]
        wait_foreground: bool,
        /// Android: extras as a JSON object, as `simee intent --extras` takes them.
        #[arg(long)]
        extras: Option<String>,
        /// Android: a flag (FLAG_ACTIVITY_CLEAR_TOP or a number); repeat it for more.
        #[arg(long = "flag")]
        flags: Vec<String>,
        /// Android: a user id or `current`.
        #[arg(long)]
        user: Option<String>,
        /// Android: `native` (simee's guest agent), `stock` (adb) or `auto` (native, falling back to stock).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Terminate an app.
    Terminate { device: String, bundle_id: String },
    /// Time an app's start (cold, warm or hot): median and p90 over `--runs` starts.
    StartupTime {
        device: String,
        bundle_id: String,
        /// cold (the default; on iOS the app is terminated, never the device rebooted), warm or hot.
        #[arg(long, default_value = "cold")]
        kind: String,
        #[arg(long, default_value_t = 5)]
        runs: u64,
    },
    /// List installed bundle identifiers (Android: the third-party packages, `--all` with the system's).
    Apps {
        device: String,
        #[arg(long)]
        all: bool,
    },
    /// One installed app as JSON: version and build, install time, debuggable, signing (Android:
    /// each certificate's SHA-256; iOS: team, cdhash, entitlements), launcher activities and intent
    /// filters (Android), URL schemes and associated domains (iOS), and its deep links.
    AppInfo {
        device: String,
        bundle_id: String,
        /// Which path reads it: `native` (simee's own), `stock` (adb or simctl) or `auto` (native, else stock).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Run an AutoMobile plan (a file, or `-` for stdin) on a device and print its record as JSON; exits
    /// non-zero unless it passed. Each step is a call to the method table (docs/plans.md).
    PlanRun {
        device: String,
        plan: String,
        /// A value for the plan's `${name}` placeholders: `name=value`, repeatable.
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Capture nothing when a step fails.
        #[arg(long)]
        no_screenshots: bool,
        /// Name the run, so `plan-cancel` can stop it from another terminal.
        #[arg(long)]
        run: Option<String>,
    },
    /// A plan run's record as JSON: `running`, `passed`, `failed`, `canceled` or `interrupted`.
    PlanStatus { run: String },
    /// Cancel a running plan: the step in progress finishes, then the run ends `canceled`.
    PlanCancel { run: String },
    /// Each device pool's members and states, the host verdict and what the next pass plans, as JSON.
    Pools { name: Option<String> },
    /// One pass of the pool runner over each pool (or one): boots, parks, reaps and replaces members; prints what it did.
    PoolRun { name: Option<String> },
    /// What an app's SDK declared over the SDK channel, as JSON (docs/design/sdk-channel.md).
    SdkCapabilities {
        device: String,
        bundle_id: String,
        /// One of the app's processes (default: the newest connection).
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        backend: Option<String>,
    },
    /// Ask an app's SDK something over the SDK channel and print its answer as JSON: `screen_identity`,
    /// `trigger`, `observation.snapshot`, `webview.snapshot`, `car.templates`, an app-defined capability...
    SdkRequest {
        device: String,
        bundle_id: String,
        kind: String,
        /// The request's payload, a JSON object (default `{}`).
        #[arg(long)]
        payload: Option<String>,
        /// How long to wait for the answer in milliseconds (default 10000, at most 30000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// One of the app's processes (default: the newest connection).
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: an app's scheduled jobs as JSON (all apps' without --bundle-id); with --run `<id>`
    /// (and --bundle-id), start that job now.
    Jobs {
        device: String,
        #[arg(long)]
        bundle_id: Option<String>,
        /// A job id to run now, with `cmd jobscheduler run`.
        #[arg(long, allow_negative_numbers = true)]
        run: Option<i64>,
        /// With --run: run the job though its constraints aren't met.
        #[arg(long)]
        force: bool,
        /// Which path runs it: `native` (not built yet), `stock` (adb) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: pending alarms as JSON (all apps' without --bundle-id).
    Alarms {
        device: String,
        #[arg(long)]
        bundle_id: Option<String>,
        /// Which path reads them: `native` (not built yet), `stock` (adb) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// The events the AutoMobile SDK in a device's apps sent, as JSON: {events, cursor, dropped, connected}. Pass the
    /// `cursor` of one answer to the next for what followed.
    SdkEvents {
        device: String,
        /// Only this app's events (every app of the device, merged in arrival order, when left out).
        #[arg(long)]
        bundle_id: Option<String>,
        /// The cursor of an earlier answer.
        #[arg(long)]
        cursor: Option<String>,
        /// Only these kinds: navigation, interaction, handled_exception, crash, anr, hang, notification_action, custom.
        #[arg(long = "kind")]
        kinds: Vec<String>,
        /// Wait up to this many milliseconds (at most 60000) for an event.
        #[arg(long)]
        wait_ms: Option<u64>,
        /// auto (default) or native; stock answers unsupported: adb and simctl have no SDK channel.
        #[arg(long)]
        backend: Option<String>,
    },
    /// An app's state as JSON: foreground, background, suspended or terminated, with its pid.
    AppState {
        device: String,
        bundle_id: String,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Wait until an app is in a state (running, foreground, background, suspended, terminated);
    /// prints the state as JSON with `matched` and `waited_ms`, and exits non-zero if it never came.
    WaitForAppState {
        device: String,
        bundle_id: String,
        state: String,
        /// How long to wait, in milliseconds (default 5000, at most 60000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Send a running app to the background (Home when it is in front); `--kill` then kills it.
    BackgroundApp {
        device: String,
        bundle_id: String,
        #[arg(long)]
        kill: bool,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Crash a running app with a signal (default SIGABRT) and wait for its crash report; prints
    /// the result as JSON.
    CrashApp {
        device: String,
        bundle_id: String,
        /// SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGFPE or SIGTRAP.
        #[arg(long)]
        signal: Option<String>,
        /// How long to wait for the crash and its report, in milliseconds (default 60000, at most 180000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Set light or dark appearance.
    Appearance { device: String, mode: String },
    /// Show or choose the case color the desktop's 3D view draws a device in: `default`, a color's
    /// name (`deep-blue`) or `#rrggbb`. `--body` (a device type) lists that body's colors, no
    /// device needed; `--bodies` lists the device types `--body` accepts.
    Finish {
        /// The device; leave it out with `--body` or `--bodies`.
        #[arg(required_unless_present_any = ["body", "bodies"])]
        device: Option<String>,
        finish: Option<String>,
        /// A device type (`iPhone-17-Pro`, `pixel_9`): list its colors.
        #[arg(long)]
        body: Option<String>,
        /// List every device type with a 3D body (`--platform`, `--form-factor` narrow it).
        #[arg(long, conflicts_with_all = ["device", "body"])]
        bodies: bool,
        /// `--bodies`: only this platform's (`ios`, `android`).
        #[arg(long, requires = "bodies")]
        platform: Option<String>,
        /// `--bodies`: only this form factor's (`phone`, `watch`, ...).
        #[arg(long, requires = "bodies")]
        form_factor: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// A device's 3D scene as the desktop's 3D view frames it, from the scene `scene_set` keeps:
    /// `describe` prints the body, finish, camera and projection as JSON; `render <path>` writes a
    /// software render of it as PNG (the device's screen on it while it runs); `locate --x X --y Y`
    /// prints the device pixel a point of that picture lands on, and `tap --x X --y Y` taps there.
    #[command(allow_negative_numbers = true)]
    Scene {
        action: SceneAction,
        device: String,
        /// `render`: where to write the PNG.
        path: Option<String>,
        /// The slot's width, pixels (default 1280).
        #[arg(long)]
        width: Option<u64>,
        /// The slot's height, pixels (default 800).
        #[arg(long)]
        height: Option<u64>,
        /// A foldable's hinge angle to draw, degrees.
        #[arg(long)]
        hinge: Option<f64>,
        /// `render`: a transparent background instead of the stage's color.
        #[arg(long)]
        transparent: bool,
        /// `render`: draw the screen as dark glass, without the device's screenshot.
        #[arg(long)]
        no_frame: bool,
        /// `locate`, `tap`: the point of the picture, pixels from its left.
        #[arg(long)]
        x: Option<f64>,
        /// `locate`, `tap`: the point of the picture, pixels from its top.
        #[arg(long)]
        y: Option<f64>,
    },
    /// Set the simulated location.
    #[command(allow_negative_numbers = true)]
    Location { device: String, latitude: f64, longitude: f64 },
    /// Android: set any of Wi-Fi, mobile data, Bluetooth, NFC, airplane mode and location services
    /// (each true or false), then print all six as read back; with none given, only read them.
    Connectivity {
        device: String,
        #[arg(long)]
        wifi: Option<bool>,
        /// Mobile data.
        #[arg(long)]
        data: Option<bool>,
        #[arg(long)]
        bluetooth: Option<bool>,
        #[arg(long)]
        nfc: Option<bool>,
        /// Airplane mode, which `network_state` reads as offline.
        #[arg(long)]
        airplane: Option<bool>,
        /// Location services.
        #[arg(long)]
        location: Option<bool>,
        /// Which path runs it: `native` (simee's own adb client), `stock` (the adb binary) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: a display profile, set and read back: a display-cutout overlay, the navigation-bar
    /// mode, an OEM persona's display facets and force dark; with none given, only read them.
    DisplayProfile {
        device: String,
        /// none, corner, double, hole, tall or waterfall.
        #[arg(long)]
        cutout: Option<String>,
        /// default, gesture, threebutton or twobutton.
        #[arg(long)]
        nav_mode: Option<String>,
        /// An OEM persona, such as samsung-oneui; `--cutout` and `--nav-mode` win over its facets.
        #[arg(long)]
        oem: Option<String>,
        #[arg(long)]
        force_dark: Option<bool>,
        /// Which path runs it: `native` (not built yet), `stock` (the adb binary) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: set the screen lock to a PIN or password, or clear it. The credential is secret:
    /// it is never logged or echoed (but a command line is visible to other users' `ps`).
    ScreenLock {
        device: String,
        /// A PIN: digits, at least 4.
        #[arg(long)]
        pin: Option<String>,
        /// A password: printable ASCII, at least 4.
        #[arg(long)]
        password: Option<String>,
        /// Clear the lock.
        #[arg(long)]
        none: bool,
        /// The credential in force now, which changing or clearing a set lock needs.
        #[arg(long)]
        old: Option<String>,
        /// Which path runs it: `native` (not built yet), `stock` (`locksettings` over adb) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// The fingerprint (Android) or Touch ID / Face ID (iOS) sensor: `match`, `nomatch`, `enroll` or
    /// `unenroll`. Android's `enroll` drives Settings' enroll flow and needs the screen lock's --pin
    /// (never logged or echoed, but a command line is visible to other users' `ps`).
    Biometric {
        device: String,
        /// match, nomatch, enroll or unenroll.
        action: String,
        /// Android: the finger touching the sensor (default 1; `nomatch` 99).
        #[arg(long)]
        finger_id: Option<u32>,
        /// Android `enroll`: the screen lock's PIN, which Settings confirms first; `--pin -` reads it
        /// from the first line of stdin.
        #[arg(long)]
        pin: Option<String>,
        /// Android `enroll`: the longest the flow may take, in seconds (default 180).
        #[arg(long)]
        timeout_s: Option<u64>,
        /// iOS: Face ID rather than Touch ID.
        #[arg(long)]
        face: bool,
    },
    /// Android: copy a host file to the device (`adb push`): `push-file <device> <host> <device-path>`.
    PushFile {
        device: String,
        host_path: String,
        device_path: String,
        /// Which path runs it: `native` (simee's own adb client), `stock` (the adb binary) or `auto`.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: copy a device file to the host (`adb pull`): `pull-file <device> <device-path> <host>`;
    /// with `--apks <package>` the host path is a directory that gets the installed app's APKs.
    PullFile {
        device: String,
        /// The device path, or with `--apks` the package name.
        source: String,
        host_path: String,
        #[arg(long)]
        apks: bool,
        #[arg(long)]
        backend: Option<String>,
    },
    /// Grant, revoke, deny, reset or read a privacy permission for an app (photos, camera, contacts,
    /// all, ...); read prints each service's state as JSON.
    Privacy {
        device: String,
        action: String,
        service: String,
        bundle_id: String,
        /// auto, native (CoreSimulator, or the guest agent) or stock (`simctl privacy`, or adb's `pm`).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android's settings provider: `settings <device> get global airplane_mode_on`, `put secure
    /// <key> <value>`, `delete system <key>`, `list global`. get prints the value (`null`: no such
    /// key), list prints `key=value` lines, put and delete print nothing once read back.
    #[command(allow_negative_numbers = true)]
    Settings {
        device: String,
        /// get, put, delete or list.
        action: String,
        /// system, secure or global.
        namespace: String,
        /// The setting (get, put, delete).
        key: Option<String>,
        /// What put sets it to.
        value: Option<String>,
        /// Whose settings: a user id or `current` (default: the system user, 0).
        #[arg(long)]
        user: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Android: the tasks, topmost first, with each one's windowing mode and bounds and its activity
    /// stack (root first), as JSON; with `--table`, one line per task.
    Tasks {
        device: String,
        /// One line per task: id, mode, bounds, top activity.
        #[arg(long)]
        table: bool,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: move a task to a windowing mode (fullscreen, freeform, pip or split), by task id
    /// or by app, and read it back: `window-mode <device> freeform --bundle-id com.example.app
    /// --bounds 100,200,700,900`.
    WindowMode {
        device: String,
        /// fullscreen, freeform, pip or split.
        mode: String,
        /// The task's id, from `tasks`.
        #[arg(long)]
        task: Option<u32>,
        /// The app whose resumed or topmost task to move.
        #[arg(long)]
        bundle_id: Option<String>,
        /// Freeform's window as `left,top,right,bottom` pixels.
        #[arg(long, value_delimiter = ',', allow_negative_numbers = true)]
        bounds: Option<Vec<i64>>,
        /// Split's stage: top, left, bottom (default) or right.
        #[arg(long)]
        side: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: home-screen widgets (app widgets) as JSON: `list` (the default) the providers and
    /// bound ids, `bind --provider <package/class>` an id under simee's own host, `read` the widgets
    /// on screen (bounds and texts), `remove --id <n>` an id simee bound.
    Widgets {
        device: String,
        /// list (default), bind, read or remove.
        action: Option<String>,
        /// list: only this package's providers and ids.
        #[arg(long)]
        package: Option<String>,
        /// bind: the provider's component, `package/class` as list prints it.
        #[arg(long)]
        provider: Option<String>,
        /// read: only the widgets of this name (as the launcher labels them, e.g. Digital).
        #[arg(long)]
        name: Option<String>,
        /// remove: the widget id.
        #[arg(long)]
        id: Option<i64>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: the users and the current one, as JSON; with `--table`, one line per user.
    Users {
        device: String,
        /// One line per user: id, kind, running, name; `*` marks the current user.
        #[arg(long)]
        table: bool,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: system properties as JSON; name them (`getprop <device> ro.build.version.sdk
    /// ro.build.type`) to read just those, with `--value` and one name to print only its value.
    Getprop {
        device: String,
        /// The properties to read; none reads them all.
        keys: Vec<String>,
        /// With one name: print the value alone (empty when the device doesn't have it).
        #[arg(long)]
        value: bool,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: a Wear OS watch's ambient mode and surfaces: `wear <device> --ambient on`, `wear
    /// <device> --surface tile --id com.example.wear/.TileService`, `--surface watch_face --id
    /// <component or package>`, or `--surface complication --id <provider> --slot 0 --type
    /// short_text [--watch-face <face>]`.
    Wear {
        device: String,
        /// on or off.
        #[arg(long)]
        ambient: Option<String>,
        /// tile, complication or watch_face.
        #[arg(long)]
        surface: Option<String>,
        /// The surface's component (pkg/cls); a watch face may be a bare package.
        #[arg(long)]
        id: Option<String>,
        /// The face a complication goes on (a component or package); the current one when omitted.
        #[arg(long)]
        watch_face: Option<String>,
        /// The complication's slot.
        #[arg(long)]
        slot: Option<u32>,
        /// The complication's type: short_text, long_text, ranged_value, icon, small_image, large_image or a number.
        #[arg(long = "type")]
        kind: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android's do not disturb, animation scales, brightness and screen timeout: `system <device>
    /// --dnd alarms --animation-scale 0 --brightness 40 --screen-timeout-ms 1800000` sets each and
    /// reads it back; with none of them it prints the state.
    System {
        device: String,
        /// off, priority, alarms or none.
        #[arg(long)]
        dnd: Option<String>,
        /// 0 (animations off) to 10, for the window, transition and animator scales together.
        #[arg(long)]
        animation_scale: Option<f64>,
        /// 0 to 255.
        #[arg(long)]
        brightness: Option<u32>,
        /// How long the screen stays on, in milliseconds.
        #[arg(long)]
        screen_timeout_ms: Option<u64>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Android's input methods: `ime <device>` lists them; `ime <device> set <id>` makes an enabled
    /// one the default and prints the one it replaced; also enable, disable, current and reset.
    Ime {
        device: String,
        /// list (default), enable, disable, set, current or reset.
        action: Option<String>,
        /// `package/class`, as list shows it; for enable, disable and set.
        id: Option<String>,
        /// A user id or `current` (the default).
        #[arg(long)]
        user: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Android: a content provider's `query`, `insert`, `update`, `delete` or `call` through the
    /// guest's `content` command: `content <device> query content://settings/system --projection
    /// name --projection value --where "name='font_scale'"`. `--values` and `--extras` take a JSON
    /// object.
    Content {
        device: String,
        /// query, insert, update, delete or call.
        action: String,
        /// content://authority[/path].
        uri: String,
        /// A column to return (repeat for several).
        #[arg(long)]
        projection: Vec<String>,
        /// The SQL selection for query, update and delete.
        #[arg(long = "where")]
        selection: Option<String>,
        #[arg(long)]
        sort: Option<String>,
        /// insert and update: a JSON object of column to value.
        #[arg(long)]
        values: Option<String>,
        /// call: the provider method.
        #[arg(long)]
        method: Option<String>,
        /// call: the argument.
        #[arg(long)]
        arg: Option<String>,
        /// call: a JSON object of extras.
        #[arg(long)]
        extras: Option<String>,
        /// A user id or `current`.
        #[arg(long)]
        user: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Android's wall clock: `clock <device>` reads it and the time zone; `--time-s <unix seconds>`
    /// sets it, `--offset-s <seconds>` (negative allowed) moves it from what it reads now.
    #[command(allow_negative_numbers = true)]
    Clock {
        device: String,
        #[arg(long)]
        time_s: Option<f64>,
        #[arg(long)]
        offset_s: Option<f64>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Android: list an app's compatibility changes, or enable, disable or reset one (`--change
    /// target_sdk:37`: every change a target of 37 turns on).
    AppCompat {
        device: String,
        /// list, enable, disable or reset.
        action: String,
        /// The app (its package name).
        bundle_id: Option<String>,
        /// A change id or name, or `target_sdk:N`.
        #[arg(long)]
        change: Option<String>,
        /// auto, native (simee's adb client) or stock (the adb binary).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: an app's app ops: `app-ops <device> com.example.app` lists them, `--op
    /// POST_NOTIFICATION` reads one, and `--mode deny` sets it and reads it back.
    AppOps {
        device: String,
        /// The app (its package name).
        bundle_id: String,
        /// An op name, like SCHEDULE_EXACT_ALARM.
        #[arg(long)]
        op: Option<String>,
        /// allow, ignore, deny, default or foreground.
        #[arg(long)]
        mode: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android's notification policy: with no option, the listeners and do-not-disturb access (and,
    /// with `--bundle-id`, the app's posting and channels); `--enabled true`, `--dnd-access true`
    /// and `--listener pkg/.Svc --listener-access true` set and read back.
    NotificationPolicy {
        device: String,
        #[arg(long)]
        bundle_id: Option<String>,
        /// Whether the app may post (the POST_NOTIFICATION op, API 33+).
        #[arg(long)]
        enabled: Option<bool>,
        /// Whether the app has do-not-disturb access.
        #[arg(long)]
        dnd_access: Option<bool>,
        /// A notification listener's component, package/class.
        #[arg(long)]
        listener: Option<String>,
        /// Allow (true) or disallow (false) `--listener`.
        #[arg(long)]
        listener_access: Option<bool>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: the active notifications (title, text, channel, actions), one app's with `--bundle-id`.
    Notifications {
        device: String,
        #[arg(long)]
        bundle_id: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: post a local notification and read it back.
    NotificationPost {
        device: String,
        /// The notification's text.
        text: String,
        #[arg(long)]
        title: Option<String>,
        /// Its handle (default `simee`); the same tag replaces the last post.
        #[arg(long)]
        tag: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Simulate a memory warning.
    MemoryWarning { device: String },
    /// iOS: bring back the legacy input path after the device switched its input to dtuhidd
    /// (Xcode 27's Device Hub does; simee's input goes through dtuhidd until then). Restarts
    /// backboardd and SpringBoard, about 10 s.
    RepairInput { device: String },
    /// Rotate a device 90° clockwise, or (iOS) to an orientation. Without one, iOS turns one step from
    /// the orientation the device reports now, so a turn made elsewhere counts.
    Rotate {
        device: String,
        /// portrait, landscape-right, portrait-upside-down or landscape-left (iOS).
        #[arg(long)]
        orientation: Option<String>,
        /// Android: lock (true) or unlock (false) auto-rotate, instead of turning.
        #[arg(long)]
        lock: Option<bool>,
        /// Android: the side a locked display holds, 0 (upright), 1 (90°), 2 (180°) or 3 (270°), instead of turning.
        #[arg(long)]
        user_rotation: Option<u8>,
        /// iPhone Duo: how it turns: relay (the hinge relay, about 0.3 s, iOS 27.2), sweep (the
        /// display tool's, seconds) or auto (the relay, else the sweep; the default).
        #[arg(long)]
        via: Option<String>,
    },
    /// Set a foldable's hinge: fold, unfold, a posture (closed, half-opened, opened, flipped, tent) or an angle (0-180;
    /// 0-360 on a dual-screen). Android foldables, and the iPhone Duo (iOS: closed, half-opened, laptop, tent, opened, 0-180).
    Fold {
        device: String,
        /// fold, unfold, a posture or an angle; or give --angle.
        #[arg(required_unless_present = "angle", conflicts_with = "angle")]
        posture: Option<String>,
        /// The hinge angle in degrees (as a number in place of the posture).
        #[arg(long, allow_negative_numbers = true)]
        angle: Option<f64>,
        /// iOS: move the iPhone Duo's hinge to --angle through the runtime's hinge relay, as Xcode's
        /// hinge slider does (iOS 27.2): it returns once the angle is sent, and the hinge gets there
        /// over 0.3 s.
        #[arg(long)]
        continuous: bool,
        /// iOS: sweep (SpringBoard's synthetic sweep, the default) or hand (a replay of its hand recording).
        #[arg(long)]
        motion: Option<String>,
        /// iOS: a sweep's duration in seconds (0-10; default: SpringBoard's median hand fold).
        #[arg(long)]
        duration: Option<f64>,
        /// iOS: a sweep's profile: continuous (the default), fade or default (SpringBoard's).
        #[arg(long)]
        profile: Option<String>,
        /// iOS: a hand replay's speed: fast, medium (the default), slow or any.
        #[arg(long)]
        band: Option<String>,
        /// iOS: the orientation SpringBoard is told with the fold: portrait, landscape-right, portrait-upside-down or landscape-left.
        #[arg(long)]
        orientation: Option<String>,
    },
    /// Android XR: recenter, rotate X Y Z (radians), move DX DY DZ (meters), options day|night
    /// PASSTHROUGH (0-1), input mouse|hand|eye, viewport pan|zoom|rotate, pointer X Y \[PHASE\].
    Xr {
        device: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Apple Vision Pro: gaze X Y, pinch X Y \[click|down|move|up\] (the screenshot's pixels),
    /// look YAW PITCH (degrees: positive turns left and looks up), move DX DY DZ (meters: right,
    /// up, back), recenter. Prints the head: yaw, pitch and position.
    Vision(VisionArgs),
    /// Touch the touchpad beside the screen (Android XR display glasses), in touchpad units: X Y
    /// [down|move|up|tap], or swipe with --to X2 Y2.
    Touchpad {
        device: String,
        x: u32,
        y: u32,
        /// down, move, up or tap (the default).
        phase: Option<String>,
        /// Swipe to this point instead.
        #[arg(long, num_args = 2, value_names = ["X2", "Y2"])]
        to: Option<Vec<u32>>,
        /// The swipe's duration.
        #[arg(long, default_value_t = 300)]
        duration_ms: u64,
    },
    /// A stylus on the touch screen, in pixels: X Y [tap|hover|down|move|up|leave], or a stroke
    /// with --to X2 Y2; --button holds the barrel button, --eraser uses the eraser end. On an iPad
    /// it is the Apple Pencil: tap, down, move, up and strokes only (no hover, pressure, button or
    /// eraser in the simulator).
    #[command(alias = "pencil")]
    Stylus {
        device: String,
        x: u32,
        y: u32,
        /// tap (the default), hover, down, move, up or leave (Android).
        phase: Option<String>,
        /// Draw a stroke to this point instead.
        #[arg(long, num_args = 2, value_names = ["X2", "Y2"])]
        to: Option<Vec<u32>>,
        /// Pressure while touching, 1-255 (Android).
        #[arg(long)]
        pressure: Option<u8>,
        /// Hold the barrel button.
        #[arg(long)]
        button: bool,
        /// The eraser end.
        #[arg(long)]
        eraser: bool,
        /// The stroke's duration.
        #[arg(long, default_value_t = 300)]
        duration_ms: u64,
    },
    /// Turn a watch's crown (Wear OS rotary input, Apple Watch Digital Crown) by some ticks
    /// (negative turns back).
    #[command(allow_negative_numbers = true)]
    Rotary {
        device: String,
        ticks: i64,
        /// Apple Watch: the turn in Digital Crown units instead of ticks.
        #[arg(long)]
        delta: Option<f64>,
    },
    /// An Apple Watch hand gesture: double-tap or wrist-flick.
    WatchGesture { device: String, gesture: String },
    /// Link devices that work together: a watch and its phone (Wear OS or Apple Watch), an Android
    /// XR headset or pair of glasses and a phone (glasses share Bluetooth through the link's own
    /// netsimd; both restart to join). The kind comes from the form factors. A Wear OS pair needs both
    /// devices running (the phone first) and may stay pending on a consent screen on the phone.
    Link(Box<LinkArgs>),
    /// Remove a link by id, or every link of a device (of a kind).
    Unlink(Box<UnlinkArgs>),
    /// List links, with their state derived now.
    Links(Box<LinksArgs>),
    /// One link, probed now, with each check; a Wear OS pair whose bridge is gone is rebuilt first.
    LinkStatus(Box<LinkStatusArgs>),
    /// Swipe on the Siri Remote's touch surface (Apple TV): up, down, left or right.
    RemoteSwipe { device: String, direction: String },
    /// The iPad's pointer: move it to a point in pixels and hover, or click, press (down) or
    /// release (up) a button there, or drag with --to X2 Y2.
    Pointer {
        device: String,
        x: f64,
        y: f64,
        /// move (the default), click, down or up.
        action: Option<String>,
        /// primary (the default) or secondary.
        #[arg(long, default_value = "primary")]
        button: String,
        /// How long a click holds the button, in milliseconds.
        #[arg(long, default_value_t = 80)]
        hold: u64,
        /// Drag to this point instead (press at X Y, move, release).
        #[arg(long, num_args = 2, value_names = ["X2", "Y2"])]
        to: Option<Vec<f64>>,
    },
    /// Attach (`on`) or detach (`off`) an iPhone's CarPlay display (any iOS runtime; iOS 27 through a CarPlayApp shim).
    Carplay { device: String, state: String },
    /// Android Automotive's vehicle HAL: list every property, read one, or set one, e.g.
    /// `vehicle car gear drive`, `vehicle car speed 12.5`, `vehicle car IGNITION_STATE`.
    #[command(allow_negative_numbers = true)]
    Vehicle {
        device: String,
        /// A VHAL property name (GEAR_SELECTION, or gear, speed, ignition, night, parking-brake)
        /// or id (0x11600207); none lists every property.
        property: Option<String>,
        /// Set the property to this (typed by the property: drive, 12.5, true, 2,0).
        value: Option<String>,
        /// The area (seat, door, ...) id; default 0, the global area.
        #[arg(long)]
        area: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Device cameras: the host's camera sources, and which one feeds each device camera (saved
    /// with the device, so links come back on every boot). Android now; iOS with #322.
    Camera {
        #[command(subcommand)]
        command: CameraCmd,
    },
    /// A device's trusted certificate authorities: list them (system and user, and whether the
    /// device trusts this host's simee inspection CA), install a PEM CA, remove one by fingerprint.
    Certs {
        #[command(subcommand)]
        command: CertsCmd,
    },
    /// iOS: the goldens a farm is cloned from (`boot-many --clone-from`): a simulator booted once
    /// until it settled, shut down and never booted again. `ensure` prints the UDID of the one for a
    /// device type and runtime, building it when there is none or its runtime's build changed.
    Golden {
        #[command(subcommand)]
        command: GoldenCmd,
    },
    /// A device's accessibility tree, read from the host with nothing installed in the device or
    /// the app: `tree` prints each element's role, label, bounds and state in reading order;
    /// `element` names the one at a screen pixel
    A11y {
        #[command(subcommand)]
        command: a11y_cli::A11yCmd,
    },
    /// Performance history: series by device, metric and time; records (traces, hangs, audits);
    /// how long they are kept; budgets, baselines and checks. The store is `$SIMEE_PERF_DIR`, else
    /// `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows).
    Perf {
        #[command(subcommand)]
        command: perf_cli::PerfCmd,
    },
    /// The tools devices depend on (Android SDK packages, simee's renderer, AVD homes, goldens):
    /// what they take on this host, what uses them.
    Tooling {
        #[command(subcommand)]
        command: tooling_cli::ToolingCmd,
    },
    /// What devices, Android system images, Apple simulator runtimes, goldens, recordings and caches
    /// take on disk: a table, largest first, with last use, what each is used by or why it is
    /// kept, totals by kind and one-command suggestions. Changes nothing (docs/storage.md)
    Storage(storage_cli::StorageArgs),
    /// An app's preferences (Android SharedPreferences and DataStore, iOS user defaults and
    /// app-group suites): print every key, typed, or one store's; `--stores` lists the store ids;
    /// `--write key=value:type` and `--delete key` change a store; `--follow` prints each change
    /// as the app makes it
    Prefs(prefs_cli::PrefsArgs),
    /// Every window on every display with its accessibility tree, in one read: an observe frame of
    /// wire format v1 (docs/observe.md) as one JSON line (iOS: app, keyboard, alert and
    /// SpringBoard windows, read by simee's in-device helper)
    Observe(observe_cli::ObserveArgs),
    /// The device's UI as it changes: the observe frame, then each diff as a JSON line, until the
    /// feed ends, `--count` frames, or Ctrl+C (docs/observe.md "Watching")
    Watch(observe_cli::WatchArgs),
    /// iOS: the simulators' memory sampled every `--interval-ms` (1000): one JSON line per sample
    /// with each device's phys_footprint now and its peak so far, and their sum, until `--count`
    /// samples or Ctrl+C (`memory_sample`; scripts/bench/ios-farm.sh reads its peak during boot)
    MemoryWatch(memory_cli::WatchArgs),
    /// Stop the device's UI reader (the one `observe` and `watch` start) and give back what it
    /// holds: on Android the device's UiAutomation connection, so uiautomator and instrumentation
    /// tests can connect; on iOS the accessibility helper, and an asserted automation mode. Ends
    /// its watch feed
    ObserveStop(observe_cli::StopArgs),
    /// Run an accessibility action on one node, addressed by its window id and key from observe
    /// (`click`, `scroll_forward`, `set_text --text ...`, `clear_text`, `custom:<label>`...); a key
    /// that is gone is refused as `stale`. Both platforms; iOS's names in docs/observe.md "Actions"
    Act(observe_cli::ActArgs),
    /// Run a global action through the UI reader: back, home, recents, notifications,
    /// quick_settings, power_dialog, lock_screen...; iOS: home
    GlobalAction(observe_cli::GlobalArgs),
    /// The node at a screen pixel, from one observe read: its window, key and fields
    HitTest(observe_cli::HitArgs),
    /// The software keyboard: shown, its type and return key, as one JSON line; `--hide` hides it
    /// first and waits for it to go
    Keyboard(observe_cli::KeyboardArgs),
    /// Perform the focused text field's editor action (go, search, send, done, next), as its
    /// return key does; refused when no keyboard is shown or its return key is another action
    ImeAction(observe_cli::ImeActionArgs),
    /// Android: the system alert on top of the screen (an ANR or crash dialog, a permission prompt)
    /// as one JSON line, or `null`; `--press accept|deny|<label>` presses its button. An ANR of a
    /// system process is only ever answered with Wait
    SystemAlert(observe_cli::SystemAlertArgs),
    /// What is in front: the foreground app and pid, Android's resumed activity and task, whether
    /// the screen is on and the device locked, the rotation or orientation, and on iOS whether the
    /// App Switcher is up. Prints one `field: value` line per known field
    Foreground {
        device: String,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// iOS: open Siri with a typed request, as if PHRASE had been spoken; prints the result once
    /// Siri has the request (its answer is on screen: read it with observe or a screenshot)
    Siri {
        device: String,
        phrase: String,
        /// auto (default) or native; stock is unsupported (simctl has no Siri).
        #[arg(long)]
        backend: Option<String>,
    },
    /// iOS simulator: launch an app with AutoMobile's prototype agent inserted (`scripts/ondevice-build.sh
    /// ios:prototype-agent` builds it) and check its handshake; prints the result: the pid, and the
    /// agent's port, token, version and capabilities
    PrototypeLaunch {
        device: String,
        bundle_id: String,
        /// Environment for the app, `KEY=VALUE` (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// auto (default) or native; stock is unsupported (no stock tool inserts the agent).
        #[arg(long)]
        backend: Option<String>,
        /// Arguments for the app.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// CtrlProxy on a device; prints the result. iOS: the XCTest runner on a simulator (install, start
    /// (waits for its /health), status or stop). Android: its APK and accessibility service over adb
    /// (install, enable, status or remove)
    Ctrlproxy {
        device: String,
        /// iOS: install, start, status (default) or stop. Android: install, enable, status (default) or remove.
        action: Option<String>,
        /// The runner's .xctestrun from `scripts/ondevice-build.sh ios` (install and start).
        #[arg(long)]
        xctestrun: Option<String>,
        /// Android: the APK from `scripts/ondevice-build.sh android` (install).
        #[arg(long)]
        apk: Option<String>,
        /// Android: the versionName status expects; another one reads as version_mismatch.
        #[arg(long)]
        version: Option<String>,
        /// iOS: the host port the runner serves on (start: the first free one from 8765 by default).
        /// Android: the host port status forwards to the service's (a free one by default).
        #[arg(long)]
        port: Option<u16>,
        /// How long a start waits for the runner, in milliseconds (180000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// The app the runner drives by default (start).
        #[arg(long)]
        bundle_id: Option<String>,
        /// auto (default), native or stock.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Android: show, patch, dismiss, inspect or await events of a prototype spec through CtrlProxy;
    /// prints the result
    Prototype {
        device: String,
        /// show, patch, dismiss, status, inspect or await_event.
        action: String,
        /// show: the spec as a file path or JSON text.
        #[arg(long)]
        spec: Option<String>,
        /// patch, dismiss, status and await_event: the prototype's id.
        #[arg(long)]
        id: Option<String>,
        /// patch: the ops as a file path or JSON text (an array).
        #[arg(long)]
        patch: Option<String>,
        /// patch: the revision the patch was built on (needed when an op touches /state).
        #[arg(long)]
        base_revision: Option<u64>,
        /// dismiss: every prototype on the device.
        #[arg(long)]
        all: bool,
        /// await_event: how long to wait, in milliseconds (10000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// await_event: only an event of this name.
        #[arg(long)]
        name: Option<String>,
        /// await_event: only an event of this kind (emit, change, ...).
        #[arg(long)]
        kind: Option<String>,
        /// await_event: only an event after this sequence number.
        #[arg(long)]
        after_sequence: Option<u64>,
        /// auto (default) or native; stock answers unsupported.
        #[arg(long)]
        backend: Option<String>,
    },
    /// Wake the screen and dismiss the lock screen (Android: with the PIN when the lock is secure);
    /// prints the result: the steps it took and the screen's state after
    WakeAndUnlock {
        device: String,
        /// Android: the screen lock's PIN (digits). It is never logged or echoed, but a command line
        /// is visible to other users' `ps`: `--pin -` reads it from the first line of stdin instead.
        #[arg(long)]
        pin: Option<String>,
        /// The whole call's limit in seconds (default 20).
        #[arg(long)]
        timeout: Option<u64>,
        /// auto (default), native or stock (Android: the `adb` binary; iOS has only native).
        #[arg(long)]
        backend: Option<String>,
    },
    /// Free disk by a rule (`--unused 14d`, `--orphaned`, `--broken`, `--created-by lane`) or by
    /// name. Plans by default and deletes nothing; `--run` shows the plan, asks once and deletes
    /// what it selected. Running, kept and linked devices and anything in use are never selected
    Reclaim(storage_cli::ReclaimArgs),
    /// Keep items out of every reclaim (`--keep`, `--unkeep`), or tag who created them
    /// (`--created-by test`)
    StorageMark(storage_cli::MarkArgs),
    /// Publish device screens over WHIP (WebRTC): start, inspect, keep alive and stop streams.
    /// Streams live in a running `simee serve` (never in this process).
    Stream {
        #[command(subcommand)]
        command: stream_cli::StreamCmd,
    },
    /// Record a device's screen (H.264 segments, markers and a manifest in a directory per recording):
    /// `start` records in the foreground until Ctrl-C, `start --detach` hands the recording to a
    /// running `simee serve`.
    Record {
        #[command(subcommand)]
        command: record_cli::RecordCmd,
    },
    /// The recordings on this host, newest first.
    Recordings(record_cli::ListArgs),
    /// One recording: show its manifest, read its rows (`events`) or a frame (`frame`), delete it, pin or unpin it.
    Recording {
        #[command(subcommand)]
        command: record_cli::RecordingCmd,
    },
    /// Send commands to an Android device's emulator console (`adb emu`'s protocol).
    Console {
        device: String,
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
    /// Drains the host's transcode queue in this process (what a foreground `record start` starts, detached, when it stops).
    #[command(hide = true)]
    TranscodeWorker,
    /// Serve the JSON-lines API on a unix socket, or a named pipe on Windows (default `$SIMEE_SOCKET`, else `$TMPDIR/simee.sock` or `\\.\pipe\simee-<sid>`).
    Serve {
        #[arg(long)]
        socket: Option<std::path::PathBuf>,
    },
    /// Call an API method on a running server, e.g. `simee call processes '{"device":"booted"}'`.
    Call {
        method: String,
        /// JSON parameters.
        #[arg(default_value = "{}")]
        params: String,
        #[arg(long)]
        socket: Option<std::path::PathBuf>,
    },
    /// Serve MCP on stdin and stdout, so an agent can do everything simee can: every API method as
    /// a tool, devices as resources, long operations as tasks, a device view as an app. Configure
    /// it in the agent's MCP settings as the command `simee mcp` (see docs/mcp.md). With `--http`,
    /// serve MCP's Streamable HTTP transport instead, at `http://ADDR/mcp`.
    #[command(args_conflicts_with_subcommands = true)]
    Mcp {
        /// `install` writes a client's MCP config; `config` prints it (docs/mcp-clients.md).
        #[command(subcommand)]
        action: Option<mcp_install::McpAction>,
        /// Serve Streamable HTTP on ADDR (default 127.0.0.1:8377). Every request needs a bearer
        /// token (see `--token-file`); a non-loopback ADDR also needs TLS (`--tls-cert` and
        /// `--tls-key`, or `--tls-self-signed`) or `--insecure-remote`.
        #[arg(long, value_name = "ADDR", num_args = 0..=1, default_missing_value = sim_mcp::http::DEFAULT_ADDR)]
        http: Option<String>,
        /// Bearer tokens, one per line, in a file of your own that only you can read, in a
        /// directory others can't write; created with a random token if missing (default:
        /// `mcp-token` in simee's state directory, reused on later runs). Rotate a token by
        /// rewriting the file.
        #[arg(long, value_name = "PATH", requires = "http")]
        token_file: Option<std::path::PathBuf>,
        /// Serve without a token, on a loopback ADDR only. Any local user or process, and anything
        /// a reverse proxy on this host forwards, can then drive the devices.
        #[arg(long, requires = "http", conflicts_with = "token_file")]
        no_auth: bool,
        /// Serve a non-loopback ADDR over plain HTTP: the token crosses the network in the clear,
        /// so use a trusted network or a TLS proxy. Not needed with TLS.
        #[arg(long, alias = "insecure", requires = "http")]
        insecure_remote: bool,
        #[command(flatten)]
        // Boxed: these two make `mcp` the enum's one large variant (more so where a path is wider, as on Windows).
        safety: Box<mcp_safety::McpSafety>,
        #[command(flatten)]
        tls: Box<McpTls>,
        #[command(flatten)]
        oauth: Box<McpOauth>,
    },
    /// Read the audit log `simee mcp` keeps of every tool call: client, tool, arguments (secrets
    /// removed), how it ended and how long it took (docs/mcp-safety.md).
    McpAudit(mcp_safety::McpAudit),
    /// Run a program inside the device (e.g. `defaults`, `log`, `launchctl`, `notifyutil`, `heap`).
    #[command(disable_help_flag = true)]
    Exec {
        device: String,
        /// Environment for the program, `KEY=VALUE` (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Android: run it as root (adbd's root, else `su 0`); a device with neither (a user build)
        /// refuses and runs nothing.
        #[arg(long)]
        root: bool,
        program: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// `simee camera`'s commands.
#[derive(Subcommand)]
enum CameraCmd {
    /// The host's cameras (built-in, external, Continuity Camera, virtual ones such as OBS) and
    /// the synthetic sources, with the host's camera permission (read, never prompted for).
    Sources {
        /// Only these: host (the host's cameras), virtual (its virtual cameras) or synthetic.
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Feed a device camera from a source: an id (qr:hello, pattern:testcard, text:Hi,
    /// image:PATH, video:PATH (macOS, Linux), solid:red, webcam:ID, none) or part of a host camera's name (`obs` finds "OBS
    /// Virtual Camera"; a name that matches several fails, listing them). The back camera unless
    /// --front or --both.
    Link {
        device: String,
        source: String,
        /// The back camera (the default).
        #[arg(long, conflicts_with_all = ["front", "both"])]
        back: bool,
        #[arg(long, conflicts_with = "both")]
        front: bool,
        #[arg(long)]
        both: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove a device camera's link (both unless --back or --front): it goes back to the AVD's
    /// own camera.
    Unlink {
        device: String,
        #[arg(long, conflicts_with = "front")]
        back: bool,
        #[arg(long)]
        front: bool,
        #[arg(long)]
        json: bool,
    },
    /// Each linked device camera (of one device, or of every device) and its state.
    Links {
        device: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// `simee golden`'s commands.
#[derive(Subcommand)]
enum GoldenCmd {
    /// The golden of a device type on a runtime: the recorded one while it is valid, else built
    /// (created, booted once until settled, shut down: 20 s to minutes). Prints its UDID.
    Ensure {
        device_type: String,
        runtime: String,
        /// The new golden's name (default `simee golden <device type> <runtime>`).
        #[arg(long)]
        name: Option<String>,
        /// Build a new one even when the recorded one is valid.
        #[arg(long)]
        rebuild: bool,
        /// The golden's recipe: its one boot runs with this launchd profile (`slim`), so clones
        /// inherit what that first boot leaves. A golden built with another profile is rebuilt.
        #[arg(long)]
        profile: Option<String>,
        /// Seconds the boot may take to settle (default 600).
        #[arg(long)]
        settle_timeout: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// The recorded goldens, one per line: UDID, runtime build, valid or why not, name.
    List {
        #[arg(long)]
        json: bool,
    },
}

/// `simee certs`'s commands.
#[derive(Subcommand)]
enum CertsCmd {
    /// The device's trusted CAs, one per line: store, expiry, the start of the SHA-256, the name,
    /// and whether it was added, is simee's or has expired.
    List {
        device: String,
        #[arg(long)]
        json: bool,
    },
    /// Trust the CA in a PEM (or DER) file. Android: --scope system (the default: every app,
    /// until reboot) or user (apps whose network security config trusts user CAs); iOS: user.
    Install {
        device: String,
        path: std::path::PathBuf,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// This host's simee inspection CA (never made here: `network_inspect` makes it) and each device
    /// inspection gave a simee CA: platform, device, on or stale, its proxy's port, and whether it holds an
    /// older CA. Names no device.
    Ca {
        #[arg(long)]
        json: bool,
    },
    /// Stop trusting a CA added to the device, by its SHA-256 (as `list --json` prints it).
    Remove {
        device: String,
        fingerprint: String,
        #[arg(long)]
        json: bool,
    },
}

/// `simee mcp --http`'s TLS flags. They need a build with the `tls` feature (on by default; `cargo build -p simee
/// --features tls` after `--no-default-features`); without it the server says so and doesn't start.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
struct McpTls {
    /// Serve HTTPS (TLS 1.3) with this PEM certificate chain, leaf first.
    #[arg(long, value_name = "PATH", requires_all = ["tls_key", "http"], conflicts_with = "tls_self_signed")]
    tls_cert: Option<std::path::PathBuf>,
    /// The PEM private key of `--tls-cert`.
    #[arg(long, value_name = "PATH", requires = "tls_cert")]
    tls_key: Option<std::path::PathBuf>,
    /// For development: serve HTTPS with a self-signed certificate, made on first use and kept in
    /// simee's state directory (a file only you can read). The server prints the certificate's
    /// SHA-256 fingerprint: pin that in the client.
    #[arg(long, requires = "http")]
    tls_self_signed: bool,
    /// A host name or address the self-signed certificate must also name (repeatable), besides
    /// `localhost`, the loopback addresses and the address bound.
    #[arg(long, value_name = "NAME", requires = "tls_self_signed")]
    tls_name: Vec<String>,
}

/// `simee mcp --http`'s OAuth flags (docs/mcp.md "OAuth"): this server as a resource server that
/// accepts access tokens (JWTs) from an authorization server of your own, checked against its
/// public keys in a file. They need a build with the `tls` feature.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
struct McpOauth {
    /// Accept OAuth access tokens, and publish protected resource metadata (RFC 9728). The URL
    /// clients reach the endpoint at, such as `https://box.lan:8377/mcp`: a token's `aud` must be
    /// exactly this. Without `--token-file`, these tokens are the only credentials.
    #[arg(long, value_name = "URL", requires_all = ["oauth_issuer", "oauth_jwks", "http"])]
    oauth_resource: Option<String>,
    /// The `iss` of the access tokens accepted.
    #[arg(long, value_name = "URL", requires = "oauth_resource")]
    oauth_issuer: Option<String>,
    /// The issuer's public keys: a JWK Set file (RSA and P-256 keys), re-read when it changes.
    #[arg(long, value_name = "PATH", requires = "oauth_resource")]
    oauth_jwks: Option<std::path::PathBuf>,
    /// An authorization server the metadata names for clients (repeatable; default: the issuer).
    #[arg(long, value_name = "URL", requires = "oauth_resource")]
    oauth_authorization_server: Vec<String>,
    /// A scope every token must carry (repeatable); also advertised in the metadata.
    #[arg(long, value_name = "SCOPE", requires = "oauth_resource")]
    oauth_scope: Vec<String>,
}

impl McpOauth {
    fn config(&self) -> Option<sim_mcp::http::OAuth> {
        Some(sim_mcp::http::OAuth {
            resource: self.oauth_resource.clone()?,
            issuer: self.oauth_issuer.clone()?,
            jwks: self.oauth_jwks.clone()?,
            authorization_servers: self.oauth_authorization_server.clone(),
            scopes: self.oauth_scope.clone(),
        })
    }
}

/// `simee mcp --http`'s settings: the address (`host:port`, a name resolved to its first address),
/// the token file (or none, `--no-auth`), TLS, the toolsets `SIMEE_MCP_TOOLSETS` names and the screen
/// subscription pace `SIMEE_MCP_SCREEN_FPS` sets.
fn mcp_http_config(
    addr: &str,
    token_file: Option<std::path::PathBuf>,
    no_auth: bool,
    insecure_remote: bool,
    tls: &McpTls,
) -> Result<sim_mcp::http::Config> {
    use std::net::ToSocketAddrs as _;
    let addr = addr
        .to_socket_addrs()
        .with_context(|| format!("--http {addr}: expected HOST:PORT"))?
        .next()
        .with_context(|| format!("--http {addr}: no address"))?;
    let mut config = sim_mcp::http::Config::new(addr);
    config.token_file = token_file;
    config.no_auth = no_auth;
    config.insecure_remote = insecure_remote;
    config.tls = match (&tls.tls_cert, &tls.tls_key) {
        (Some(cert), Some(key)) => Some(sim_mcp::http::Tls::Files { cert: cert.clone(), key: key.clone() }),
        _ if tls.tls_self_signed => Some(sim_mcp::http::Tls::SelfSigned { dir: None, names: tls.tls_name.clone() }),
        _ => None,
    };
    config.toolsets = sim_mcp::Toolsets::from_env().map_err(anyhow::Error::msg)?;
    config.timing = sim_mcp::server::Timing::from_env().map_err(anyhow::Error::msg)?;
    Ok(config)
}

/// `simee exec --help` (or `-h`) right after `exec` is help for exec; `exec` has no help flag of
/// its own so that `simee exec <device> <program> --help` reaches the program.
fn help_for_exec<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = args.into_iter().collect();
    if args.get(1).is_some_and(|a| a == "exec") && args.get(2).is_some_and(|a| a == "--help" || a == "-h") {
        args.splice(1..3, ["help".into(), "exec".into()]);
    }
    args
}

fn main() -> Result<()> {
    let args = help_for_exec(std::env::args_os());
    // The hot commands in their plain form skip building clap's whole tree (#3017).
    let cli = match fast_args::parse(&args, std::env::var_os("SIMEE_LEASE_OWNER")) {
        Some(cli) => cli,
        None => Cli::parse_from(args),
    };
    let set = command_set(cli.set.as_deref(), std::env::var(sim_core::device::DEVICE_SET_ENV).ok().as_deref());
    if cli.set.is_some() && matches!(cli.command, Cmd::Serve { .. } | Cmd::Mcp { .. }) {
        anyhow::bail!("--set names the device set of one command; start a server on a set with SIMEE_IOS_DEVICE_SET=<dir>");
    }
    match &cli.command {
        Cmd::Serve { socket } => {
            let path = socket.clone().unwrap_or_else(sim_api::default_socket);
            eprintln!("simee API on {}", path.display());
            // Until SIGINT or SIGTERM, then a shutdown in order: 130 or 143.
            let code = sim_api::serve(&path)?;
            std::process::exit(code);
        }
        Cmd::TranscodeWorker => {
            let code = sim_api::run_transcode_worker().map_err(anyhow::Error::msg)?;
            std::process::exit(code);
        }
        Cmd::McpAudit(audit) => {
            with_std_streams(|out, _| audit.run(out))?;
            return Ok(());
        }
        Cmd::Ui(a) => {
            let ctx = desktop_cli::Ctx::current()?;
            let mut host = desktop_cli::System { ask: &mut ask_a_person };
            return with_std_streams(|out, err| desktop_cli::run(a.clone(), &ctx, &mut host, out, err));
        }
        Cmd::Mcp { action: Some(action), .. } => {
            let host = mcp_install::Host::current()?;
            return with_std_streams(|out, err| mcp_install::run(action, &host, out, err));
        }
        Cmd::Mcp { http: None, safety, .. } => {
            safety.install()?;
            mcp_shutdown_on_signal()?;
            // A long-running process: it keeps parked devices stopped, as `simee serve` does.
            sim_api::sweep_parked();
            // Methods run in this process, on the server's own threads: nothing but protocol
            // messages may reach stdout.
            let served = sim_mcp::serve_stdio(std::sync::Arc::new(sim_mcp::ApiBackend::new()));
            sim_api::stop_streams();
            served?;
            return Ok(());
        }
        Cmd::Mcp { http: Some(addr), token_file, no_auth, insecure_remote, tls, oauth, safety, .. } => {
            safety.install()?;
            let mut config = mcp_http_config(addr, token_file.clone(), *no_auth, *insecure_remote, tls)?;
            config.oauth = oauth.config();
            mcp_shutdown_on_signal()?;
            sim_api::sweep_parked();
            let served = sim_mcp::http::serve(std::sync::Arc::new(sim_mcp::ApiBackend::new()), config);
            sim_api::stop_streams();
            served?;
            return Ok(());
        }
        Cmd::Call { method, params, socket } => {
            let path = socket.clone().unwrap_or_else(sim_api::default_socket);
            let params: Value = serde_json::from_str(params).context("params must be JSON")?;
            let result = sim_api::call(&path, method, with_owner(with_set(params, set.as_deref()), cli.owner.as_deref()));
            warn_deprecated(method);
            let result = result.map_err(anyhow::Error::msg)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        _ => {}
    }
    let in_process = cli.in_process || flag("SIMEE_IN_PROCESS");
    let mut transport = if in_process { Transport::local() } else { Transport::open(&sim_api::default_socket()) };
    transport.verbose = cli.verbose || flag("SIMEE_VERBOSE");
    transport.require = flag("SIMEE_REQUIRE_SERVER");
    if sim_core::autostart::wanted(in_process, cli.autostart, flag(sim_core::autostart::ENV)) {
        transport.autostart = Some(Box::new(autostart::Autostart { verbose: transport.verbose }));
    }
    transport.set = set;
    transport.owner = cli.owner.clone();
    let ran = with_std_streams(|out, err| run(cli.command, &mut transport, out, err));
    // `simee perf check` ends with its own code (1 failed, 3 nothing evaluated) for CI gates.
    match ran.map_err(|e| e.downcast::<perf_cli::CheckExit>()) {
        Err(Ok(exit)) => {
            eprintln!("{exit}");
            std::process::exit(exit.code);
        }
        Err(Err(e)) => Err(e),
        Ok(()) => Ok(()),
    }
}

/// Runs `f` with the process's stdout and stderr, locked per write. A command must never hold
/// `stdout().lock()` or `stderr().lock()` for its whole run: in-process methods run on worker
/// threads that print too (`xcode_host::probe`'s note), and block forever on a lock the main thread
/// keeps while it waits for them (#1276).
fn with_std_streams<R>(f: impl FnOnce(&mut dyn Write, &mut dyn Write) -> R) -> R {
    f(&mut std::io::stdout(), &mut std::io::stderr())
}

/// `simee mcp` on SIGINT or SIGTERM: the servers stop taking tool calls (each is answered
/// `canceled: server shutting down`), the calls in flight stop at their next safe point and get up
/// to `sim_mcp::drain::DRAIN`, the streams stop with their WHIP DELETE, and the process exits with 130 or
/// 143 (a second signal exits at once). The transports answer until then, so every reply reaches
/// the client first.
fn mcp_shutdown_on_signal() -> Result<()> {
    sim_api::shutdown::watch(|sig| {
        if !sim_mcp::Drain::shared().finish(sim_mcp::drain::DRAIN) {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "simee: calls still running after {} s: stopping anyway", sim_mcp::drain::DRAIN.as_secs());
        }
        sim_api::stop_streams();
        sim_api::shutdown::exit(sig);
    })
    .context("watching SIGINT and SIGTERM")
}

/// `--set`'s directory as it is sent: absolute (the process that runs the method may be a server
/// elsewhere), or empty for the default set.
fn set_arg(dir: &str) -> String {
    match dir {
        "" => String::new(),
        dir => std::path::absolute(dir).map_or_else(|_| dir.to_owned(), |p| p.display().to_string()),
    }
}

/// The iOS device set this command works in, sent with every call (#409): `--set`, else this
/// process's `SIMEE_IOS_DEVICE_SET` (`env`), else `""`, the default set. It is always said, so a
/// server never fills it in from its own environment.
fn command_set(flag: Option<&str>, env: Option<&str>) -> Option<String> {
    Some(set_arg(flag.or(env).unwrap_or("")))
}

/// `params` with the command's `set` added when they have none (#409).
fn with_set(params: Value, set: Option<&str>) -> Value {
    with_default(params, "set", set)
}

/// `params` with the lease owner the command acts as (`--owner`), unless the call names its own.
fn with_owner(params: Value, owner: Option<&str>) -> Value {
    with_default(params, "owner", owner)
}

fn with_default(params: Value, key: &str, value: Option<&str>) -> Value {
    let Some(value) = value else { return params };
    let mut params = if params.is_null() { json!({}) } else { params };
    if let Some(p) = params.as_object_mut() {
        p.entry(key).or_insert_with(|| json!(value));
    }
    params
}

/// One line for `device-lease`'s result: the device, whether it is held and by whom.
fn lease_line(r: &Value) -> String {
    let mut line = format!("device={} held={}", text(&r["device"]), r["held"]);
    if let Some(h) = r["holder"].as_object() {
        line.push_str(&format!(" owner={} expires_in_s={}", text(&h["owner"]), h["expires_in_s"]));
    }
    if let Some(released) = r["released"].as_bool() {
        line.push_str(&format!(" released={released}"));
    }
    line
}

/// Whether an on/off environment variable is on (set, not empty, not `0`).
fn flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

/// How a command starts a server when none answers (`SIMEE_AUTOSTART`): [`autostart::Autostart`],
/// or a test's fake.
type Starter = Box<dyn autostart::Start>;

/// How long an in-process command waits for its last HID message to leave.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Where a command's method runs: a matching server already listening, or this process.
///
/// The server is tried on the first method that may be forwarded (`sim_api::forwards`; `boot`
/// and the other methods whose child processes or state belong to the caller never are), with a
/// handshake: it must answer `identity` within `sim_api::HANDSHAKE_TIMEOUT` with this build's,
/// this executable's and this environment's identity. Otherwise (no server, a stale socket, an
/// older or newer build, a suspended or wedged server) the method runs here: silently, or with the
/// reason on stderr (`--verbose`), or not at all (`SIMEE_REQUIRE_SERVER=1`: a farm that counts on
/// the server's warm connections would rather fail than run several times slower).
///
/// With auto-start (`SIMEE_AUTOSTART=1`), a socket nothing serves gets a `simee serve` started on
/// it first; a server that answers but can't be used is left alone, as above.
struct Transport {
    /// The socket still to try.
    socket: Option<std::path::PathBuf>,
    server: Option<sim_api::Client>,
    /// Why the server isn't used, once the handshake has failed (or none was tried: in-process).
    unused: Option<String>,
    /// This process's session, made when a method first runs here.
    local: Option<Box<sim_api::Session>>,
    verbose: bool,
    require: bool,
    /// The command's iOS device set ([`command_set`]), sent with every method.
    set: Option<String>,
    /// The lease owner the command acts as ([`with_owner`]), sent with every method.
    owner: Option<String>,
    /// Starts a server when none answers (`SIMEE_AUTOSTART`); `None`: never.
    autostart: Option<Starter>,
    /// Auto-start was asked for and failed: a method that could go to a server fails, saying why.
    start_failed: bool,
    /// How long the handshake waits for an answer (a test sets a short one).
    handshake: Duration,
}

impl Transport {
    fn local() -> Transport {
        Transport {
            socket: None,
            server: None,
            unused: Some("in-process was asked for".into()),
            local: None,
            verbose: false,
            require: false,
            set: None,
            owner: None,
            autostart: None,
            start_failed: false,
            handshake: sim_api::HANDSHAKE_TIMEOUT,
        }
    }

    /// The server on `socket` if it answers the handshake; else this process.
    fn open(socket: &std::path::Path) -> Transport {
        Transport { socket: Some(socket.to_owned()), unused: None, ..Transport::local() }
    }

    /// The server on `socket` answers but can't be used (`why`): the command runs here. With
    /// auto-start on, say once how to stop it, so the next command can start this build.
    fn refused(&mut self, socket: &std::path::Path, why: &str) {
        if let Some(start) = &self.autostart {
            eprintln!("{}", start.refused_hint(socket, why));
        }
        self.unused = Some(format!("the server on {} can't be used: {why}", socket.display()));
    }

    /// Whether methods that may be forwarded go to a server (handshaking first if not yet tried).
    fn connected(&mut self) -> bool {
        if let Some(socket) = self.socket.take() {
            match sim_api::Client::handshake(&socket, self.handshake) {
                Ok(client) => self.server = Some(client),
                Err(e) if e.starts_with(sim_api::NO_SERVER) => match self.autostart.as_mut().map(|start| start.start(&socket)) {
                    None => self.unused = Some(e),
                    Some(Ok(client)) => self.server = Some(client),
                    Some(Err(autostart::Failure::Refused(why))) => self.refused(&socket, &why),
                    Some(Err(autostart::Failure::Failed(why))) => {
                        self.unused = Some(why);
                        self.start_failed = true;
                    }
                },
                Err(e) => self.refused(&socket, &e),
            }
        }
        self.server.is_some()
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.route(method, params, false).map(|(result, _)| result)
    }

    /// [`Transport::call`] taking a result's bytes raw (a PNG), on the server (a binary reply)
    /// or here: the result and those bytes.
    /// [`Transport::call`] that never goes to a server: for what lives and dies with this process.
    fn call_here(&mut self, method: &str, params: Value) -> Result<Value> {
        let params = with_owner(with_set(params, self.set.as_deref()), self.owner.as_deref());
        if self.verbose {
            eprintln!("simee: `{method}` runs in this process (a take of this command)");
        }
        let session = self.local.get_or_insert_with(Box::default);
        let result = sim_api::call_method(session, method, &params);
        warn_deprecated(method);
        result.map_err(anyhow::Error::msg)
    }

    /// [`Transport::call`] that always goes to the server (after `connected` said one answers).
    fn call_server(&mut self, method: &str, params: Value) -> Result<Value> {
        let params = with_owner(with_set(params, self.set.as_deref()), self.owner.as_deref());
        let Some(client) = self.server.as_mut() else { anyhow::bail!("no server answered") };
        let result = client.call(method, &params);
        warn_deprecated(method);
        result.map_err(anyhow::Error::msg)
    }

    fn call_binary(&mut self, method: &str, params: Value) -> Result<(Value, Option<Vec<u8>>)> {
        self.route(method, params, true)
    }

    fn route(&mut self, method: &str, params: Value, binary: bool) -> Result<(Value, Option<Vec<u8>>)> {
        let params = with_owner(with_set(params, self.set.as_deref()), self.owner.as_deref());
        let forwards = sim_api::forwards(method);
        let forward = forwards && self.connected();
        if forwards && !forward {
            let why = self.unused.as_deref().unwrap_or("no server");
            if self.start_failed {
                anyhow::bail!("{} is set and no server could be started for `{method}`: {why}", sim_core::autostart::ENV);
            }
            if self.require {
                anyhow::bail!("SIMEE_REQUIRE_SERVER is set and `{method}` would run in this process: {why}");
            }
            if self.verbose {
                eprintln!("simee: `{method}` runs in this process: {why}");
            }
        } else if self.verbose {
            eprintln!("simee: `{method}` runs {}", if forward { "on the server" } else { "in this process (it always does)" });
        }
        let result = match (&mut self.server, forward) {
            (Some(client), true) if binary => client.call_binary(method, &params),
            (Some(client), true) => client.call(method, &params).map(|result| (result, None)),
            _ => {
                sim_api::track_input();
                let session = self.local.get_or_insert_with(Box::default);
                match binary {
                    true => sim_api::call_method_binary(session, method, &params),
                    false => sim_api::call_method(session, method, &params).map(|result| (result, None)),
                }
            }
        };
        warn_deprecated(method);
        result.map_err(anyhow::Error::msg)
    }

    /// HID messages are delivered asynchronously: a command that ran in this process waits (up to
    /// [`FLUSH_TIMEOUT`]) for the last one to leave before the process (and its HID client)
    /// exits. A server keeps its client, so there is nothing to wait for.
    fn flush(&self) {
        if self.local.is_some() && !sim_api::flush_input(FLUSH_TIMEOUT) && self.verbose {
            eprintln!("simee: input was still being sent after {} ms", FLUSH_TIMEOUT.as_millis());
        }
    }
}

/// A deprecated method's notice, on stderr so the output a script parses stays the same.
fn warn_deprecated(method: &str) {
    if let Some(warning) = sim_api::deprecation(method) {
        eprintln!("simee: warning: {warning}");
    }
}

/// The stream commands' view of the transport: only a server answers. A stream dies with the
/// process that holds it and sends its WHIP DELETE only if that process stops it, so one started
/// here would be gone when this command exits.
struct ServerOnly<'a>(&'a mut Transport);

impl stream_cli::Api for ServerOnly<'_> {
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        if !self.0.connected() {
            let why = self.0.unused.as_deref().unwrap_or("no server answered");
            anyhow::bail!(
                "`simee stream` needs a running server of this build (`simee serve`): a stream lives in the process that started it and \
                 would die with this command without sending its WHIP DELETE ({why})"
            );
        }
        self.0.call(method, params)
    }
}

/// `simee record ...`, in a frame of its own: the dispatcher's holds every arm's locals at once, and a
/// debug test thread's stack (Windows: 1 MiB) has little to spare.
#[inline(never)]
fn record(transport: &mut Transport, command: record_cli::RecordCmd, out: &mut dyn Write) -> Result<()> {
    let mut wait = match &command {
        record_cli::RecordCmd::Start(args) if !args.detach() => Some(record_cli::ctrl_c_to_stop()?),
        _ => None,
    };
    let mut api = RecordApi(transport);
    let mut never = |_: Duration| true;
    match wait.as_mut() {
        Some(wait) => record_cli::run(command, &mut api, wait, out),
        None => record_cli::run(command, &mut api, &mut never, out),
    }
}

/// The record commands' view of the transport: a take of the foreground `record start` runs in this
/// process; everything else goes where any method goes (a matching server, else here).
struct RecordApi<'a>(&'a mut Transport);

impl record_cli::Api for RecordApi<'_> {
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.0.call(method, params)
    }

    fn call_here(&mut self, method: &str, params: Value) -> Result<Value> {
        self.0.call_here(method, params)
    }

    fn call_server(&mut self, method: &str, params: Value) -> Result<Value> {
        self.0.call_server(method, params)
    }

    fn transcode_worker(&mut self) -> Result<bool> {
        Ok(sim_api::spawn_transcode_worker(&std::env::current_exe()?)?)
    }

    fn server(&mut self) -> Result<()> {
        if self.0.connected() {
            return Ok(());
        }
        anyhow::bail!("{}", self.0.unused.as_deref().unwrap_or("no server answered"))
    }
}

/// A path parameter made absolute here, so a server with another working directory reads and
/// writes the same file this process would.
fn absolute(path: &str) -> String {
    std::path::absolute(path).map_or_else(|_| path.to_owned(), |p| p.display().to_string())
}

/// Whether a screenshot path names a JPEG file (`.jpg`, `.jpeg`, any case).
fn jpeg_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
}

/// What a `screenshot` command asked of the image's shape.
struct ShotAsk {
    scale: Option<f64>,
    max_size: Option<u64>,
    jpeg: bool,
}

/// A server that predates the shaping parameters ignores them and answers with the full-size PNG,
/// which would be saved as `shot.jpg` with exit 0. A reply that lacks what the request implies
/// (`format` for JPEG; `image_width` for a `scale` below 1 or a `max_size` under the screen's
/// longest side) fails instead.
fn check_shot_reply(ask: &ShotAsk, reply: &Value) -> Result<()> {
    let stale = || {
        anyhow::anyhow!(
            "the server answered the screenshot at full size as a PNG, ignoring --scale/--max-size/--format: `simee serve` is older than this CLI; restart it"
        )
    };
    if ask.jpeg && reply["format"].as_str() != Some("jpeg") {
        return Err(stale());
    }
    let longest = reply["width"].as_u64().unwrap_or(0).max(reply["height"].as_u64().unwrap_or(0));
    let shrinks = ask.scale.is_some_and(|s| s < 1.0 && (longest as f64 * s).round() < longest as f64)
        || ask.max_size.is_some_and(|m| m > 0 && m < longest);
    if shrinks && reply.get("image_width").is_none() {
        return Err(stale());
    }
    Ok(())
}

/// Runs one device command and prints its result to `out` (and an in-device program's stderr to
/// `err`).
fn run(command: Cmd, transport: &mut Transport, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let mut call = |method: &str, params: Value| transport.call(method, params);
    let mut input = false;
    match command {
        Cmd::List { json, booted, platform, form_factor } => {
            let devices = call("devices", json!({"booted": booted, "platform": platform, "form_factor": form_factor}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&devices)?)?;
            } else {
                write!(out, "{}", list_text(&devices)?)?;
            }
        }
        Cmd::Doctor { json, fix, yes } => {
            let mut r = call("doctor", json!({}))?;
            if fix {
                let mut ask = |q: &str| ask_a_person(q);
                if doctor::run_fixes(&r, yes, &mut ask, &mut call, err)? {
                    r = call("doctor", json!({}))?;
                }
            }
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                write!(out, "{}", doctor::text(&r))?;
            }
        }
        Cmd::FormFactors { json, platform } => {
            let rows = call("form_factors", json!({"platform": platform}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&rows)?)?;
            } else {
                write!(out, "{}", form_factors_text(&rows))?;
            }
        }
        Cmd::Runtimes { json } => {
            // A person reading the rows gets each unavailable runtime's fix (#2379); `--json`, which
            // scripts and farms repeat, stays one in-process listing unless nothing is usable.
            let runtimes = call("runtimes", json!({"explain": !json}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&runtimes)?)?;
            } else {
                for r in items(&runtimes) {
                    write!(out, "{}", runtime_text(r))?;
                }
            }
        }
        Cmd::DeviceTypes { json } => {
            let types = call("device_types", json!({}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&types)?)?;
            } else {
                for t in items(&types) {
                    writeln!(
                        out,
                        "{} ({}) {}x{} @{}x",
                        text(&t["name"]),
                        text(&t["identifier"]),
                        number(&t["screen_width"]),
                        number(&t["screen_height"]),
                        number(&t["screen_scale"])
                    )?;
                }
            }
        }
        Cmd::Create {
            name,
            device_type,
            runtime,
            platform,
            system_image,
            form_factor,
            device,
            profile,
            companion,
            kind,
            created_by,
            install,
            yes,
            accept_android_sdk_license,
            boot,
            lcd,
            ram_mb,
            heap_mb,
            cores,
            disk_mb,
        } => {
            let mut params = json!({"name": name, "device_type": device_type, "runtime": runtime, "platform": platform,
                "system_image": system_image, "form_factor": form_factor});
            if let Some(device) = device {
                params["device"] = json!(device);
            }
            if let Some(profile) = profile {
                params["profile"] = json!(profile);
            }
            if let Some(companion) = companion {
                params["companion"] = json!(companion);
                params["kind"] = json!(kind);
            }
            if let Some(tag) = created_by.filter(|t| !t.is_empty()) {
                params["created_by"] = json!(tag);
            }
            if boot {
                params["boot"] = json!(true);
            }
            set_hardware(
                &mut params,
                [
                    ("lcd", json!(lcd)),
                    ("ram_mb", json!(ram_mb)),
                    ("heap_mb", json!(heap_mb)),
                    ("cores", json!(cores)),
                    ("disk_mb", json!(disk_mb)),
                ],
            );
            let d = create_cli::create(
                params,
                create_cli::Extras { install, yes, accept_license: accept_android_sdk_license },
                &mut call,
                err,
                &mut ask_a_person,
            )?;
            writeln!(out, "{}", text(&d["udid"]))?;
            if let Some(id) = d["link"]["id"].as_str() {
                writeln!(err, "linked: {id} ({}, {})", text(&d["link"]["kind"]), text(&d["link"]["state"]))?;
            }
            // What the call left out and simee picked; stdout stays the UDID alone.
            for key in ["runtime_picked", "system_image_picked"] {
                if let Some(picked) = d[key].as_str() {
                    writeln!(err, "{}: {picked}", key.trim_end_matches("_picked").replace('_', " "))?;
                }
            }
            // The device is made either way; stdout stays the UDID alone.
            // `applied` true says nothing; false or null (not measured on this runtime) says why.
            let p = &d["profile"];
            if let Some(why) = p["reason"].as_str().filter(|_| p["applied"] != json!(true)) {
                let state = if p["applied"].is_null() { "not verified" } else { "not applied" };
                writeln!(err, "profile {} {state}: {why}", text(&p["name"]))?;
            }
        }
        Cmd::Delete { device } => {
            let r = call("delete", json!({"device": device}))?;
            for id in r["unlinked"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                writeln!(err, "unlinked {id}")?;
            }
        }
        Cmd::Boot {
            device,
            timeout,
            env,
            shaped,
            settle,
            settle_timeout,
            settle_cpu,
            profile,
            audio,
            camera_back,
            camera_front,
            balloon,
            balloon_mib,
            cold,
            wipe_data,
            gpu,
            memory_mb,
            cores,
            companions,
            admission,
            admission_timeout,
            ready,
        } => {
            let env: serde_json::Map<String, Value> =
                env.iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), Value::from(v))).collect();
            let mut params = json!({"device": device, "timeout_s": timeout, "env": env, "shaped": shaped});
            // Only when asked, so `boot` sends what it always has to an Android device (which
            // rejects these with the reason).
            if settle {
                params["settle"] = json!(true);
            }
            if let Some(s) = settle_timeout {
                params["settle_timeout_s"] = json!(s);
            }
            if let Some(c) = settle_cpu {
                params["settle_foreground"] = json!(c == SettleCpu::Foreground);
            }
            if let Some(profile) = profile {
                params["profile"] = json!(profile);
            }
            if audio {
                params["audio"] = json!(true);
            }
            set_balloon(&mut params, balloon, balloon_mib);
            if cold {
                params["cold"] = json!(true);
            }
            if wipe_data {
                params["wipe_data"] = json!(true);
            }
            set_hardware(&mut params, [("gpu", json!(gpu)), ("memory_mb", json!(memory_mb)), ("cores", json!(cores))]);
            if companions {
                params["companions"] = json!(true);
            }
            if let Some(ready) = ready {
                params["ready"] = json!(ready);
            }
            set_admission(&mut params, admission, admission_timeout);
            for (key, source) in [("camera_back", camera_back), ("camera_front", camera_front)] {
                if let Some(source) = source {
                    params[key] = json!(camera_source(&source));
                }
            }
            let timed = call("boot", params)?;
            // What the boot waited out on the way (an Android ANR dialog after boot, #2403).
            if let Some(note) = timed["note"].as_str() {
                writeln!(err, "{note}")?;
            }
            if let Some(line) = balloon_line(&device, &timed["balloon"]) {
                writeln!(err, "{line}")?;
            }
            for c in timed["companions"].as_array().into_iter().flatten() {
                match c["error"].as_str() {
                    Some(why) => writeln!(err, "companion {} ({}) did not boot: {why}", text(&c["name"]), text(&c["role"]))?,
                    None => writeln!(err, "companion {} ({}) booted", text(&c["name"]), text(&c["role"]))?,
                }
            }
            // Without settle or a profile there are no timings, only the admission (#275).
            if timed.get("device").is_some() {
                writeln!(out, "{}", boot_line(&timed))?;
                if timed["settled"] == json!(false) {
                    writeln!(err, "{}", not_settled_line(&timed))?;
                }
                // `--ready ui` was asked for: a UI that never read is a failure for a script's `&&`.
                if let Some(why) = ui_not_ready(&timed) {
                    writeln!(err, "simee: {}: booted, UI not readable ({why})", text(&timed["device"]))?;
                    anyhow::bail!("the device booted but its UI wasn't readable");
                }
            }
        }
        Cmd::BootMany {
            devices,
            clone_from,
            count,
            concurrency,
            timeout,
            settle: _,
            no_settle,
            settle_timeout,
            settle_cpu,
            profile,
            first_port,
            balloon,
            balloon_mib,
            park_spare,
            admission,
            admission_timeout,
            json,
        } => {
            let mut params = json!({"concurrency": concurrency, "timeout_s": timeout});
            match &clone_from {
                Some(golden) => {
                    params["clone_from"] = json!(golden);
                    params["count"] = json!(count);
                }
                None => params["devices"] = json!(devices),
            }
            // Each only when given: the backend has the defaults (iOS settles; Android has no
            // settle and rejects iOS-only parameters).
            for (key, v) in [
                ("settle", no_settle.then_some(json!(false))),
                ("settle_timeout_s", settle_timeout.map(Value::from)),
                ("settle_foreground", settle_cpu.map(|c| json!(c == SettleCpu::Foreground))),
                ("profile", profile.map(Value::from)),
                ("first_port", first_port.map(Value::from)),
                ("park_spare", park_spare.map(Value::from)),
            ] {
                if let Some(v) = v {
                    params[key] = v;
                }
            }
            set_admission(&mut params, admission, admission_timeout);
            set_balloon(&mut params, balloon, balloon_mib);
            let r = call("boot_many", params)?;
            for c in r["cloned"].as_array().into_iter().flatten() {
                writeln!(err, "simee: cloned {} as {} in {} s", text(&c["device"]), text(&c["name"]), c["clone_s"])?;
            }
            let n = if clone_from.is_some() { count.unwrap_or(0) as usize } else { devices.len() };
            print_boot_many(&r, n, json, out, err)?;
            if !json {
                for d in items(&r["devices"]) {
                    if let Some(line) = balloon_line(&text(&d["device"]), &d["balloon"]) {
                        writeln!(err, "{line}")?;
                    }
                }
            }
        }
        Cmd::Park { device, force, balloon_mib } => {
            let mut params = json!({"device": device, "force": force});
            if let Some(mib) = balloon_mib {
                params["balloon_mib"] = json!(mib);
            }
            let r = call("park", params)?;
            if let Some(line) = balloon_line(&device, &r["balloon"]) {
                writeln!(err, "{line}")?;
            }
            writeln!(out, "{}", park_line(&r))?;
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
            for e in items(&r["errors"]) {
                writeln!(err, "simee: not stopped: {}", text(e))?;
            }
        }
        Cmd::DeviceLease { device, action, ttl } => {
            let mut params = json!({"device": device, "action": action, "persist": true});
            if let Some(ttl) = ttl {
                params["ttl_s"] = json!(ttl);
            }
            // A lease is state of the server process: taken in this command's own process it would
            // end with the command, and look taken.
            if action != "status" && !transport.connected() {
                let why = transport.unused.as_deref().unwrap_or("no server answered");
                anyhow::bail!(
                    "`simee device-lease {action}` needs a running server of this build (`simee serve`): a lease lives in the server process and would end with this command ({why})"
                );
            }
            let r = transport.call("device_lease", params)?;
            writeln!(out, "{}", lease_line(&r))?;
            if let Some(previous) = r["previous"]["owner"].as_str() {
                writeln!(err, "simee: took the lease over from `{previous}`")?;
            }
        }
        Cmd::Journal { device, revert, to_seq, reveal } => {
            let mut params = json!({"device": device});
            if revert {
                if let Some(seq) = to_seq {
                    params["to_seq"] = json!(seq);
                }
            } else if reveal {
                params["reveal"] = json!(true);
            }
            // The journal is state of the server process, as a lease is.
            if !transport.connected() {
                let why = transport.unused.as_deref().unwrap_or("no server answered");
                anyhow::bail!(
                    "`simee journal` needs a running server of this build (`simee serve`): the journal lives in the server process ({why})"
                );
            }
            let r = transport.call(if revert { "journal_revert" } else { "journal" }, params)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::Unpark { device, no_ready, ready_timeout } => {
            let r = call("unpark", json!({"device": device, "ready": !no_ready, "ready_timeout_s": ready_timeout}))?;
            let mut line = String::new();
            let keys = [
                "device",
                "parked",
                "continued",
                "recovered",
                "gone",
                "cont_ms",
                "parked_s",
                "frozen_ms",
                "clock_stepped_ms",
                "answer_ms",
                "ready_ms",
            ];
            for key in keys {
                if let Some(v) = r.get(key).filter(|v| !v.is_null()) {
                    line.push_str(&format!("{}{key}={}", if line.is_empty() { "" } else { " " }, text(v)));
                }
            }
            writeln!(out, "{line}")?;
            if let Some(e) = r["ready_error"].as_str() {
                writeln!(err, "simee: continued, not ready: {e}")?;
            }
            for key in ["clock_error", "record_error"] {
                if let Some(e) = r[key].as_str() {
                    writeln!(err, "simee: {e}")?;
                }
            }
        }
        Cmd::Settle { device, timeout, settle_cpu, ready, backend } => {
            let mut params = json!({"device": device, "timeout_s": timeout});
            if let Some(c) = settle_cpu {
                params["foreground"] = json!(c == SettleCpu::Foreground);
            }
            for (key, v) in [("ready", ready), ("backend", backend)] {
                if let Some(v) = v {
                    params[key] = json!(v);
                }
            }
            let r = call("settle", params)?;
            let mut line = format!("settle_s={} procs={} cpu_pct={}", r["settle_s"], r["procs"], r["cpu_pct"]);
            for key in ["foreground_cpu_pct", "background_cpu_pct", "ui_s", "backend_used"] {
                if let Some(v) = r.get(key) {
                    line.push_str(&format!(" {key}={v}"));
                }
            }
            writeln!(out, "{line}")?;
        }
        Cmd::Frames { device, window, watch, json } => {
            let mut params = json!({"device": device});
            if let Some(w) = window {
                params["window_s"] = json!(w);
            }
            loop {
                let r = call("frames", params.clone())?;
                if json {
                    writeln!(out, "{r}")?;
                } else {
                    writeln!(out, "{}", frames_line(&r))?;
                }
                out.flush()?;
                if !watch {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        Cmd::UiUpdates(UiUpdatesArgs { device, app, source, duration, top, mapping, json }) => {
            let r = call("ui_updates", ui_updates_params(&device, &app, source, duration, top, mapping))?;
            if json {
                writeln!(out, "{r}")?;
            } else {
                for line in ui_updates_lines(&r) {
                    writeln!(out, "{line}")?;
                }
                for limit in items(&r["limits"]) {
                    writeln!(err, "simee: {}", text(limit))?;
                }
            }
        }
        Cmd::Profile { device, name, undo } => {
            let r = call("profile", json!({"device": device, "name": name, "undo": undo}))?;
            let changed = if undo { ("enabled", &r["enabled"]) } else { ("disabled", &r["disabled"]) };
            writeln!(out, "profile={} {}={} failed={}", text(&r["name"]), changed.0, changed.1, items(&r["failed"]).len())?;
            for l in items(&r["failed"]) {
                writeln!(err, "simee: {} not {}", text(l), changed.0)?;
            }
            for l in items(&r["kept"]) {
                writeln!(err, "simee: {} left disabled", text(l))?;
            }
        }
        Cmd::Clone { template, name, created_by } => {
            let mut params = json!({"device": template, "name": name});
            if let Some(tag) = created_by.filter(|t| !t.is_empty()) {
                params["created_by"] = json!(tag);
            }
            let d = call("clone", params)?;
            writeln!(out, "{}", text(&d["udid"]))?;
        }
        Cmd::Export { device, to } => {
            let r = call("export", json!({"device": device, "to": absolute(&to)}))?;
            let s = &r["summary"];
            writeln!(
                out,
                "{} disk_bytes={} allocated_bytes={} zero_bytes={} unique_bytes={} bundle_bytes={} chunks={} unique_chunks={} seconds={}",
                text(&r["to"]),
                s["disk_bytes"],
                s["allocated_bytes"],
                s["zero_bytes"],
                s["unique_bytes"],
                s["bundle_bytes"],
                s["chunks"],
                s["unique_chunks"],
                s["seconds"]
            )?;
            for d in items(&r["dropped"]) {
                writeln!(err, "simee: left out {}", text(d))?;
            }
            let caches = items(&r["left_out"]).len();
            if caches > 0 {
                writeln!(err, "simee: left out the contents of {caches} cache and tmp directories")?;
            }
        }
        Cmd::AppExport { device, bundle_id, to, include, root } => {
            let mut params = json!({"device": device, "bundle_id": bundle_id, "to": absolute(&to)});
            if !include.is_empty() {
                params["include"] = json!(include);
            }
            if root {
                params["root"] = json!(true);
            }
            let r = call("app_export", params)?;
            let kinds: Vec<String> = items(&r["parts"]).iter().map(|p| format!("{}={}", text(&p["kind"]), p["bytes"])).collect();
            writeln!(
                out,
                "{} access={} {} bundle_bytes={}",
                text(&r["to"]),
                text(&r["access"]),
                kinds.join(" "),
                r["summary"]["bundle_bytes"]
            )?;
            for d in items(&r["dropped"]) {
                writeln!(err, "simee: left out {}", text(d))?;
            }
        }
        Cmd::AppImport { device, from, root } => {
            let mut params = json!({"device": device, "from": absolute(&from)});
            if root {
                params["root"] = json!(true);
            }
            let r = call("app_import", params)?;
            let applied: Vec<String> = items(&r["applied"]).iter().map(text).collect();
            writeln!(out, "{} applied={} installed={}", text(&r["bundle_id"]), applied.join(","), r["installed"])?;
            for d in items(&r["skipped"]) {
                writeln!(err, "simee: skipped {}", text(d))?;
            }
        }
        Cmd::Import { from, name, allow_mismatch, created_by } => {
            let mut params = json!({"from": absolute(&from), "name": name, "allow_mismatch": allow_mismatch});
            if let Some(tag) = created_by.filter(|t| !t.is_empty()) {
                params["created_by"] = json!(tag);
            }
            let r = call("import", params)?;
            writeln!(out, "{}", text(&r["device"]["udid"]))?;
            writeln!(err, "simee: {}", text(&r["note"]))?;
            for n in items(&r["notes"]) {
                writeln!(err, "simee: {}", text(n))?;
            }
            if r["mismatch"].is_string() {
                writeln!(err, "simee: {}", text(&r["mismatch"]))?;
            }
            for d in items(&r["dropped"]) {
                writeln!(err, "simee: left out {}", text(d))?;
            }
            for line in relink_lines(&r["relink_hints"], &name) {
                writeln!(err, "simee: {line}")?;
            }
        }
        Cmd::Shutdown { device, force } => {
            let p = if force { json!({"device": device, "force": true}) } else { json!({"device": device}) };
            let r = call("shutdown", p)?;
            // A forced shutdown says how many of the device's processes it had to stop (#2381).
            if let Some(swept) = r.get("swept").and_then(Value::as_u64).filter(|&n| n > 0) {
                let killed = r.get("killed").and_then(Value::as_u64).unwrap_or(0);
                writeln!(out, "stopped {swept} leftover processes of the device's tree ({killed} with SIGKILL)")?;
            }
        }
        Cmd::Erase { device } => drop(call("erase", json!({"device": device}))?),
        Cmd::Reset { device, action, keep, no_keep_driver } => {
            let keep_driver = no_keep_driver.then_some(false);
            let r = call("reset", json!({"device": device, "action": action, "keep": keep, "keep_driver": keep_driver}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        // To stdout: the image comes back raw (a binary reply from a server), never as base64.
        Cmd::Screenshot { device, path, display, scale, max_size, format, quality, simulate, severity, backend } => {
            let format = format.or_else(|| jpeg_path(&path).then(|| "jpeg".to_owned()));
            let ask = ShotAsk {
                scale,
                max_size,
                jpeg: format.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("jpeg") || f.eq_ignore_ascii_case("jpg")),
            };
            let mut params = json!({"device": device, "display": display});
            for (key, value) in [
                ("scale", json!(scale)),
                ("max_size", json!(max_size)),
                ("format", json!(format)),
                ("quality", json!(quality)),
                ("simulate", json!(simulate)),
                ("severity", json!(severity)),
                ("backend", json!(backend)),
            ] {
                if !value.is_null() {
                    params[key] = value;
                }
            }
            if path == "-" {
                let (reply, image) = transport.call_binary("screenshot", params)?;
                check_shot_reply(&ask, &reply)?;
                out.write_all(&image.context("the screenshot came back without its image")?)?;
                out.flush()?;
            } else {
                // To a file: the process that runs the method writes it, so its bytes never cross
                // the socket.
                params["path"] = json!(absolute(&path));
                let reply = call("screenshot", params)?;
                check_shot_reply(&ask, &reply)?;
                // Viewers and agents go by the extension: say when the bytes disagree with it (#801).
                let written = if ask.jpeg { Format::Jpeg } else { Format::Png };
                let raw = format.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("raw"));
                let note = if raw {
                    Some(format!("writing raw RGBA rows to {path} (`pixel_format` rgba8, `stride` width * 4), not an image file"))
                } else {
                    sim_core::screenshot::extension_note(std::path::Path::new(&path), written)
                };
                if let Some(note) = note {
                    writeln!(err, "simee: {note}")?;
                }
            }
        }
        Cmd::SafeArea { device, json } => {
            let r = call("safe_area", json!({"device": device}))?;
            if json {
                writeln!(out, "{r}")?;
            } else {
                for line in safe_area_lines(&r) {
                    writeln!(out, "{line}")?;
                }
            }
        }
        Cmd::Thumbnail { device, path, refresh, max_size } => {
            let mut params = json!({"device": device, "refresh": refresh, "path": absolute(&path)});
            if let Some(max) = max_size {
                params["max_size"] = json!(max);
            }
            let r = call("thumbnail", params)?;
            if let Some(e) = r["refresh_error"].as_str() {
                writeln!(err, "simee: not refreshed: {e}")?;
            }
            if r["captured_ms"].is_null() {
                anyhow::bail!("{}", no_thumbnail(&r));
            }
            writeln!(out, "{}x{}, {}", r["width"], r["height"], r["label"].as_str().unwrap_or_default())?;
        }
        Cmd::Tap { device, x, y, hold, display } => {
            call("tap", json!({"device": device, "x": x, "y": y, "hold_ms": hold, "display": display}))?;
            input = true;
        }
        Cmd::Swipe { device, x1, y1, x2, y2, duration, settle, display, edge } => {
            let params = json!({"device": device, "x1": x1, "y1": y1, "x2": x2, "y2": y2, "duration_ms": duration, "settle": settle,
                "display": display, "edge": edge});
            call("swipe", params)?;
            input = true;
        }
        Cmd::Scroll { device, x, y, dy, dx, display } => {
            let r = call("scroll", scroll_params(&device, x, y, dx, dy, &display))?;
            match r["via"].as_str() {
                Some("wheel") => writeln!(out, "scrolled as a trackpad")?,
                _ => writeln!(out, "{} strokes", r["strokes"])?,
            }
            input = true;
        }
        Cmd::Pinch { device, scale, direction, rotation, at, distance_start, distance_end, duration_ms, display } => {
            let gesture = PinchArgs { scale, direction, rotation, at, distance_start, distance_end, duration_ms, display };
            writeln!(out, "{}", pinch_line(&call("pinch", pinch_params(&device, gesture))?))?;
            input = true;
        }
        Cmd::MultiTouch { device, action, fingers, at, direction, distance, spacing, duration_ms, display } => {
            let gesture = MultiTouchArgs { action, fingers, at, direction, distance, spacing, duration_ms, display };
            let r = call("multi_touch", multi_touch_params(&device, gesture)?)?;
            writeln!(out, "{} fingers, {} px apart", r["fingers"], number(&r["finger_spacing"]))?;
            if let Some(w) = r["warning"].as_str() {
                writeln!(err, "simee: {w}")?;
            }
            input = true;
        }
        Cmd::DragPath { device, points, segment_ms, hold_ms, release_hold_ms, display } => {
            call("drag_path", drag_path_params(&device, &points, segment_ms, hold_ms, release_hold_ms, &display)?)?;
            input = true;
        }
        Cmd::DragAndDrop { device, from_x, from_y, to_x, to_y, hold_ms, duration_ms, release_hold_ms, display, icon_drags } => {
            let mut params = json!({
                "device": device, "from": {"x": from_x, "y": from_y}, "to": {"x": to_x, "y": to_y}, "display": display,
            });
            put(
                &mut params,
                [
                    ("hold_ms", json!(hold_ms)),
                    ("duration_ms", json!(duration_ms)),
                    ("release_hold_ms", json!(release_hold_ms)),
                    ("icon_drags", json!(icon_drags)),
                ],
            );
            let r = call("drag_and_drop", params)?;
            writeln!(
                out,
                "{} px: held {} ms, dragged {} ms, paused {} ms",
                number(&r["distance"]),
                r["hold_ms"],
                r["duration_ms"],
                r["release_hold_ms"]
            )?;
            input = true;
        }
        Cmd::Button { device, button, hold } => {
            call("button", json!({"device": device, "button": button, "hold_ms": hold}))?;
            input = true;
        }
        Cmd::Type { device, text } => {
            call("type", json!({"device": device, "text": text}))?;
            input = true;
        }
        Cmd::Key { device, key, keycode, modifiers, long_press, hold, backend } => {
            let answer = call("key", key_params(&device, &key, keycode, &modifiers, long_press, hold, backend.as_deref()))?;
            if !answer.is_null() {
                writeln!(out, "{}", serde_json::to_string_pretty(&answer)?)?;
            }
            input = true;
        }
        Cmd::OpenUrl { device, url, route, bundle_id } => {
            let mut p = json!({"device": device, "url": url});
            for (k, v) in [("route", route), ("bundle_id", bundle_id)] {
                if let Some(v) = v {
                    p[k] = json!(v);
                }
            }
            let got = call("open_url", p)?;
            if !got.is_null() {
                writeln!(out, "{}", serde_json::to_string_pretty(&got)?)?;
            }
        }
        Cmd::Intent { device, kind, action, data, mime, categories, component, bundle_id, extras, flags, user, wait, backend } => {
            let fields = [
                ("action", action.as_deref()),
                ("data", data.as_deref()),
                ("type", mime.as_deref()),
                ("component", component.as_deref()),
                ("bundle_id", bundle_id.as_deref()),
                ("user", user.as_deref()),
                ("backend", backend.as_deref()),
            ];
            let p = intent_params(&device, &kind, &fields, &categories, extras.as_deref(), &flags, wait).map_err(anyhow::Error::msg)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&call("intent", p)?)?)?;
        }
        Cmd::AppLinks { device, bundle_id, action, domains, state, user, backend } => {
            let mut p = json!({"device": device, "bundle_id": bundle_id, "action": action});
            if !domains.is_empty() {
                p["domains"] = json!(domains);
            }
            for (k, v) in [("state", state), ("backend", backend)] {
                if let Some(v) = v {
                    p[k] = json!(v);
                }
            }
            if let Some(u) = user {
                p["user"] = json!(u);
            }
            writeln!(out, "{}", serde_json::to_string_pretty(&call("app_links", p)?)?)?;
        }
        Cmd::Install { device, path, if_changed: false, reset_data: false } => {
            drop(call("install", json!({"device": device, "path": absolute(&path)}))?)
        }
        Cmd::Install { device, path, if_changed, reset_data } => {
            let p = json!({"device": device, "path": absolute(&path), "if_changed": if_changed, "reset_data": reset_data});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("install", p)?)?)?
        }
        Cmd::Uninstall { device, bundle_id } => drop(call("uninstall", json!({"device": device, "bundle_id": bundle_id}))?),
        Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging, activity, wait_foreground, extras, flags, user, backend } => {
            let mut params = launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging);
            let android = LaunchAndroid {
                activity: activity.as_deref(),
                wait_foreground,
                extras: extras.as_deref(),
                flags: &flags,
                user: user.as_deref(),
                backend: backend.as_deref(),
            };
            let more = launch_intent_params(&android).map_err(anyhow::Error::msg)?;
            for (k, v) in more {
                params[k] = v;
            }
            writeln!(out, "{}", call("launch", params)?["pid"])?
        }
        Cmd::Terminate { device, bundle_id } => drop(call("terminate", json!({"device": device, "bundle_id": bundle_id}))?),
        Cmd::StartupTime { device, bundle_id, kind, runs } => {
            let r = call("startup_time", json!({"device": device, "bundle_id": bundle_id, "kind": kind, "runs": runs}))?;
            writeln!(
                out,
                "{} start of {bundle_id}: median {} ms, p90 {} ms over {} runs",
                r["kind"].as_str().unwrap_or(&kind),
                tenths(&r["median_ms"]),
                tenths(&r["p90_ms"]),
                r["runs"]
            )?
        }
        Cmd::AppInfo { device, bundle_id, backend } => {
            let mut params = json!({"device": device, "bundle_id": bundle_id});
            if let Some(b) = backend {
                params["backend"] = json!(b);
            }
            writeln!(out, "{}", serde_json::to_string_pretty(&call("app_info", params)?)?)?
        }
        Cmd::PlanRun { device, plan, params, no_screenshots, run } => {
            let mut values = serde_json::Map::new();
            for kv in &params {
                let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("--param is NAME=VALUE, not `{kv}`"))?;
                values.insert(k.to_owned(), json!(v));
            }
            let plan = if plan == "-" {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
                // A plan with no newline would read as a path.
                if text.contains('\n') { text } else { format!("{text}\n") }
            } else {
                std::fs::canonicalize(&plan).map_err(|e| anyhow::anyhow!("{plan}: {e}"))?.to_string_lossy().into_owned()
            };
            let mut p = json!({"device": device, "plan": plan, "params": values});
            if no_screenshots {
                p["screenshots"] = json!("never");
            }
            if let Some(run) = run {
                p["run"] = json!(run);
            }
            let r = call("plan_run", p)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            if r["status"] != json!("passed") {
                anyhow::bail!("the plan {}", text(&r["status"]));
            }
        }
        Cmd::PlanStatus { run } => writeln!(out, "{}", serde_json::to_string_pretty(&call("plan_status", json!({"run": run}))?)?)?,
        Cmd::Pools { name } => writeln!(out, "{}", serde_json::to_string_pretty(&call("pools", json!({"name": name}))?)?)?,
        Cmd::PoolRun { name } => writeln!(out, "{}", serde_json::to_string_pretty(&call("pool_run", json!({"name": name}))?)?)?,
        Cmd::PlanCancel { run } => writeln!(out, "{}", serde_json::to_string_pretty(&call("plan_cancel", json!({"run": run}))?)?)?,
        Cmd::SdkCapabilities { device, bundle_id, process, backend } => {
            let params = json!({"device": device, "bundle_id": bundle_id, "process": process, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("sdk_capabilities", params)?)?)?
        }
        Cmd::SdkRequest { device, bundle_id, kind, payload, timeout_ms, process, backend } => {
            let payload: Option<serde_json::Value> =
                payload.as_deref().map(serde_json::from_str).transpose().map_err(|e| anyhow::anyhow!("--payload is JSON: {e}"))?;
            let params = json!({"device": device, "bundle_id": bundle_id, "kind": kind, "payload": payload, "timeout_ms": timeout_ms,
                "process": process, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("sdk_request", params)?)?)?
        }
        Cmd::SdkEvents { device, bundle_id, cursor, kinds, wait_ms, backend } => {
            let params = json!({"device": device, "bundle_id": bundle_id, "cursor": cursor, "kinds": (!kinds.is_empty()).then_some(kinds),
                "wait_ms": wait_ms, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("sdk_events", params)?)?)?
        }
        Cmd::AppState { device, bundle_id, backend } => {
            let r = call("app_state", json!({"device": device, "bundle_id": bundle_id, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?
        }
        Cmd::WaitForAppState { device, bundle_id, state, timeout_ms, backend } => {
            let r = call(
                "wait_for_app_state",
                json!({"device": device, "bundle_id": bundle_id, "state": state, "timeout_ms": timeout_ms, "backend": backend}),
            )?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            if r["matched"] != json!(true) {
                anyhow::bail!("{bundle_id} wasn't {state} within the timeout (it is {})", text(&r["state"]));
            }
        }
        Cmd::BackgroundApp { device, bundle_id, kill, backend } => {
            let r = call("background_app", json!({"device": device, "bundle_id": bundle_id, "kill": kill, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?
        }
        Cmd::CrashApp { device, bundle_id, signal, timeout_ms, backend } => {
            let r = call(
                "crash_app",
                json!({"device": device, "bundle_id": bundle_id, "signal": signal, "timeout_ms": timeout_ms, "backend": backend}),
            )?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?
        }
        Cmd::Apps { device, all } => {
            let params = if all { json!({"device": device, "all": true}) } else { json!({"device": device}) };
            lines(out, &call("apps", params)?)?
        }
        Cmd::Finish { device, finish, body, bodies, platform, form_factor, json } => {
            let r = call("device_finish", finish_params(device, finish, body, bodies, platform, form_factor))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            if let Some(rows) = r["bodies"].as_array() {
                for b in rows {
                    writeln!(out, "{}\t{}\t{}\t{}", text(&b["id"]), text(&b["platform"]), text(&b["form_factor"]), text(&b["name"]))?;
                }
                return Ok(());
            }
            if r.get("device").is_some() {
                writeln!(out, "{}: {}", text(&r["device"]), text(&r["finish"]))?;
            } else {
                writeln!(out, "{} ({})", text(&r["body"]), text(&r["name"]))?;
            }
            for sw in items(&r["swatches"]) {
                writeln!(out, "  {} ({}) {}", text(&sw["id"]), text(&sw["label"]), text(&sw["frame"]))?;
            }
        }
        Cmd::Scene { action, device, path, width, height, hinge, transparent, no_frame, x, y } => {
            let mut params = json!({"device": device});
            for (key, value) in [("width", json!(width)), ("height", json!(height)), ("hinge", json!(hinge))] {
                if !value.is_null() {
                    params[key] = value;
                }
            }
            match action {
                SceneAction::Describe => writeln!(out, "{}", serde_json::to_string_pretty(&call("scene_describe", params)?)?)?,
                SceneAction::Render => {
                    let path = path.context("`simee scene render` needs a path to write the PNG to")?;
                    params["path"] = json!(absolute(&path));
                    params["transparent"] = json!(transparent);
                    params["frame"] = json!(!no_frame);
                    let r = call("scene_render", params)?;
                    if let Some(why) = r["frame_error"].as_str() {
                        writeln!(err, "simee: drew the screen as dark glass: {why}")?;
                    }
                    writeln!(out, "{}", text(&r["path"]))?;
                }
                SceneAction::Locate | SceneAction::Tap => {
                    let (Some(x), Some(y)) = (x, y) else { anyhow::bail!("`simee scene locate` and `tap` need --x and --y") };
                    (params["x"], params["y"]) = (json!(x), json!(y));
                    let method = if action == SceneAction::Tap { "scene_tap" } else { "scene_locate" };
                    let r = call(method, params)?;
                    match r["on_screen"].as_bool() {
                        Some(true) => writeln!(out, "{} {}", r["x"], r["y"])?,
                        _ => writeln!(out, "not on the screen")?,
                    }
                }
            }
        }
        Cmd::Appearance { device, mode } => drop(call("appearance", json!({"device": device, "mode": mode}))?),
        Cmd::Location { device, latitude, longitude } => {
            drop(call("location", json!({"device": device, "latitude": latitude, "longitude": longitude}))?)
        }
        Cmd::Connectivity { device, wifi, data, bluetooth, nfc, airplane, location, backend } => {
            let params = connectivity_params(&device, [wifi, data, bluetooth, nfc, airplane, location], backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("connectivity", params)?)?)?;
        }
        Cmd::Jobs { device, bundle_id, run, force, backend } => {
            let params = work_params(&device, bundle_id.as_deref(), run, force, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("jobs", params)?)?)?;
        }
        Cmd::Alarms { device, bundle_id, backend } => {
            let params = work_params(&device, bundle_id.as_deref(), None, false, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("alarms", params)?)?)?;
        }
        Cmd::DisplayProfile { device, cutout, nav_mode, oem, force_dark, backend } => {
            let params =
                display_profile_params(&device, [("cutout", cutout), ("nav_mode", nav_mode), ("oem", oem)], force_dark, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("display_profile", params)?)?)?;
        }
        Cmd::Biometric { device, action, finger_id, pin, timeout_s, face } => {
            let mut params = json!({"device": device, "action": action});
            for (k, v) in [("finger_id", finger_id.map(u64::from)), ("timeout_s", timeout_s)] {
                if let Some(v) = v {
                    params[k] = json!(v);
                }
            }
            if let Some(pin) = pin {
                params["pin"] = json!(if pin == "-" { pin_from(&mut std::io::stdin().lock())? } else { pin });
            }
            if face {
                params["face"] = json!(true);
            }
            let r = call("biometric", params)?;
            if !r.is_null() {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            }
        }
        Cmd::ScreenLock { device, pin, password, none, old, backend } => {
            let params = screen_lock_params(&device, [("pin", pin), ("password", password), ("old", old)], none, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("screen_lock", params)?)?)?;
        }
        Cmd::PushFile { device, host_path, device_path, backend } => {
            let params = transfer_params(&device, "device_path", &device_path, &host_path, false, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("push_file", params)?)?)?;
        }
        Cmd::PullFile { device, source, host_path, apks, backend } => {
            let params =
                transfer_params(&device, if apks { "bundle_id" } else { "device_path" }, &source, &host_path, apks, backend.as_deref());
            writeln!(out, "{}", serde_json::to_string_pretty(&call("pull_file", params)?)?)?;
        }
        Cmd::Privacy { device, action, service, bundle_id, backend } => {
            let mut params = json!({"device": device, "action": action, "service": service, "bundle_id": bundle_id});
            if let Some(backend) = backend {
                params["backend"] = json!(backend);
            }
            let r = call("privacy", params)?;
            if action == "read" {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            }
        }
        Cmd::Settings { device, action, namespace, key, value, user, backend, json } => {
            let params = json!({"device": device, "action": action, "namespace": namespace, "key": key, "value": value, "user": user, "backend": backend});
            let r = call("settings", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if action == "list" {
                for (k, v) in r["settings"].as_object().into_iter().flatten() {
                    writeln!(out, "{k}={}", v.as_str().unwrap_or("null"))?;
                }
            } else if action == "get" {
                writeln!(out, "{}", r["value"].as_str().unwrap_or("null"))?;
            }
        }
        Cmd::Widgets { device, action, package, provider, name, id, backend } => {
            let r = call(
                "widgets",
                json!({"device": device, "action": action, "package": package, "provider": provider, "name": name, "id": id, "backend": backend}),
            )?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::Users { device, table, backend } => {
            let r = call("users", json!({"device": device, "backend": backend}))?;
            if table {
                for u in r["users"].as_array().into_iter().flatten() {
                    let star = if u["current"] == true { "*" } else { " " };
                    let running = if u["running"] == true { "running" } else { "stopped" };
                    writeln!(
                        out,
                        "{star}{} {} {running} {}",
                        u["id"],
                        u["kind"].as_str().unwrap_or("-"),
                        u["name"].as_str().unwrap_or("")
                    )?;
                }
            } else {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            }
        }
        Cmd::Getprop { device, keys, value, backend } => {
            if value && keys.len() != 1 {
                anyhow::bail!("--value takes exactly one property name");
            }
            let keys = (!keys.is_empty()).then_some(keys);
            let r = call("getprop", json!({"device": device, "keys": keys, "backend": backend}))?;
            match (value, &keys) {
                (true, Some(keys)) => writeln!(out, "{}", r["properties"][&keys[0]].as_str().unwrap_or(""))?,
                _ => writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?,
            }
        }
        Cmd::Tasks { device, table, backend } => {
            let r = call("tasks", json!({"device": device, "backend": backend}))?;
            if table {
                for t in r["tasks"].as_array().into_iter().flatten() {
                    let b = &t["bounds"];
                    let bounds =
                        if b.is_null() { "-".to_owned() } else { format!("{},{},{},{}", b["left"], b["top"], b["right"], b["bottom"]) };
                    let id = t["id"].as_u64().unwrap_or(0);
                    let star = if t["resumed"] == true { "*" } else { " " };
                    writeln!(
                        out,
                        "{star}{id} {} {bounds} {}",
                        t["mode"].as_str().unwrap_or("-"),
                        t["top_activity"].as_str().or_else(|| t["package"].as_str()).unwrap_or("-")
                    )?;
                }
            } else {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            }
        }
        Cmd::WindowMode { device, mode, task, bundle_id, bounds, side, backend } => {
            let bounds = match bounds.as_deref() {
                None => None,
                Some(&[left, top, right, bottom]) => Some(json!({"left": left, "top": top, "right": right, "bottom": bottom})),
                Some(_) => anyhow::bail!("--bounds takes left,top,right,bottom"),
            };
            let params = json!({"device": device, "mode": mode, "task": task, "bundle_id": bundle_id, "bounds": bounds, "side": side, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("window_mode", params)?)?)?
        }
        Cmd::Wear { device, ambient, surface, id, watch_face, slot, kind, backend } => {
            let params = json!({"device": device, "ambient": ambient, "surface": surface, "id": id, "watch_face": watch_face, "slot": slot, "type": kind, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("wear", params)?)?)?
        }
        Cmd::System { device, dnd, animation_scale, brightness, screen_timeout_ms, backend, json } => {
            let params = json!({"device": device, "dnd": dnd, "animation_scale": animation_scale, "brightness": brightness, "screen_timeout_ms": screen_timeout_ms, "backend": backend});
            let r = call("system", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                let show = |v: &serde_json::Value| {
                    v.as_str().map_or_else(|| if v.is_null() { "unset".to_owned() } else { v.to_string() }, str::to_owned)
                };
                for (label, key) in [
                    ("dnd", "dnd"),
                    ("animation scale", "animation_scale"),
                    ("brightness", "brightness"),
                    ("screen timeout ms", "screen_timeout_ms"),
                ] {
                    writeln!(out, "{label}: {}", show(&r[key]))?;
                }
            }
        }
        Cmd::Ime { device, action, id, user, backend, json } => {
            let r = call("ime", json!({"device": device, "action": action, "id": id, "user": user, "backend": backend}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                let current = r["current"].as_str().unwrap_or("none");
                let enabled = |m: &str| r["enabled"].as_array().is_some_and(|e| e.iter().any(|v| v == m));
                if let Some(all) = r["installed"].as_array() {
                    for m in all.iter().filter_map(|m| m.as_str()) {
                        let mark = if m == current {
                            "*"
                        } else if enabled(m) {
                            "+"
                        } else {
                            " "
                        };
                        writeln!(out, "{mark} {m}")?;
                    }
                } else {
                    writeln!(out, "{current}")?;
                }
                if let Some(prev) = r.get("previous") {
                    writeln!(out, "previous: {}", prev.as_str().unwrap_or("none"))?;
                }
            }
        }
        Cmd::Content { device, action, uri, projection, selection, sort, values, method, arg, extras, user, backend, json } => {
            let object = |name: &str, text: Option<String>| -> Result<serde_json::Value> {
                text.map_or(Ok(serde_json::Value::Null), |t| {
                    serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("--{name} is not JSON: {e}"))
                })
            };
            let params = json!({
                "device": device, "action": action, "uri": uri, "where": selection, "sort": sort, "method": method, "arg": arg,
                "projection": (!projection.is_empty()).then_some(projection), "values": object("values", values)?,
                "extras": object("extras", extras)?, "user": user, "backend": backend,
            });
            let r = call("content", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if let Some(rows) = r["rows"].as_array() {
                for row in rows {
                    let cells: Vec<String> =
                        row.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("NULL"))).collect();
                    writeln!(out, "{}", cells.join(", "))?;
                }
            } else {
                writeln!(out, "{}", r["result"].as_str().or(r["output"].as_str()).unwrap_or("ok"))?;
            }
        }
        Cmd::Clock { device, time_s, offset_s, backend, json } => {
            let r = call("clock", json!({"device": device, "time_s": time_s, "offset_s": offset_s, "backend": backend}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                writeln!(
                    out,
                    "{} {} ({})",
                    r["epoch_s"],
                    r["utc_offset"].as_str().unwrap_or("?"),
                    r["time_zone"].as_str().unwrap_or("zone unknown")
                )?;
            }
        }
        Cmd::AppCompat { device, action, bundle_id, change, backend } => {
            let mut p = json!({"device": device, "action": action});
            for (key, value) in [("bundle_id", bundle_id), ("change", change), ("backend", backend)] {
                if let Some(value) = value {
                    p[key] = json!(value);
                }
            }
            let r = call("app_compat", p)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::AppOps { device, bundle_id, op, mode, backend } => {
            let r = call("app_ops", json!({"device": device, "bundle_id": bundle_id, "op": op, "mode": mode, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::NotificationPolicy { device, bundle_id, enabled, dnd_access, listener, listener_access, backend } => {
            let p = json!({"device": device, "bundle_id": bundle_id, "enabled": enabled, "dnd_access": dnd_access,
                "listener": listener, "listener_access": listener_access, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("notification_policy", p)?)?)?;
        }
        Cmd::Notifications { device, bundle_id, backend } => {
            let r = call("notifications", json!({"device": device, "bundle_id": bundle_id, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::NotificationPost { device, text, title, tag, backend } => {
            let r = call("notification_post", json!({"device": device, "text": text, "title": title, "tag": tag, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::MemoryWarning { device } => drop(call("memory_warning", json!({"device": device}))?),
        Cmd::RepairInput { device } => {
            let r = call("repair_input", json!({"device": device}))?;
            let path = |v: &Value| v["path"].as_str().unwrap_or("unknown").to_owned();
            let ms = r["elapsed_ms"].as_u64().unwrap_or(0);
            writeln!(out, "input path: {} before, {} after ({ms} ms)", path(&r["before"]), path(&r["after"]))?;
        }
        Cmd::Rotate { device, orientation, lock, user_rotation, via } => {
            let mut params = rotate_params(&device, orientation.as_deref(), lock, user_rotation);
            if let Some(via) = via {
                params["via"] = json!(via);
            }
            let r = call("rotate", params)?;
            if r["locked"].is_boolean() || r["user_rotation"].is_u64() {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            }
            if let Some(o) = r["orientation"].as_str() {
                writeln!(out, "{o}")?;
            }
            // An iPhone Duo: the path that turned it, what its screen shows after, and why the
            // relay was passed over.
            if let Some(via) = r["via"].as_str() {
                let shown = r["shown"].as_str().unwrap_or("unknown");
                writeln!(out, "via {via} in {}s, shows {shown}", r["seconds"])?;
                if let Some(why) = r["fallback_reason"].as_str() {
                    writeln!(out, "not the relay: {why}")?;
                }
            }
            // Android: why the guest didn't follow the turn, else where it turned to.
            if let Some(note) = r["note"].as_str() {
                writeln!(out, "{note}")?;
            } else if let Some(degrees) = r["rotation"].as_u64() {
                writeln!(out, "rotation: {degrees}")?;
            }
        }
        Cmd::Fold { device, posture, angle, continuous, motion, duration, profile, band, orientation } => {
            let posture = posture.unwrap_or_default();
            let mut params = match (angle, posture.as_str(), posture.parse::<f64>()) {
                (Some(angle), ..) => json!({"device": device, "angle": angle}),
                // The console's `fold` and `unfold`: to the folded screen, or flat.
                (None, "fold" | "unfold", _) => json!({"device": device, "folded": posture == "fold"}),
                (None, _, Ok(angle)) => json!({"device": device, "angle": angle}),
                (None, _, Err(_)) => json!({"device": device, "posture": posture}),
            };
            if continuous {
                params["continuous"] = true.into();
            }
            // How an iPhone Duo's hinge moves; only the options given are sent.
            let how = [("motion", motion.map(Value::from)), ("duration", duration.map(Value::from)), ("profile", profile.map(Value::from))];
            let more = [("band", band.map(Value::from)), ("orientation", orientation.map(Value::from))];
            for (name, value) in how.into_iter().chain(more) {
                if let Some(v) = value {
                    params[name] = v;
                }
            }
            writeln!(out, "{}", fold_line(&call("fold", params)?))?;
        }
        Cmd::Xr { device, command } => lines(out, &call("xr", xr_params(&device, &command)?)?)?,
        Cmd::Vision(VisionArgs { device, command }) => {
            let head = call("vision", vision_params(&device, &command)?)?;
            writeln!(out, "{}", vision_line(&head))?;
            input = true;
        }
        Cmd::Touchpad { device, x, y, phase, to, duration_ms } => {
            let params = match to.as_deref() {
                Some([tx, ty]) => json!({"device": device, "x": x, "y": y, "to_x": tx, "to_y": ty, "duration_ms": duration_ms}),
                _ => json!({"device": device, "x": x, "y": y, "phase": phase.as_deref().unwrap_or("tap")}),
            };
            call("touchpad", params)?;
        }
        Cmd::Stylus { device, x, y, phase, to, pressure, button, eraser, duration_ms } => {
            let mut params = json!({"device": device, "x": x, "y": y, "pressure": pressure, "button": button, "eraser": eraser});
            match to.as_deref() {
                Some([tx, ty]) => {
                    params["to_x"] = json!(tx);
                    params["to_y"] = json!(ty);
                    params["duration_ms"] = json!(duration_ms);
                }
                _ => params["phase"] = json!(phase.as_deref().unwrap_or("tap")),
            }
            call("stylus", params)?;
            input = true;
        }
        Cmd::Rotary { device, ticks, delta } => {
            call("rotary", json!({"device": device, "ticks": ticks, "delta": delta}))?;
            input = true;
        }
        c @ (Cmd::Link(_) | Cmd::Unlink(_) | Cmd::Links(_) | Cmd::LinkStatus(_)) => links_cmd(c, &mut call, out, err)?,
        Cmd::WatchGesture { device, gesture } => {
            call("watch_gesture", json!({"device": device, "gesture": gesture}))?;
            input = true;
        }
        Cmd::RemoteSwipe { device, direction } => {
            call("remote_swipe", json!({"device": device, "direction": direction}))?;
            input = true;
        }
        Cmd::Pointer { device, x, y, action, button, hold, to } => {
            let mut params = json!({"device": device, "x": x, "y": y, "action": action, "button": button, "hold_ms": hold});
            if let Some([tx, ty]) = to.as_deref() {
                params["to_x"] = json!(tx);
                params["to_y"] = json!(ty);
            }
            call("pointer", params)?;
            input = true;
        }
        Cmd::Carplay { device, state } => {
            let on = match state.as_str() {
                "on" => true,
                "off" => false,
                other => anyhow::bail!("`{other}`: say on or off"),
            };
            let r = call("carplay", json!({"device": device, "on": on}))?;
            if on {
                writeln!(out, "CarPlay display {}x{}", number(&r["width"]), number(&r["height"]))?;
            }
        }
        Cmd::Vehicle { device, property, value, area, json } => {
            let r = call("vehicle", json!({"device": device, "property": property, "value": value, "area_id": area}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if !r.is_null() {
                let readings = if r.is_array() { items(&r).to_vec() } else { vec![r] };
                for v in readings {
                    writeln!(out, "{} area {}: {}", text(&v["property"]), v["area_id"], text(&v["value"]))?;
                }
            }
        }
        Cmd::Camera { command } => camera(command, &mut call, out, err)?,
        Cmd::Certs { command } => certs(command, &mut call, out, err)?,
        Cmd::Golden { command } => golden(command, &mut call, out, err)?,
        Cmd::A11y { command } => a11y_cli::run(command, &mut call, out)?,
        Cmd::Perf { command } => perf_cli::run(command, &mut call, out)?,
        Cmd::Tooling { command } => tooling_cli::run(command, &mut call, out, &mut ask_a_person)?,
        Cmd::Storage(a) => {
            use std::io::IsTerminal;
            // Progress only for a person watching: never with --json, never into a pipe or file.
            let watched = !a.json && std::io::stdout().is_terminal() && std::io::stderr().is_terminal();
            let status = watched.then(|| std::rc::Rc::new(std::cell::RefCell::new(std::io::stderr())) as storage_cli::Status);
            storage_cli::storage(a, &mut call, out, status)?
        }
        Cmd::Reclaim(a) => storage_cli::reclaim(a, &mut call, out, &mut std::io::stderr(), &mut ask_a_person)?,
        Cmd::StorageMark(a) => storage_cli::mark(a, &mut call, out)?,
        Cmd::Prefs(a) => prefs_cli::run(a, &mut call, out, err)?,
        Cmd::Observe(a) => observe_cli::observe(a, &mut call, out)?,
        Cmd::Watch(a) => observe_cli::watch(a, &mut call, out, err)?,
        Cmd::MemoryWatch(a) => memory_cli::watch(a, &mut call, out)?,
        Cmd::ObserveStop(a) => observe_cli::stop_reader(a, &mut call, out)?,
        Cmd::Act(a) => observe_cli::act(a, &mut call, out)?,
        Cmd::GlobalAction(a) => observe_cli::global_action(a, &mut call, out)?,
        Cmd::HitTest(a) => observe_cli::hit_test(a, &mut call, out)?,
        Cmd::WakeAndUnlock { device, pin, timeout, backend } => {
            let pin = match pin {
                Some(p) if p == "-" => Some(pin_from(&mut std::io::stdin().lock())?),
                pin => pin,
            };
            let params = wake_and_unlock_params(&device, pin, timeout, backend);
            writeln!(out, "{}", serde_json::to_string_pretty(&call("wake_and_unlock", params)?)?)?;
        }
        Cmd::Keyboard(a) => observe_cli::keyboard(a, &mut call, out)?,
        Cmd::ImeAction(a) => observe_cli::ime_action(a, &mut call, out)?,
        Cmd::SystemAlert(a) => observe_cli::system_alert(a, &mut call, out)?,
        Cmd::PrototypeLaunch { device, bundle_id, env, backend, args } => {
            let r = call("prototype_launch", prototype_launch_params(&device, &bundle_id, &env, backend.as_deref(), &args))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::Ctrlproxy { device, action, xctestrun, apk, version, port, timeout_ms, bundle_id, backend } => {
            let params = json!({"device": device, "action": action, "xctestrun": xctestrun, "apk": apk, "version": version, "port": port,
                "timeout_ms": timeout_ms, "bundle_id": bundle_id, "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("ctrlproxy", params)?)?)?;
        }
        Cmd::Prototype { device, action, spec, id, patch, base_revision, all, timeout_ms, name, kind, after_sequence, backend } => {
            let ops = patch.as_deref().map(prototype_ops).transpose()?;
            let params = json!({"device": device, "action": action, "spec": spec, "id": id, "patch": ops, "base_revision": base_revision,
                "all": all.then_some(true), "timeout_ms": timeout_ms, "name": name, "kind": kind, "after_sequence": after_sequence,
                "backend": backend});
            writeln!(out, "{}", serde_json::to_string_pretty(&call("prototype", params)?)?)?;
        }
        Cmd::Siri { device, phrase, backend } => {
            let r = call("siri", json!({"device": device, "phrase": phrase, "backend": backend}))?;
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        }
        Cmd::Foreground { device, backend, json } => {
            let r = call("foreground", json!({"device": device, "backend": backend}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                write_foreground(&r, out)?;
            }
        }
        Cmd::Stream { command } => {
            let mut api = ServerOnly(transport);
            let mut stop = stream_cli::enter_to_stop();
            stream_cli::run(command, &mut api, &mut stop, out)?;
        }
        Cmd::Record { command } => record(transport, command, out)?,
        Cmd::Recordings(args) => record_cli::list(&mut RecordApi(transport), args, out)?,
        Cmd::Recording { command } => record_cli::recording(command, &mut RecordApi(transport), out)?,
        Cmd::Console { device, command } => lines(out, &call("console", json!({"device": device, "command": command.join(" ")}))?)?,
        Cmd::Serve { .. } | Cmd::TranscodeWorker | Cmd::Call { .. } | Cmd::Mcp { .. } | Cmd::McpAudit(_) | Cmd::Ui(_) => {
            anyhow::bail!("`serve`, `call`, `mcp`, `mcp-audit` and `ui` don't run through a transport")
        }
        Cmd::Exec { device, env, root, program, args } => {
            let env: serde_json::Map<String, Value> =
                env.iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), Value::from(v))).collect();
            let mut params = json!({"device": device, "program": program, "args": args, "env": env});
            if root {
                params["root"] = json!(true);
            }
            let result = call("exec", params)?;
            write!(out, "{}", text(&result["stdout"]))?;
            write!(err, "{}", text(&result["stderr"]))?;
        }
    }
    if input {
        transport.flush();
    }
    Ok(())
}

/// `simee certs ...`: the certificate methods, printed one line per CA (or as JSON).
/// `simee golden ensure|list`.
fn golden(command: GoldenCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    match command {
        GoldenCmd::Ensure { device_type, runtime, name, rebuild, profile, settle_timeout, json } => {
            let mut params = json!({"device_type": device_type, "runtime": runtime, "rebuild": rebuild});
            if let Some(n) = name {
                params["name"] = json!(n);
            }
            if let Some(p) = profile {
                params["profile"] = json!(p);
            }
            if let Some(t) = settle_timeout {
                params["settle_timeout_s"] = json!(t);
            }
            let r = call("golden_ensure", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            let g = &r["golden"];
            if r["built"] == json!(true) {
                writeln!(
                    err,
                    "simee: built {} ({}, runtime build {}) in {} s",
                    text(&g["name"]),
                    text(&g["udid"]),
                    text(&g["runtime_build"]),
                    r["build_s"]
                )?;
            }
            if let Some(why) = r["replaced"]["why"].as_str() {
                writeln!(err, "simee: replaced {}: {why}", text(&r["replaced"]["udid"]))?;
            }
            writeln!(out, "{}", text(&g["udid"]))?;
        }
        GoldenCmd::List { json } => {
            let r = call("golden_list", json!({}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            for g in r.as_array().into_iter().flatten() {
                let state = if g["valid"] == json!(true) { "valid".to_owned() } else { format!("stale ({})", text(&g["stale_reason"])) };
                writeln!(out, "{} {} {} {}", text(&g["udid"]), text(&g["runtime_build"]), state, text(&g["name"]))?;
            }
        }
    }
    Ok(())
}

fn certs(command: CertsCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let print_json = |out: &mut dyn Write, v: &Value| -> Result<()> { Ok(writeln!(out, "{}", serde_json::to_string_pretty(v)?)?) };
    match command {
        CertsCmd::List { device, json } => {
            let r = call("certs", json!({"device": device}))?;
            if json {
                return print_json(out, &r);
            }
            for c in items(&r["certs"]) {
                let mut flags = String::new();
                for (key, word) in [("added", "added"), ("simee", "simee"), ("expired", "expired"), ("disabled", "disabled")] {
                    // simee's own CA in the user store is marked `simee`, not also as added.
                    if c[key] == true && !(key == "added" && c["store"] == "user" && c["simee"] == true) {
                        flags.push_str(&format!(" ({word})"));
                    }
                }
                let sha = text(&c["sha256"]);
                writeln!(
                    out,
                    "{:<6} {} {} {}{flags}",
                    text(&c["store"]),
                    text(&c["expires"]),
                    &sha[..sha.len().min(16)],
                    text(&c["label"])
                )?;
            }
            let ca = &r["inspection_ca"];
            let state = match (&ca["trusted"], ca["present"] == true) {
                (Value::Bool(true), _) => "trusted",
                (Value::Bool(false), _) | (_, false) => "not trusted",
                // iOS: in the trust store, its trust settings unread.
                (_, true) => "in the trust store",
            };
            writeln!(out, "simee inspection CA: {state}")?;
            for note in items(&r["notes"]) {
                writeln!(err, "simee: {}", text(note))?;
            }
        }
        CertsCmd::Install { device, path, scope, json } => {
            let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let pem = sim_core::cert::Cert::parse(&bytes).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?.pem();
            let r = call("cert_install", json!({"device": device, "pem": pem, "scope": scope}))?;
            if json {
                return print_json(out, &r);
            }
            let verb = if r["already"] == true { "already trusted" } else { "installed" };
            writeln!(out, "{verb}: {} ({}, sha256 {})", text(&r["label"]), text(&r["store"]), text(&r["sha256"]))?;
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
        }
        CertsCmd::Ca { json } => {
            let r = call("inspect_ca", json!({}))?;
            if json {
                return print_json(out, &r);
            }
            let ca = &r["ca"];
            if ca.is_object() {
                let sha = text(&ca["sha256"]);
                writeln!(
                    out,
                    "simee inspection CA: {}, expires {}, sha256 {}",
                    text(&ca["label"]),
                    text(&ca["expires"]),
                    &sha[..sha.len().min(16)]
                )?;
                writeln!(out, "file: {}", text(&ca["certificate"]))?;
            } else {
                writeln!(out, "simee inspection CA: none")?;
            }
            let devices = items(&r["devices"]);
            let width = devices.iter().map(|d| text(&d["device"]).len()).max().unwrap_or(0);
            for d in devices {
                let state = if d["inspecting"] == true { "on" } else { "stale" };
                let mut line = format!("{:<7} {:<width$} {state:<5}", text(&d["platform"]), text(&d["device"]));
                if let Some(port) = d["proxy_port"].as_u64() {
                    line.push_str(&format!(" proxy 127.0.0.1:{port}"));
                }
                if d["current"] != true {
                    line.push_str(" (an older CA)");
                }
                writeln!(out, "{}", line.trim_end())?;
            }
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
        }
        CertsCmd::Remove { device, fingerprint, json } => {
            let r = call("cert_remove", json!({"device": device, "fingerprint": fingerprint}))?;
            if json {
                return print_json(out, &r);
            }
            let stores: Vec<String> = items(&r["removed"]).iter().map(|x| text(&x["store"])).collect();
            writeln!(out, "removed: {} ({})", text(&r["label"]), stores.join(", "))?;
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
        }
    }
    Ok(())
}

/// A camera source as the server should read it: an `image:` or `video:` path made absolute.
fn camera_source(source: &str) -> String {
    for kind in ["image:", "video:"] {
        if let Some(path) = source.strip_prefix(kind) {
            return format!("{kind}{}", absolute(path));
        }
    }
    source.to_owned()
}

/// `simee camera ...`: the camera methods, printed one line per source or link (or as JSON).
fn camera(command: CameraCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let print_json = |out: &mut dyn Write, v: &Value| -> Result<()> { Ok(writeln!(out, "{}", serde_json::to_string_pretty(v)?)?) };
    match command {
        CameraCmd::Sources { kind, json } => {
            let r = call("camera_sources", json!({"kind": kind}))?;
            if json {
                return print_json(out, &r);
            }
            let permission = &r["permission"];
            writeln!(out, "camera permission: {}", text(&permission["status"]))?;
            if let Some(fix) = permission["fix"].as_str() {
                writeln!(err, "simee: {fix}")?;
            }
            if let Some(e) = r["cameras_error"].as_str() {
                writeln!(err, "simee: the host's cameras can't be listed: {e}")?;
            }
            for s in items(&r["sources"]) {
                let what = if s["kind"] == "synthetic" {
                    let note = if s["supported"] == false { " (not yet)" } else { "" };
                    format!("{}{note}", text(&s["description"]))
                } else {
                    let flag = if s["virtual"] == true && s["kind"] != "virtual" { ", virtual" } else { "" };
                    format!("{} ({}{flag})", text(&s["name"]), text(&s["kind"]))
                };
                writeln!(out, "{:<32} {what}", text(&s["source"]))?;
            }
        }
        CameraCmd::Link { device, source, back: _, front, both, json } => {
            let facing = if both {
                "both"
            } else if front {
                "front"
            } else {
                "back"
            };
            let r = call("camera_link", json!({"device": device, "facing": facing, "source": camera_source(&source)}))?;
            if json {
                return print_json(out, &r);
            }
            link_lines(out, &r["links"])?;
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
        }
        CameraCmd::Unlink { device, back, front, json } => {
            let facing = if back {
                "back"
            } else if front {
                "front"
            } else {
                "both"
            };
            let r = call("camera_unlink", json!({"device": device, "facing": facing}))?;
            if json {
                return print_json(out, &r);
            }
            for n in items(&r["now"]) {
                writeln!(out, "{} {}: {} (unlinked)", text(&r["device"]), text(&n["facing"]), text(&n["source"]))?;
            }
        }
        CameraCmd::Links { device, json } => {
            let r = call("camera_links", json!({"device": device}))?;
            if json {
                return print_json(out, &r);
            }
            link_lines(out, &r)?;
        }
    }
    Ok(())
}

/// One line per camera link: `device facing: source [name] (state)`, the live source when it
/// differs, and the fix when there is one.
/// `link`, `unlink`, `links` and `link-status`: calls into the API's link methods. A function of
/// its own, not arms of `run`: that function's debug frame is already large.
fn links_cmd(command: Cmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    match command {
        Cmd::Link(args) => {
            let LinkArgs { devices, kind, link, active, ports, json } = *args;
            let mut params = json!({"devices": devices});
            for (key, value) in [("kind", kind), ("link", link)] {
                if let Some(v) = value {
                    params[key] = json!(v);
                }
            }
            if active {
                params["active"] = json!(true);
            }
            if !ports.is_empty() {
                params["ports"] = link_ports(&ports)?;
            }
            let r = call("link", params)?;
            if json {
                writeln!(out, "{r}")?;
                return Ok(());
            }
            link_row(out, &r["link"])?;
        }
        Cmd::Unlink(args) => {
            let UnlinkArgs { link, device, kind, json } = *args;
            let mut params = json!({"link": link, "device": device});
            if let Some(k) = kind {
                params["kind"] = json!(k);
            }
            let r = call("unlink", params)?;
            if json {
                writeln!(out, "{r}")?;
                return Ok(());
            }
            for t in items(&r["teardown"]) {
                match t["error"].as_str() {
                    Some(e) => writeln!(err, "simee: {}: {e}", text(&t["id"]))?,
                    None => writeln!(out, "{} unlinked", text(&t["id"]))?,
                }
            }
        }
        Cmd::Links(args) => {
            let LinksArgs { device, kind, state, json } = *args;
            let r = call("links", json!({"device": device, "kind": kind, "state": state}))?;
            if json {
                writeln!(out, "{r}")?;
                return Ok(());
            }
            for l in items(&r) {
                link_row(out, l)?;
            }
        }
        Cmd::LinkStatus(args) => {
            let LinkStatusArgs { link, device, json } = *args;
            let r = call("link_status", json!({"link": link, "device": device}))?;
            if json {
                writeln!(out, "{r}")?;
                return Ok(());
            }
            link_row(out, &r["link"])?;
            if let Some(note) = r["rebuilt"].as_str() {
                writeln!(out, "  {note}")?;
            }
            for c in items(&r["checks"]) {
                writeln!(out, "  {} {}: {}", if c["ok"] == json!(true) { "ok " } else { "bad" }, text(&c["name"]), text(&c["detail"]))?;
            }
        }
        _ => unreachable!("only the link commands are passed here"),
    }
    Ok(())
}

/// `--port DEVICE=PORT` words as the API's `ports`: `{"<device>": [port, ...]}`.
fn link_ports(words: &[String]) -> Result<Value> {
    let mut ports = serde_json::Map::new();
    for w in words {
        let (device, port) =
            w.rsplit_once('=').filter(|(d, _)| !d.is_empty()).ok_or_else(|| anyhow::anyhow!("--port takes DEVICE=PORT, not `{w}`"))?;
        let port: u16 = port.parse().map_err(|_| anyhow::anyhow!("`{port}` isn't a port in --port {w}"))?;
        ports.entry(device).or_insert_with(|| json!([])).as_array_mut().expect("a list").push(json!(port));
    }
    Ok(Value::Object(ports))
}

/// A link as one line: its id, kind, state and members (phone first), then why it isn't active
/// and what a person has to do.
fn link_row(out: &mut dyn Write, l: &Value) -> Result<()> {
    let members: Vec<String> = items(&l["members"])
        .iter()
        .map(|m| format!("{} {}", text(&m["role"]), m["name"].as_str().map_or_else(|| text(&m["device"]), str::to_owned)))
        .collect();
    let mut line = format!("{} {} {} ({})", text(&l["id"]), text(&l["kind"]), text(&l["state"]), members.join(", "));
    if let Some(reason) = l["reason"].as_str().filter(|r| !r.is_empty() && l["state"] != json!("active")) {
        line.push_str(&format!(": {reason}"));
    }
    if let Some(needs) = l["needs"].as_str() {
        line.push_str(&format!(" [needs: {needs}]"));
    }
    writeln!(out, "{line}")?;
    Ok(())
}

fn link_lines(out: &mut dyn Write, rows: &Value) -> Result<()> {
    for l in items(rows) {
        let mut line = format!("{} {}: {}", text(&l["device"]), text(&l["facing"]), text(&l["source"]));
        if let Some(name) = l["name"].as_str() {
            line.push_str(&format!(" [{name}]"));
        }
        line.push_str(&format!(" ({})", text(&l["state"])));
        if let Some(live) = l["live"].as_str().filter(|live| *live != text(&l["source"])) {
            line.push_str(&format!(", live: {live}"));
        }
        if let Some(fix) = l["fix"].as_str() {
            line.push_str(&format!(": {fix}"));
        }
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// One device's boot timings as `key=value` words (or its error).
fn boot_line(d: &Value) -> String {
    if let Some(e) = d.get("error") {
        return format!("device={} error={}", text(&d["device"]), text(e));
    }
    let mut line = format!("device={} boot_s={}", text(&d["device"]), d["boot_s"]);
    for key in [
        "settled",
        "settle_s",
        "waited_s",
        "procs",
        "cpu_pct",
        "foreground_cpu_pct",
        "background_cpu_pct",
        "cpu_s",
        "background_cpu_s",
        "started_s",
        "done_s",
        "console_port",
        "serial",
        "ui_s",
        "backend_used",
    ] {
        if let Some(v) = d.get(key) {
            line.push_str(&format!(" {key}={}", text(v)));
        }
    }
    if let Some(p) = d.get("profile") {
        line.push_str(&format!(" profile={}", text(&p["name"])));
        match p.get("error") {
            Some(e) => line.push_str(&format!(" profile_error={}", text(e))),
            None => {
                line.push_str(&format!(" disabled={} failed={}", p["disabled"], items(&p["failed"]).len()));
                if let Some(a) = p.get("already") {
                    line.push_str(&format!(" already={a}"));
                }
                if let Some(v) = p.get("verified") {
                    line.push_str(&format!(" verified={}", text(v)));
                }
            }
        }
        line.push_str(&format!(" profile_s={}", p["took_s"]));
    }
    line
}

/// The API's `admission` and `admission_timeout_s`, each only when given.
fn set_admission(params: &mut Value, mode: Option<AdmissionMode>, timeout: Option<u64>) {
    if let Some(mode) = mode {
        params["admission"] = json!(mode.name());
    }
    if let Some(t) = timeout {
        params["admission_timeout_s"] = json!(t);
    }
}

/// `--balloon` and `--balloon-mib` as `boot`'s and `boot_many`'s parameters (#2719), each only when
/// given: an iOS device rejects neither, and an Android one boots without the balloon by default.
/// Each hardware option that was given, by name (null ones are left out, so the API's defaults stay).
fn set_hardware<const N: usize>(params: &mut Value, options: [(&str, Value); N]) {
    for (name, value) in options.into_iter().filter(|(_, v)| !v.is_null()) {
        params[name] = value;
    }
}

fn set_balloon(params: &mut Value, balloon: bool, mib: Option<u64>) {
    if balloon {
        params["balloon"] = json!(true);
    }
    if let Some(mib) = mib {
        params["balloon_mib"] = json!(mib);
    }
}

/// One line for a `balloon` result (`boot`, `boot_many`'s devices, `park`): what it holds, or why
/// its target wasn't set. None when the call sized no balloon.
fn balloon_line(device: &str, b: &Value) -> Option<String> {
    let target = b.get("target_mib")?;
    Some(match b["error"].as_str() {
        Some(why) => format!("simee: {device}: {why}"),
        None => format!("simee: {device}: balloon {} MiB (target {target} MiB)", b["balloon_bytes"].as_u64().unwrap_or(0) >> 20),
    })
}

/// `boot-many`'s output for result `r` of `n` devices: a line per device and a summary (or the
/// JSON), a note per device that booted but didn't settle; an error only when one failed to boot.
fn print_boot_many(r: &Value, n: usize, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(r)?)?;
    } else {
        for d in items(&r["devices"]) {
            writeln!(out, "{}", boot_line(d))?;
        }
        let unsettled = r["unsettled"].as_u64().unwrap_or(0);
        writeln!(out, "all_s={} concurrency={} failed={} unsettled={unsettled}", r["all_s"], r["concurrency"], r["failed"])?;
    }
    for d in items(&r["devices"]).iter().filter(|d| d["settled"] == json!(false)) {
        writeln!(err, "{}", not_settled_line(d))?;
    }
    for d in items(&r["devices"]) {
        if let Some(note) = d["note"].as_str() {
            writeln!(err, "simee: {}: {note}", text(&d["device"]))?;
        }
    }
    if !json {
        for d in items(&r["devices"]) {
            if d.get("parked").is_some() {
                writeln!(out, "parked {}", park_line(&d["parked"]))?;
            }
            if let Some(e) = d["park_error"].as_str() {
                writeln!(err, "simee: {}: {e}", text(&d["device"]))?;
            }
        }
    }
    if r["failed"].as_u64().unwrap_or(0) > 0 {
        anyhow::bail!("{} of {n} devices failed to boot", r["failed"]);
    }
    Ok(())
}

/// `park`'s result (and a `boot-many --park-spare` device's) as one line.
fn park_line(r: &Value) -> String {
    let mut line = format!("device={}", text(&r["device"]));
    for key in ["stopped", "procs", "passes", "gone", "frozen", "stop_ms", "settle_check_s"] {
        if let Some(v) = r.get(key) {
            line.push_str(&format!(" {key}={v}"));
        }
    }
    line
}

/// Why `boot --ready ui` (or `settle`) found the UI unreadable: `Some(ui_error)` when the result
/// says `ui_ready: false` (the API still answers a success so the boot's timings aren't lost), so
/// the CLI exits nonzero.
fn ui_not_ready(r: &Value) -> Option<String> {
    (r["ui_ready"] == json!(false)).then(|| r["ui_error"].as_str().unwrap_or("the UI wasn't readable").to_owned())
}

/// What `boot --settle` and `boot-many` say about a device that booted but didn't settle in time.
fn not_settled_line(d: &Value) -> String {
    let after = d.get("waited_s").map_or_else(String::new, |s| format!(" after {s} s"));
    format!("simee: {}: booted, not settled{after} ({})", text(&d["device"]), text(&d["settle_error"]))
}

/// Asks on the terminal and reads one line; `None` when stdin isn't a terminal, so nothing can
/// be agreed to by a script that didn't pass `--yes`.
fn ask_a_person(question: &str) -> Result<Option<bool>> {
    use std::io::{BufRead, IsTerminal};
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    eprint!("{question} [y/N] ");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(Some(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")))
}

/// Prints each element of a JSON array on its own line.
fn lines(out: &mut dyn Write, v: &Value) -> Result<()> {
    for line in items(v) {
        writeln!(out, "{}", text(line))?;
    }
    Ok(())
}

/// `simee finish`'s parameters: a device's finish, a body's colors (no device) or every body.
fn finish_params(
    device: Option<String>,
    finish: Option<String>,
    body: Option<String>,
    bodies: bool,
    platform: Option<String>,
    form_factor: Option<String>,
) -> Value {
    let mut params = json!({});
    for (key, value) in [("device", device), ("finish", finish), ("body", body), ("platform", platform), ("form_factor", form_factor)] {
        if let Some(v) = value {
            params[key] = v.into();
        }
    }
    if bodies {
        params["bodies"] = true.into();
    }
    params
}

/// The elements of a JSON array (none for anything else).
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// A JSON string's contents; other values print as JSON.
/// What an import's `relink_hints` say: each link the exported device was in, and the call that
/// links the new device `name` again (#427). Nothing was linked.
fn relink_lines(hints: &Value, name: &str) -> Vec<String> {
    items(hints)
        .iter()
        .map(|h| {
            let peers: Vec<String> = items(&h["peers"])
                .iter()
                .map(|p| {
                    // `android phone, system-images;...`: what it is, then what it runs.
                    let mut what = text(&p["platform"]);
                    if p["form_factor"].is_string() {
                        what = format!("{what} {}", text(&p["form_factor"]));
                    }
                    if p["runtime"].is_string() {
                        what = format!("{what}, {}", text(&p["runtime"]));
                    }
                    format!("{} ({what})", text(&p["name"]))
                })
                .collect();
            let kind = text(&h["kind"]);
            format!(
                "was linked ({kind}, as its {}) to {}; not linked here: `simee link {name} <device> --kind {kind}` links it again",
                text(&h["role"]),
                peers.join(" and ")
            )
        })
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// A JSON number as Rust prints an `f64` (`1206`, not `1206.0`).
/// `foreground`'s result as `field: value` lines, in the result type's order, its unknown (null)
/// fields left out.
fn write_foreground(r: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    const FIELDS: [&str; 14] = [
        "bundle_id",
        "pid",
        "activity",
        "task_id",
        "user",
        "screen_on",
        "locked",
        "keyguard_showing",
        "secure",
        "rotation",
        "orientation",
        "app_switcher",
        "backend_used",
        "fallback_reason",
    ];
    for field in FIELDS {
        match &r[field] {
            Value::Null => {}
            Value::String(s) => writeln!(out, "{field}: {s}")?,
            v => writeln!(out, "{field}: {v}")?,
        }
    }
    Ok(())
}

fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or_default()
}

/// A millisecond value rounded to 0.1 for a printed line (the JSON keeps the raw float).
fn tenths(v: &Value) -> String {
    format!("{:.1}", number(v))
}

/// `list` without `--json`: devices grouped under their runtime, as `simctl list` prints them, each
/// labeled with its sub-platform and form factor.
fn list_text(listed: &Value) -> serde_json::Result<String> {
    let devices: Vec<DeviceInfo> = serde_json::from_value(listed.clone())?;
    let mut out = String::new();
    let mut runtime = "";
    for (d, v) in devices.iter().zip(items(listed)) {
        if d.runtime_id != runtime {
            runtime = &d.runtime_id;
            out.push_str(&format!("-- {runtime} --\n"));
        }
        let note = if d.available { "" } else { " (unavailable)" };
        let runner = d.runner.map_or(String::new(), |r| format!(" (emulator: {})", r.as_str()));
        // An AVD this host can't boot (#2366) says why, with the fix.
        let blocked = v["boot_blocker"].as_str().map_or(String::new(), |why| format!(" (can't boot here: {why})"));
        out.push_str(&format!("    {} ({}) ({}){note} [{}]{runner}{blocked}\n", d.name, d.udid, d.state.as_str(), d.label()));
    }
    Ok(out)
}

/// `form-factors` without `--json`: one line per form factor and platform.
fn form_factors_text(rows: &Value) -> String {
    let mut out = String::new();
    for r in items(rows) {
        let what = if r["supported"] == true {
            let inputs: Vec<String> = items(&r["inputs"]).iter().map(|i| text(&i["label"])).collect();
            format!("{} (inputs: {})", text(&r["label"]), inputs.join(", "))
        } else {
            format!("unsupported: {}", text(&r["reason"]))
        };
        out.push_str(&format!("{:<9} {:<8} {what}\n", text(&r["form_factor"]), text(&r["platform"])));
    }
    out
}

/// `safe-area`'s lines: the source and turn, the insets in pixels and points, each cutout.
/// Why `thumbnail` has no frame to write: a device that is off and had none kept, or a running
/// device whose capture failed (its reason already printed as "not refreshed").
fn no_thumbnail(r: &Value) -> String {
    let device = r["device"].as_str().unwrap_or("the device");
    if r["running"] == true {
        format!("{device} has no frame: its screen couldn't be captured")
    } else {
        format!("{device} is off and has no kept frame: one is kept when simee shuts it down, or by `simee thumbnail` while it runs")
    }
}

fn safe_area_lines(r: &Value) -> Vec<String> {
    let side = |v: &Value| ["top", "left", "bottom", "right"].map(|k| format!("{k} {}", v[k])).join(", ");
    let rect = |v: &Value| format!("{}x{} at ({}, {})", v["width"], v["height"], v["left"], v["top"]);
    let scale = r["scale"].as_f64().map_or_else(|| "scale unknown".to_owned(), |k| format!("{k:?} px/pt"));
    let mut lines = vec![format!(
        "{} ({}), {}x{} turned {}°, {scale}",
        r["source"].as_str().unwrap_or("?"),
        r["platform"].as_str().unwrap_or("?"),
        r["width"],
        r["height"],
        r["rotation"],
    )];
    lines.push(format!("insets px: {}", side(&r["insets"])));
    if r["insets_pt"].is_object() {
        lines.push(format!("insets pt: {}", side(&r["insets_pt"])));
    }
    for c in r["cutouts"].as_array().into_iter().flatten() {
        lines.push(format!("cutout px: {}", rect(c)));
    }
    if r["cutout_path"]["bounds"].is_object() {
        lines.push(format!("cutout path px: {}", rect(&r["cutout_path"]["bounds"])));
    }
    if let Some(note) = r["note"].as_str() {
        lines.push(format!("note: {note}"));
    }
    lines
}

/// `simee frames`' line for the `frames` method's answer: `idle` for a still screen, else the
/// rate; then the window's long frames, jank level and p95 interval.
fn frames_line(r: &Value) -> String {
    let rate = if r["idle"].as_bool() == Some(true) { "idle".to_owned() } else { format!("{:.1} fps", r["fps"].as_f64().unwrap_or(0.0)) };
    let p95 = r["interval_p95_ms"].as_f64().map_or_else(|| "-".to_owned(), |v| format!("{v:.1} ms"));
    format!(
        "{rate}  long={} ({}) over {:.0} s  p95={p95}  frames={}",
        r["long"],
        r["jank"].as_str().unwrap_or("?"),
        r["window_s"].as_f64().unwrap_or(0.0),
        r["frames"]
    )
}

/// The `ui_updates` method's parameters for `simee ui-updates`: only what was given, so the server's
/// defaults apply to the rest.
fn ui_updates_params(
    device: &str,
    app: &str,
    source: Option<String>,
    duration: Option<f64>,
    top: Option<u64>,
    mapping: Option<String>,
) -> Value {
    let mut params = json!({"device": device, "app": app});
    for (key, value) in [
        ("source", source.map(Value::from)),
        ("duration_s", duration.map(Value::from)),
        ("top", top.map(Value::from)),
        ("mapping", mapping.map(Value::from)),
    ] {
        if let Some(value) = value {
            params[key] = value;
        }
    }
    params
}

/// `simee ui-updates` without `--json`: a line of totals, then a line per listed node. What a
/// source can't measure (null) prints as `-`.
fn ui_updates_lines(r: &Value) -> Vec<String> {
    let or_dash = |v: &Value| if v.is_null() { "-".to_owned() } else { text(v) };
    let mut lines = vec![format!(
        "{} {} over {} ms: frames={} passes={} updates={} skips={} update_ms={}{}",
        text(&r["app"]),
        text(&r["source"]),
        r["duration_ms"],
        or_dash(&r["frames"]),
        or_dash(&r["passes"]),
        or_dash(&r["updates"]),
        or_dash(&r["skips"]),
        or_dash(&r["update_ms"]),
        if r["exact"].as_bool() == Some(false) { " (not exact)" } else { "" },
    )];
    for n in items(&r["nodes"]) {
        let place = match (n["file"].as_str(), n["line"].as_u64()) {
            (Some(file), Some(line)) => format!(" ({file}:{line})"),
            (Some(file), None) => format!(" ({file})"),
            _ => String::new(),
        };
        lines.push(format!(
            "  {:>6} updates  {:>6} skips  {:>9} ms  {}{place}",
            or_dash(&n["updates"]),
            or_dash(&n["skips"]),
            or_dash(&n["total_ms"]),
            text(&n["name"])
        ));
    }
    if let Some(more) = r["truncated"].as_u64().filter(|n| *n > 0) {
        lines.push(format!("  ... {more} more"));
    }
    if let Some(record) = r["record"].as_str() {
        lines.push(format!("record={record}"));
    }
    lines
}

/// `simee fold`'s line for the `fold` method's answer: the posture and angle, and the screen and
/// its size when simee's emulator (or an iPhone Duo, naming its screen in use) says them; the
/// stock emulator's answer to a fold or unfold is only which was asked.
fn fold_line(r: &Value) -> String {
    let screen = |folded: bool| if folded { "folded" } else { "unfolded" };
    match (r["posture"].as_str(), r["folded"].as_bool(), r["width"].as_u64(), r["height"].as_u64()) {
        (Some(posture), Some(folded), Some(w), Some(h)) => match r["display"].as_str() {
            Some(display) => format!("{posture} ({}°), {}, {display} {w}x{h}", r["angle"], screen(folded)),
            None => format!("{posture} ({}°), {}, {w}x{h}", r["angle"], screen(folded)),
        },
        (Some(posture), ..) => format!("{posture} ({}°)", r["angle"]),
        (None, Some(folded), ..) => screen(folded).to_owned(),
        (None, None, ..) => r.to_string(),
    }
}

/// The `vision` method's parameters for `simee vision DEVICE WORDS...` (`look 30 0`).
fn vision_params(device: &str, words: &[String]) -> Result<Value> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = sim_core::vision::VisionCommand::parse(&words).map_err(anyhow::Error::msg)?;
    let mut params = serde_json::to_value(command)?;
    params["device"] = Value::from(device);
    Ok(params)
}

/// The head `vision` returns, on one line: `yaw 30 pitch 0 position 0 0 0`, and `pinching` while
/// a pinch is held.
fn vision_line(head: &Value) -> String {
    let num = |v: &Value| v.as_f64().map_or_else(|| "?".to_owned(), |n| format!("{}", (n * 1000.0).round() / 1000.0));
    let position: Vec<String> = items(&head["position"]).iter().map(num).collect();
    let pinching = if head["pinching"].as_bool() == Some(true) { "  pinching" } else { "" };
    format!("yaw {}  pitch {}  position {}{pinching}", num(&head["yaw"]), num(&head["pitch"]), position.join(" "))
}

/// The `xr` method's parameters for `simee xr DEVICE WORDS...` (the console's `xr` syntax).
fn xr_params(device: &str, words: &[String]) -> Result<Value> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = sim_core::xr::XrCommand::parse(&words).map_err(anyhow::Error::msg)?;
    let mut params = serde_json::to_value(command)?;
    params["device"] = Value::from(device);
    Ok(params)
}

/// `simee scroll`'s parameters: only the axes given, so the API's defaults and its refusal of a
/// scroll that moves neither apply (#1794).
fn scroll_params(device: &str, x: f64, y: f64, dx: Option<f64>, dy: Option<f64>, display: &str) -> Value {
    let mut params = json!({"device": device, "x": x, "y": y, "display": display});
    for (key, value) in [("dx", dx), ("dy", dy)] {
        if let Some(v) = value {
            params[key] = json!(v);
        }
    }
    params
}

/// `simee pinch`'s options (#1802).
struct PinchArgs {
    scale: Option<f64>,
    direction: Option<String>,
    rotation: Option<f64>,
    at: Option<Vec<f64>>,
    distance_start: Option<f64>,
    distance_end: Option<f64>,
    duration_ms: Option<u64>,
    display: String,
}

/// `simee multi-touch`'s action and options (#1802).
struct MultiTouchArgs {
    action: String,
    fingers: Option<u32>,
    at: Option<Vec<f64>>,
    direction: Option<String>,
    distance: Option<f64>,
    spacing: Option<f64>,
    duration_ms: Option<u64>,
    display: String,
}

/// Sets each of `fields` that has a value; the API's defaults stand for the rest.
fn put(params: &mut Value, fields: impl IntoIterator<Item = (&'static str, Value)>) {
    for (key, value) in fields {
        if !value.is_null() {
            params[key] = value;
        }
    }
}

/// `--at X Y` as the API's `x` and `y`.
fn put_at(params: &mut Value, at: Option<&[f64]>) {
    if let Some([x, y]) = at {
        (params["x"], params["y"]) = (json!(x), json!(y));
    }
}

/// `simee pinch`'s parameters for the `pinch` method.
fn pinch_params(device: &str, a: PinchArgs) -> Value {
    let mut params = json!({"device": device, "display": a.display});
    put_at(&mut params, a.at.as_deref());
    put(
        &mut params,
        [
            ("scale", json!(a.scale)),
            ("direction", json!(a.direction)),
            ("rotation_degrees", json!(a.rotation)),
            ("distance_start", json!(a.distance_start)),
            ("distance_end", json!(a.distance_end)),
            ("duration_ms", json!(a.duration_ms)),
        ],
    );
    params
}

/// `pinch`'s answer on one line: the distances played, the scale and the turn.
fn pinch_line(r: &Value) -> String {
    let turn = number(&r["rotation_degrees"]);
    let mut line = format!("{} -> {} px apart, scale {}", number(&r["distance_start"]), number(&r["distance_end"]), number(&r["scale"]));
    if turn != 0.0 {
        line += &format!(", turned {turn}°");
    }
    line
}

/// `simee intent`'s parameters for the `intent` method (#2440): the text fields given, the repeated
/// categories and flags, and `extras` read as the JSON object it must be. Only what was given is sent.
fn intent_params(
    device: &str,
    kind: &str,
    fields: &[(&str, Option<&str>)],
    categories: &[String],
    extras: Option<&str>,
    flags: &[String],
    wait: bool,
) -> Result<Value, String> {
    let mut p = json!({"device": device, "kind": kind});
    for (k, v) in fields {
        if let Some(v) = v {
            p[*k] = json!(v);
        }
    }
    if !categories.is_empty() {
        p["categories"] = json!(categories);
    }
    if !flags.is_empty() {
        p["flags"] = json!(flags);
    }
    if let Some(text) = extras {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("--extras isn't JSON: {e}"))?;
        p["extras"] = v;
    }
    if wait {
        p["wait"] = json!(true);
    }
    Ok(p)
}

/// `simee key`'s parameters for the `key` method (#2437): a number is a HID `usage` unless
/// `--keycode` says it is an Android keycode; anything else is an `android_keycode`. Only the
/// flags given are sent.
/// `rotate`'s parameters: only what was given (a bare `rotate` sends none of them).
fn rotate_params(device: &str, orientation: Option<&str>, lock: Option<bool>, user_rotation: Option<u8>) -> Value {
    let mut params = json!({"device": device});
    if let Some(o) = orientation {
        params["orientation"] = json!(o);
    }
    if let Some(l) = lock {
        params["lock"] = json!(l);
    }
    if let Some(r) = user_rotation {
        params["user_rotation"] = json!(r);
    }
    params
}

/// `--pin -`'s PIN: the first line of `input`, its line ending cut. The error never holds it.
fn pin_from(input: &mut impl std::io::BufRead) -> Result<String> {
    let mut line = String::new();
    input.read_line(&mut line).context("reading the PIN from stdin")?;
    let pin = line.trim_end_matches(['\r', '\n']).to_owned();
    anyhow::ensure!(!pin.is_empty(), "`--pin -` read no PIN from stdin");
    Ok(pin)
}

/// `wake_and_unlock`'s parameters: only what was given.
fn wake_and_unlock_params(device: &str, pin: Option<String>, timeout: Option<u64>, backend: Option<String>) -> Value {
    let mut params = json!({"device": device});
    if let Some(pin) = pin {
        params["pin"] = json!(pin);
    }
    if let Some(t) = timeout {
        params["timeout_s"] = json!(t);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `prototype --patch`: the ops, from JSON text or the file that holds it.
fn prototype_ops(arg: &str) -> Result<Value> {
    let text = if arg.trim_start().starts_with('[') {
        arg.to_owned()
    } else {
        std::fs::read_to_string(arg).with_context(|| format!("reading {arg}"))?
    };
    serde_json::from_str(&text).with_context(|| "--patch isn't a JSON array of ops")
}

/// `screen_lock`'s parameters: each credential given, `none` when asked, and the backend.
fn screen_lock_params(device: &str, creds: [(&str, Option<String>); 3], none: bool, backend: Option<&str>) -> Value {
    let mut params = json!({"device": device});
    for (name, value) in creds {
        if let Some(v) = value {
            params[name] = json!(v);
        }
    }
    if none {
        params["none"] = json!(true);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `push_file`'s and `pull_file`'s parameters: the device side under `key` (`device_path`, or
/// `bundle_id` for APKs), the host path made absolute (the server may run in another working
/// directory), `apks` when asked and the backend.
fn transfer_params(device: &str, key: &str, source: &str, host_path: &str, apks: bool, backend: Option<&str>) -> Value {
    let mut params = json!({"device": device, key: source, "host_path": absolute(host_path)});
    if apks {
        params["apks"] = json!(true);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `display_profile`'s parameters: each string facet and `force_dark` given, and the backend.
fn display_profile_params(device: &str, facets: [(&str, Option<String>); 3], force_dark: Option<bool>, backend: Option<&str>) -> Value {
    let mut params = json!({"device": device});
    for (name, value) in facets {
        if let Some(v) = value {
            params[name] = json!(v);
        }
    }
    if let Some(f) = force_dark {
        params["force_dark"] = json!(f);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `connectivity`'s parameters: each toggle given, in `sim_core::connectivity::ALL`'s order, and the backend.
fn connectivity_params(device: &str, toggles: [Option<bool>; 6], backend: Option<&str>) -> Value {
    let mut params = json!({"device": device});
    for (radio, on) in sim_core::connectivity::ALL.iter().zip(toggles) {
        if let Some(on) = on {
            params[radio.name()] = json!(on);
        }
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `jobs`' and `alarms`' parameters: the app, the job to run, whether to force it, and the backend.
fn work_params(device: &str, bundle_id: Option<&str>, run: Option<i64>, force: bool, backend: Option<&str>) -> Value {
    let mut params = json!({"device": device});
    if let Some(b) = bundle_id {
        params["bundle_id"] = json!(b);
    }
    if let Some(id) = run {
        params["run"] = json!(id);
    }
    if force {
        params["force"] = json!(true);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

fn key_params(
    device: &str,
    key: &str,
    keycode: bool,
    modifiers: &[String],
    long_press: bool,
    hold: Option<u64>,
    backend: Option<&str>,
) -> Value {
    let mut params = json!({"device": device});
    match key.parse::<u64>() {
        Ok(usage) if !keycode => params["usage"] = json!(usage),
        Ok(code) => params["android_keycode"] = json!(code),
        Err(_) => params["android_keycode"] = json!(key),
    }
    if !modifiers.is_empty() {
        params["modifiers"] = json!(modifiers);
    }
    if long_press {
        params["long_press"] = json!(true);
    }
    if let Some(h) = hold {
        params["hold_ms"] = json!(h);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `simee prototype-launch`'s parameters: `env` as an object, and only what was given.
fn prototype_launch_params(device: &str, bundle_id: &str, env: &[String], backend: Option<&str>, args: &[String]) -> Value {
    let mut params = json!({"device": device, "bundle_id": bundle_id});
    if !env.is_empty() {
        let env: serde_json::Map<String, Value> =
            env.iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), Value::from(v))).collect();
        params["env"] = Value::Object(env);
    }
    if !args.is_empty() {
        params["args"] = json!(args);
    }
    if let Some(b) = backend {
        params["backend"] = json!(b);
    }
    params
}

/// `simee launch`'s parameters for the `launch` method: only the flags given.
fn launch_params(device: &str, bundle_id: &str, ui_trace: bool, malloc_stack_logging: bool) -> Value {
    let mut params = json!({"device": device, "bundle_id": bundle_id});
    for (key, on) in [("ui_trace", ui_trace), ("malloc_stack_logging", malloc_stack_logging)] {
        if on {
            params[key] = json!(true);
        }
    }
    params
}

/// `simee launch`'s Android flags.
#[derive(Default)]
struct LaunchAndroid<'a> {
    activity: Option<&'a str>,
    wait_foreground: bool,
    extras: Option<&'a str>,
    flags: &'a [String],
    user: Option<&'a str>,
    backend: Option<&'a str>,
}

/// `simee launch`'s Android parameters: only what was given; `--extras` must be JSON.
fn launch_intent_params(a: &LaunchAndroid) -> Result<Vec<(&'static str, Value)>, String> {
    let mut v = Vec::new();
    if let Some(activity) = a.activity {
        v.push(("activity", json!(activity)));
    }
    if a.wait_foreground {
        v.push(("wait_foreground", json!(true)));
    }
    if let Some(text) = a.extras {
        let extras: Value = serde_json::from_str(text).map_err(|e| format!("--extras isn't JSON: {e}"))?;
        v.push(("extras", extras));
    }
    if !a.flags.is_empty() {
        v.push(("flags", json!(a.flags)));
    }
    if let Some(user) = a.user {
        v.push(("user", json!(user)));
    }
    if let Some(backend) = a.backend {
        v.push(("backend", json!(backend)));
    }
    Ok(v)
}

/// `simee multi-touch`'s action as the `multi_touch` method's (`long-press` is the API's
/// `long_press`). The API's parser is the one source of accepted actions (`longPress` too); an
/// unknown one is refused here with the error naming the CLI's spellings.
fn multi_touch_action(action: &str) -> Result<String> {
    let api = action.replace('-', "_");
    sim_core::multitouch::MultiAction::parse(&api)
        .map(|_| api)
        .map_err(|_| anyhow::anyhow!("unknown multi-touch action `{action}` (tap, long-press, swipe)"))
}

/// `simee multi-touch`'s parameters for the `multi_touch` method.
fn multi_touch_params(device: &str, a: MultiTouchArgs) -> Result<Value> {
    let mut params = json!({"device": device, "action": multi_touch_action(&a.action)?, "display": a.display});
    put_at(&mut params, a.at.as_deref());
    put(
        &mut params,
        [
            ("fingers", json!(a.fingers)),
            ("direction", json!(a.direction)),
            ("distance", json!(a.distance)),
            ("finger_spacing", json!(a.spacing)),
            ("duration_ms", json!(a.duration_ms)),
        ],
    );
    Ok(params)
}

/// `simee drag-path`'s parameters for the `drag_path` method: X Y pairs as points, each segment
/// `segment_ms` long when given.
fn drag_path_params(
    device: &str,
    coords: &[f64],
    segment_ms: Option<u64>,
    hold_ms: Option<u64>,
    release_hold_ms: Option<u64>,
    display: &str,
) -> Result<Value> {
    let (pairs, rest) = coords.as_chunks::<2>();
    if !rest.is_empty() {
        anyhow::bail!("drag-path takes X Y pairs: {} numbers leave a point without its Y", coords.len());
    }
    let points: Vec<Value> = pairs
        .iter()
        .enumerate()
        .map(|(i, [x, y])| match segment_ms {
            // The first point is where the finger lands: no segment leads to it.
            Some(ms) if i > 0 => json!({"x": x, "y": y, "duration_ms": ms}),
            _ => json!({"x": x, "y": y}),
        })
        .collect();
    let mut params = json!({"device": device, "points": points, "display": display});
    put(&mut params, [("hold_ms", json!(hold_ms)), ("release_hold_ms", json!(release_hold_ms))]);
    Ok(params)
}

/// One `simee runtimes` row as simctl prints it (`iOS 27.2 (27.2 - 24C1) - <id>`), an unavailable
/// one with CoreSimulator's reason (`(unavailable, <reason>)`, as simctl) and the fix on the next
/// line (#2379).
fn runtime_text(r: &Value) -> String {
    let (name, version, build, id) = (text(&r["name"]), text(&r["version"]), text(&r["build"]), text(&r["identifier"]));
    if r["available"] == true {
        return format!("{name} ({version} - {build}) - {id}\n");
    }
    let note = r["availability_error"].as_str().map_or_else(|| " (unavailable)".to_owned(), |e| format!(" (unavailable, {e})"));
    let fix = r["availability_fix"].as_str().map(|f| format!("    fix: {f}\n")).unwrap_or_default();
    format!("{name} ({version} - {build}) - {id}{note}\n{fix}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_times_print_to_a_tenth_of_a_millisecond() {
        assert_eq!(super::tenths(&serde_json::json!(602.0769580000001)), "602.1");
        assert_eq!(super::tenths(&serde_json::json!(586.84775)), "586.8");
        assert_eq!(super::tenths(&serde_json::json!(23)), "23.0");
    }

    /// Every backticked `{prog} …` command inside a string literal of the workspace's Rust sources
    /// (comments skipped), with the file it came from.
    fn backticked_commands(prog: &str) -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if !matches!(p.file_name().and_then(|n| n.to_str()), Some("target" | "tests" | "node_modules")) {
                        walk(&p, out);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for d in ["crates", "apps", "desktop/src"] {
            walk(&root.join(d), &mut files);
        }
        let needle = format!("`{prog} ");
        let mut found = Vec::new();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            // Test modules quote bad commands on purpose; the shipped code is what's checked.
            let shipped = text.split("#[cfg(test)]").next().unwrap_or("");
            for line in shipped.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains('"')) {
                let mut rest = line;
                while let Some(i) = rest.find(&needle) {
                    let after = &rest[i + 1..];
                    let Some(end) = after.find('`') else { break };
                    found.push((after[..end].to_string(), f.display().to_string()));
                    rest = &after[end..];
                }
            }
        }
        found
    }

    /// #2379: an unavailable runtime gives CoreSimulator's reason as simctl does, and the fix.
    #[test]
    fn runtime_rows_say_why_one_is_unavailable() {
        let ok = json!({"name": "iOS 26.5", "version": "26.5", "build": "23F77", "identifier": "rt.iOS-26-5", "available": true});
        assert_eq!(runtime_text(&ok), "iOS 26.5 (26.5 - 23F77) - rt.iOS-26-5\n");
        let off = json!({"name": "iOS 27.2", "version": "27.2", "build": "24C1", "identifier": "rt.iOS-27-2", "available": false,
                         "availability_error": "runtime profile not found", "availability_fix": "`simee tooling xcode /Applications/Xcode-27.2.0.app`"});
        assert_eq!(
            runtime_text(&off),
            "iOS 27.2 (27.2 - 24C1) - rt.iOS-27-2 (unavailable, runtime profile not found)\n    fix: `simee tooling xcode /Applications/Xcode-27.2.0.app`\n"
        );
        let bare = json!({"name": "iOS 27.2", "version": "27.2", "build": "24C1", "identifier": "rt.iOS-27-2", "available": false});
        assert_eq!(runtime_text(&bare), "iOS 27.2 (27.2 - 24C1) - rt.iOS-27-2 (unavailable)\n");
    }

    #[test]
    fn every_simee_command_in_an_error_parses() {
        use clap::Parser;
        let cmds = backticked_commands("simee");
        assert!(cmds.len() >= 2, "found {cmds:?}");
        for (cmd, file) in cmds {
            // Alternatives (`a|b`) and format holes (`{}`) are patterns, not commands.
            if cmd.contains(['|', '{', '[', '…']) {
                continue;
            }
            // A `<name>` is a usage template: it stands for one argument.
            let mut inside = false;
            let cmd: String = cmd
                .chars()
                .filter_map(|c| match c {
                    '<' => {
                        inside = true;
                        None
                    }
                    '>' => {
                        inside = false;
                        None
                    }
                    ' ' if inside => Some('_'),
                    c => Some(c),
                })
                .collect();
            let argv = cmd.split_whitespace().map(|a| a.trim_matches('"').to_string());
            if let Err(e) = Cli::try_parse_from(argv)
                && matches!(e.kind(), clap::error::ErrorKind::UnknownArgument | clap::error::ErrorKind::InvalidSubcommand)
            {
                panic!("{file}: `{cmd}` does not parse: {e}");
            }
        }
    }

    use super::*;

    #[test]
    fn exec_help_before_the_program_is_help_after_it_is_the_programs() {
        let parse = |a: &[&str]| Cli::try_parse_from(help_for_exec(a.iter().map(std::ffi::OsString::from)));
        for flag in ["--help", "-h"] {
            let e = parse(&["simee", "exec", flag]).err().expect("help");
            assert_eq!(e.kind(), clap::error::ErrorKind::DisplayHelp);
        }
        match parse(&["simee", "exec", "dev", "ls", "--help"]).expect("the program's flag").command {
            Cmd::Exec { device, program, args, .. } => {
                assert_eq!((device.as_str(), program.as_str()), ("dev", "ls"));
                assert_eq!(args, ["--help"]);
            }
            _ => panic!("not exec"),
        }
    }

    #[test]
    fn a_missing_thumbnail_says_whether_the_device_is_off() {
        let off = no_thumbnail(&json!({"device": "pixel", "running": false, "captured_ms": null}));
        assert!(off.starts_with("pixel is off and has no kept frame"), "{off}");
        let failed = no_thumbnail(&json!({"device": "pixel", "running": true, "captured_ms": null}));
        assert_eq!(failed, "pixel has no frame: its screen couldn't be captured");
    }

    #[test]
    fn safe_area_prints_the_source_insets_and_cutouts() {
        let r = json!({"platform": "android", "source": "os", "width": 720, "height": 1280, "rotation": 0, "scale": 2.0,
            "insets": {"top": 136.0, "left": 0.0, "bottom": 48.0, "right": 0.0},
            "insets_pt": {"top": 68.0, "left": 0.0, "bottom": 24.0, "right": 0.0},
            "cutouts": [{"left": 0.0, "top": 0.0, "width": 136.0, "height": 136.0}],
            "cutout_path": {"spec": "M 0,0 Z", "bounds": {"left": 40.0, "top": 39.0, "width": 88.0, "height": 88.0}}});
        assert_eq!(
            safe_area_lines(&r),
            [
                "os (android), 720x1280 turned 0°, 2.0 px/pt",
                "insets px: top 136.0, left 0.0, bottom 48.0, right 0.0",
                "insets pt: top 68.0, left 0.0, bottom 24.0, right 0.0",
                "cutout px: 136.0x136.0 at (0.0, 0.0)",
                "cutout path px: 88.0x88.0 at (40.0, 39.0)",
            ]
        );
        let unscaled = json!({"platform": "android", "source": "os", "width": 1, "height": 2, "rotation": 90, "scale": null,
            "insets": {"top": 0, "left": 0, "bottom": 0, "right": 0}, "cutouts": []});
        assert_eq!(safe_area_lines(&unscaled)[0], "os (android), 1x2 turned 90°, scale unknown");
        assert!(matches!(
            Cli::try_parse_from(["simee", "safe-area", "d", "--json"]).map(|c| c.command),
            Ok(Cmd::SafeArea { json: true, .. })
        ));
    }

    #[test]
    fn an_import_says_what_the_device_was_linked_to_and_how_to_link_it_again() {
        let hints = json!([{"kind": "headset-phone", "role": "headset", "mechanism": "net-forward",
            "peers": [{"platform": "android", "name": "Pixel 9", "role": "phone", "form_factor": "phone",
                       "runtime": "system-images;android-36;google_apis;arm64-v8a"}]}]);
        assert_eq!(
            relink_lines(&hints, "visor2"),
            ["was linked (headset-phone, as its headset) to Pixel 9 (android phone, system-images;android-36;google_apis;arm64-v8a); \
              not linked here: `simee link visor2 <device> --kind headset-phone` links it again"]
        );
        let bare = json!([{"kind": "network", "role": "peer", "peers": [{"platform": "ios", "name": "U", "role": "peer"}, {"platform": "android", "name": "a", "role": "peer"}]}]);
        assert_eq!(
            relink_lines(&bare, "n"),
            [
                "was linked (network, as its peer) to U (ios) and a (android); not linked here: `simee link n <device> --kind network` links it again"
            ]
        );
        assert!(relink_lines(&Value::Null, "n").is_empty(), "no hints, nothing said");
    }

    /// #1276: a worker thread writing to stderr while the command runs must not wait on the main
    /// thread. Written through `Stderr` directly: `eprintln!` is captured by the test harness.
    #[test]
    fn worker_can_write_stderr_while_command_runs() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            with_std_streams(|_, _| {
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = std::io::Write::write_all(&mut std::io::stderr(), b"");
                    let _ = done_tx.send(());
                });
                let _ = tx.send(done_rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok());
            });
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(20)).expect("test finished"), "worker blocked on stderr");
    }

    #[test]
    fn a_non_finite_scale_is_refused_before_any_call() {
        // #799: JSON can't carry NaN or infinity, so they would arrive as no `scale` at all and come
        // back full size; the command line refuses them with the method's own message.
        for (value, shown) in [("nan", "NaN"), ("NaN", "NaN"), ("inf", "inf"), ("0", "0"), ("1.5", "1.5")] {
            let e = Cli::try_parse_from(["simee", "screenshot", "pixel", "a.png", "--scale", value]).err().expect(value).to_string();
            assert!(e.contains(&format!("`scale` must be over 0 and at most 1 (screenshots only shrink), not {shown}")), "{value}: {e}");
        }
        let ok = Cli::try_parse_from(["simee", "screenshot", "pixel", "a.png", "--scale", "0.5"]).expect("a factor");
        assert!(matches!(ok.command, Cmd::Screenshot { scale: Some(0.5), .. }));
    }

    /// A reply without the shape that was asked for (an older server ignoring the parameters) fails.
    #[test]
    fn a_screenshot_reply_must_carry_the_shape_asked_for() {
        let jpeg = ShotAsk { scale: None, max_size: None, jpeg: true };
        let small = ShotAsk { scale: Some(0.5), max_size: None, jpeg: false };
        let cap = ShotAsk { scale: None, max_size: Some(1024), jpeg: false };
        let plain = ShotAsk { scale: None, max_size: None, jpeg: false };
        let old = json!({"width": 1179, "height": 2556});
        for (ask, what) in [(&jpeg, "jpeg"), (&small, "scale"), (&cap, "max_size")] {
            let e = check_shot_reply(ask, &old).expect_err(what).to_string();
            assert!(e.contains("restart"), "{what}: {e}");
        }
        assert!(check_shot_reply(&plain, &old).is_ok());
        assert!(check_shot_reply(&jpeg, &json!({"width": 10, "height": 20, "format": "jpeg"})).is_ok());
        assert!(check_shot_reply(&small, &json!({"width": 10, "height": 20, "image_width": 5, "image_height": 10})).is_ok());
        assert!(check_shot_reply(&cap, &json!({"width": 800, "height": 600})).is_ok(), "already fits");
    }

    /// #409: `--set` goes with every method a command calls, as an absolute path, before or after
    /// the subcommand; a `set` the params already have stays; with no set at all (a test's
    /// transport) nothing is added.
    // Unix paths; device sets are iOS (macOS) only.
    #[cfg(unix)]
    #[test]
    fn the_set_flag_goes_with_every_call_as_an_absolute_path() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).expect("arguments");
        assert_eq!(parse(&["--set", "/farm/set", "list"]).set.as_deref(), Some("/farm/set"));
        assert_eq!(parse(&["list", "--set", "/farm/set"]).set.as_deref(), Some("/farm/set"));
        assert_eq!(parse(&["list"]).set, None);
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(set_arg("sets/a"), cwd.join("sets/a").display().to_string());
        assert_eq!(set_arg("/farm/set"), "/farm/set");
        assert_eq!(set_arg(""), "", "the default set, over the environment's");
        assert_eq!(with_set(json!({"device": "booted"}), Some("/s")), json!({"device": "booted", "set": "/s"}));
        assert_eq!(with_set(json!({"set": "/mine"}), Some("/s")), json!({"set": "/mine"}));
        assert_eq!(with_set(json!({"device": "booted"}), None), json!({"device": "booted"}));
        assert_eq!(with_set(Value::Null, Some("/s")), json!({"set": "/s"}));
    }

    /// #1313: `record mark` takes the recording id positionally, like `record stop` and
    /// `recording export`, and `--id` stays an alias.
    #[test]
    fn record_mark_takes_the_id_positionally_or_with_id() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied()));
        for args in [
            ["record", "mark", "tap", "rec-1"].as_slice(),
            &["record", "mark", "tap", "--id", "rec-1"],
            &["record", "mark", "tap", "--device", "pixel"],
        ] {
            parse(args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        }
        for args in [
            &["record", "mark", "tap"][..],
            &["record", "mark", "tap", "rec-1", "--device", "pixel"],
            &["record", "mark", "tap", "rec-1", "--id", "rec-2"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn camera_file_sources_are_sent_as_absolute_paths() {
        let cwd = std::env::current_dir().expect("cwd");
        // `/abs/clip.mov` has no drive on Windows, so it isn't absolute there.
        let abs = std::env::temp_dir().join("clip.mov").display().to_string();
        for kind in ["image", "video"] {
            assert_eq!(camera_source(&format!("{kind}:clip.mov")), format!("{kind}:{}", cwd.join("clip.mov").display()));
            assert_eq!(camera_source(&format!("{kind}:{abs}")), format!("{kind}:{abs}"));
        }
        assert_eq!(camera_source("qr:hello"), "qr:hello");
        assert_eq!(camera_source("webcam:0"), "webcam:0");
    }

    #[test]
    fn list_groups_devices_by_runtime_with_labels() {
        let devices = json!([
            {"udid": "A", "name": "iPhone 17", "state": "Booted", "runtime_id": "rt.iOS-26-5", "device_type_id": "t", "available": true,
             "platform": "ios", "form_factor": "phone", "sub_platform": "ios"},
            {"udid": "B", "name": "iPad", "state": "Shutting Down", "runtime_id": "rt.iOS-26-5", "device_type_id": "t", "available": false,
             "platform": "ios", "form_factor": "tablet", "sub_platform": "ipados"},
            {"udid": "C", "name": "Odd", "state": "Shutdown", "runtime_id": "rt.watchOS-26-0", "device_type_id": "t", "available": true,
             "platform": "ios", "form_factor": null, "sub_platform": null},
        ]);
        assert_eq!(
            list_text(&devices).expect("devices"),
            "-- rt.iOS-26-5 --\n    iPhone 17 (A) (Booted) [iOS · Phone]\n    iPad (B) (Shutting Down) (unavailable) [iPadOS · Tablet]\n\
             -- rt.watchOS-26-0 --\n    Odd (C) (Shutdown) [iOS]\n"
        );
    }

    #[test]
    fn list_names_the_emulator_of_running_android_devices() {
        let devices = json!([
            {"udid": "p1", "name": "p1", "state": "Booted", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": "simee"},
            {"udid": "p2", "name": "p2", "state": "Booted", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": "stock"},
            {"udid": "p3", "name": "p3", "state": "Shutdown", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": null},
            {"udid": "x4", "name": "x4", "state": "Shutdown", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": null,
             "boot_blocker": "x86_64 images run in simee only on an x86_64 Linux host"},
        ]);
        let out = list_text(&devices).expect("devices");
        assert!(out.contains("p1 (p1) (Booted) [Android · Phone] (emulator: simee)\n"), "{out}");
        assert!(out.contains("(emulator: stock)\n"), "{out}");
        assert!(out.contains("p3 (p3) (Shutdown) [Android · Phone]\n"), "{out}");
        assert!(out.contains("x4 (x4) (Shutdown) [Android · Phone] (can't boot here: x86_64 images run"), "{out}");
    }

    #[test]
    fn form_factors_print_support_and_reasons() {
        let mut s = sim_api::Session::default();
        let rows = sim_api::call_method(&mut s, "form_factors", &json!({"platform": "ios"})).expect("rows");
        let out = form_factors_text(&rows);
        assert!(out.contains("watch     ios      watchOS · Watch (inputs: Touch, Digital Crown, Hardware buttons)"), "{out}");
        assert!(out.contains("foldable  ios      iOS · Foldable (inputs: Touch, Keyboard, Hardware buttons, Hinge)"), "{out}");
        assert!(!out.contains("unsupported"), "{out}");
        assert_eq!(out.lines().count(), 7);
    }

    #[test]
    fn stream_commands_refuse_to_run_without_a_server() {
        use stream_cli::Api as _;
        let missing = std::env::temp_dir().join(format!("simee-no-server-{}.sock", std::process::id()));
        for mut transport in [Transport::local(), Transport::open(&missing)] {
            let e = ServerOnly(&mut transport).call("streams", json!({})).expect_err("refused").to_string();
            assert!(e.contains("needs a running server") && e.contains("simee serve") && e.contains("WHIP DELETE"), "{e}");
            assert!(transport.local.is_none(), "nothing ran in this process");
        }
    }

    #[test]
    fn link_commands_parse() {
        // One test per few parses: a `Cmd` is large and a debug build keeps each temporary.
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["link", "Wear", "Pixel"]), Ok(Cmd::Link(ref a)) if a.devices == ["Wear", "Pixel"]));
        assert!(matches!(parse(&["link", "--link", "lnk-0123abcd"]), Ok(Cmd::Link(ref a)) if a.link.is_some()), "an id needs no devices");
        assert!(parse(&["link"]).is_err(), "devices or an id");
    }

    /// #1794: `simee scroll` takes the point and either axis (a negative one too) and sends only
    /// the axes given.
    #[test]
    fn scroll_parses_and_sends_only_the_axes_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let up = parse(&["scroll", "Pixel", "540", "1200", "--dy", "-300"]);
        assert!(matches!(up, Ok(Cmd::Scroll { x: 540.0, y: 1200.0, dy: Some(-300.0), dx: None, .. })), "scroll --dy -300");
        let both = parse(&["scroll", "Pixel", "540", "1200", "--dx", "80", "--dy", "20", "--display", "inner"]);
        assert!(matches!(both, Ok(Cmd::Scroll { dx: Some(80.0), dy: Some(20.0), ref display, .. }) if display == "inner"), "both axes");
        assert!(parse(&["scroll", "Pixel", "540"]).is_err(), "a point needs its y");
        assert_eq!(
            scroll_params("Pixel", 540.0, 1200.0, None, Some(300.0), "main"),
            json!({"device": "Pixel", "x": 540.0, "y": 1200.0, "dy": 300.0, "display": "main"})
        );
        assert_eq!(scroll_params("Pixel", 1.0, 2.0, Some(-5.0), None, "main")["dx"], json!(-5.0));
    }

    /// #1802: `simee pinch` and `simee multi-touch` parse their options and send only those given.
    #[test]
    fn pinch_and_multi_touch_parse_and_send_what_was_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Pinch { device, scale, direction, rotation, at, distance_start, distance_end, duration_ms, display }) =
            parse(&["pinch", "Pixel", "--scale", "2", "--rotation", "-45", "--at", "500", "900"])
        else {
            panic!("pinch didn't parse");
        };
        let params =
            pinch_params(&device, PinchArgs { scale, direction, rotation, at, distance_start, distance_end, duration_ms, display });
        assert_eq!(params, json!({"device": "Pixel", "display": "main", "x": 500.0, "y": 900.0, "scale": 2.0, "rotation_degrees": -45.0}));
        assert!(parse(&["pinch", "Pixel", "--at", "500"]).is_err(), "--at takes X and Y");
        assert_eq!(
            pinch_line(&json!({"distance_start": 180, "distance_end": 360, "scale": 2, "rotation_degrees": 0})),
            "180 -> 360 px apart, scale 2"
        );
        assert_eq!(
            pinch_line(&json!({"distance_start": 300, "distance_end": 150, "scale": 0.5, "rotation_degrees": -45})),
            "300 -> 150 px apart, scale 0.5, turned -45°"
        );

        let Ok(Cmd::MultiTouch { device, action, fingers, at, direction, distance, spacing, duration_ms, display }) =
            parse(&["multi-touch", "Pixel", "long-press", "--fingers", "3", "--spacing", "120", "--duration-ms", "1500"])
        else {
            panic!("multi-touch didn't parse");
        };
        let params =
            multi_touch_params(&device, MultiTouchArgs { action, fingers, at, direction, distance, spacing, duration_ms, display })
                .expect("a known action");
        assert_eq!(
            params,
            json!({"device": "Pixel", "action": "long_press", "display": "main", "fingers": 3, "finger_spacing": 120.0, "duration_ms": 1500})
        );
        assert!(matches!(
            parse(&["multi-touch", "Pixel", "swipe", "--direction", "up", "--distance", "400"]),
            Ok(Cmd::MultiTouch { ref direction, distance: Some(400.0), .. }) if direction.as_deref() == Some("up")
        ));
        assert!(parse(&["multi-touch", "Pixel"]).is_err(), "an action is required");
    }

    /// #1807: an unknown multi-touch action is refused before any call, naming the CLI's
    /// spellings (`long-press`), not the API's.
    #[test]
    fn multi_touch_refuses_an_unknown_action_in_the_cli_spelling() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::MultiTouch { device, action, fingers, at, direction, distance, spacing, duration_ms, display }) =
            parse(&["multi-touch", "Pixel", "pinch"])
        else {
            panic!("multi-touch didn't parse");
        };
        let err = multi_touch_params(&device, MultiTouchArgs { action, fingers, at, direction, distance, spacing, duration_ms, display })
            .expect_err("pinch isn't a multi-touch action")
            .to_string();
        assert!(err.contains("`pinch`") && err.contains("long-press"), "{err}");
        assert!(!err.contains("long_press"), "names the API's spelling: {err}");
        assert_eq!(multi_touch_action("long_press").expect("the API's spelling still works"), "long_press");
    }

    /// #1809: the CLI accepts every action the API's parser does, AutoMobile's `longPress` included.
    #[test]
    fn multi_touch_accepts_the_api_parsers_actions() {
        assert_eq!(multi_touch_action("longPress").expect("AutoMobile's spelling"), "longPress");
        assert_eq!(multi_touch_action("long-press").expect("the CLI's spelling"), "long_press");
        assert_eq!(multi_touch_action("tap").expect("tap"), "tap");
        assert_eq!(multi_touch_action("swipe").expect("swipe"), "swipe");
        let err = multi_touch_action("long-pres").expect_err("a typo is refused").to_string();
        assert!(err.contains("`long-pres`") && err.contains("long-press"), "{err}");
    }

    /// #2437: `simee key` sends a number as a HID usage, a name or `--keycode` as an Android keycode.
    #[test]
    fn key_sends_a_usage_or_an_android_keycode() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let params = |args: &[&str]| match parse(args) {
            Ok(Cmd::Key { device, key, keycode, modifiers, long_press, hold, backend }) => {
                key_params(&device, &key, keycode, &modifiers, long_press, hold, backend.as_deref())
            }
            _ => panic!("{args:?} didn't parse"),
        };
        assert_eq!(params(&["key", "iPhone", "40"]), json!({"device": "iPhone", "usage": 40}));
        assert_eq!(
            params(&["key", "Pixel", "26", "--keycode", "--long-press"]),
            json!({"device": "Pixel", "android_keycode": 26, "long_press": true})
        );
        assert_eq!(
            params(&["key", "Pixel", "C", "--modifier", "CTRL", "--hold", "200", "--backend", "stock"]),
            json!({"device": "Pixel", "android_keycode": "C", "modifiers": ["CTRL"], "hold_ms": 200, "backend": "stock"})
        );
        assert_eq!(params(&["key", "Pixel", "META+A"]), json!({"device": "Pixel", "android_keycode": "META+A"}));
    }

    /// #2445: `simee connectivity` sends only the toggles given.
    #[test]
    fn connectivity_sends_the_toggles_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let params = |args: &[&str]| match parse(args) {
            Ok(Cmd::Connectivity { device, wifi, data, bluetooth, nfc, airplane, location, backend }) => {
                connectivity_params(&device, [wifi, data, bluetooth, nfc, airplane, location], backend.as_deref())
            }
            _ => panic!("{args:?} didn't parse"),
        };
        assert_eq!(params(&["connectivity", "Pixel"]), json!({"device": "Pixel"}));
        assert_eq!(
            params(&["connectivity", "Pixel", "--wifi", "false", "--airplane", "true", "--backend", "stock"]),
            json!({"device": "Pixel", "wifi": false, "airplane": true, "backend": "stock"})
        );
        assert!(parse(&["connectivity", "Pixel", "--wifi", "maybe"]).is_err());
    }

    #[test]
    fn jobs_and_alarms_send_what_is_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let jobs = |args: &[&str]| match parse(args) {
            Ok(Cmd::Jobs { device, bundle_id, run, force, backend }) => {
                work_params(&device, bundle_id.as_deref(), run, force, backend.as_deref())
            }
            _ => panic!("{args:?} didn't parse"),
        };
        assert_eq!(jobs(&["jobs", "Pixel"]), json!({"device": "Pixel"}));
        assert_eq!(
            jobs(&["jobs", "Pixel", "--bundle-id", "com.example.app", "--run", "7", "--force", "--backend", "stock"]),
            json!({"device": "Pixel", "bundle_id": "com.example.app", "run": 7, "force": true, "backend": "stock"})
        );
        assert!(matches!(parse(&["alarms", "Pixel", "--bundle-id", "com.example.app"]), Ok(Cmd::Alarms { .. })));
        assert!(parse(&["jobs", "Pixel", "--run", "seven"]).is_err());
    }

    /// #2484: `simee display-profile` and `simee rotate --lock` send only what was given.
    #[test]
    fn transfers_send_the_side_each_flag_names() {
        assert_eq!(
            transfer_params("d", "device_path", "/sdcard/a", "a", false, None),
            json!({"device": "d", "device_path": "/sdcard/a", "host_path": absolute("a")})
        );
        assert!(std::path::Path::new(&absolute("a")).is_absolute());
        assert_eq!(
            transfer_params("d", "bundle_id", "com.a", "out", true, Some("stock")),
            json!({"device": "d", "bundle_id": "com.a", "host_path": absolute("out"), "apks": true, "backend": "stock"})
        );
        assert!(matches!(
            Cli::try_parse_from(["simee", "pull-file", "d", "com.a", "out", "--apks"]).map(|c| c.command),
            Ok(Cmd::PullFile { apks: true, .. })
        ));
    }

    #[test]
    fn display_profile_and_rotate_send_only_what_was_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        match parse(&["display-profile", "Pixel", "--cutout", "hole", "--force-dark", "true", "--backend", "stock"]) {
            Ok(Cmd::DisplayProfile { device, cutout, nav_mode, oem, force_dark, backend }) => assert_eq!(
                display_profile_params(&device, [("cutout", cutout), ("nav_mode", nav_mode), ("oem", oem)], force_dark, backend.as_deref()),
                json!({"device": "Pixel", "cutout": "hole", "force_dark": true, "backend": "stock"})
            ),
            _ => panic!("display-profile didn't parse"),
        }
        match parse(&["display-profile", "Pixel", "--oem", "samsung-oneui"]) {
            Ok(Cmd::DisplayProfile { oem, .. }) => assert_eq!(oem.as_deref(), Some("samsung-oneui")),
            _ => panic!("--oem didn't parse"),
        }
        assert_eq!(rotate_params("Pixel", None, None, None), json!({"device": "Pixel"}));
        assert_eq!(rotate_params("Pixel", None, Some(true), Some(1)), json!({"device": "Pixel", "lock": true, "user_rotation": 1}));
        match parse(&["rotate", "Pixel", "--lock", "true", "--user-rotation", "3"]) {
            Ok(Cmd::Rotate { lock, user_rotation, .. }) => assert_eq!((lock, user_rotation), (Some(true), Some(3))),
            _ => panic!("rotate --lock didn't parse"),
        }
        assert!(parse(&["rotate", "Pixel", "--user-rotation", "x"]).is_err());
    }

    /// #2450: `simee wake-and-unlock` sends only what was given, the PIN as a string.
    #[test]
    fn a_pin_from_stdin_is_its_first_line() {
        assert_eq!(pin_from(&mut &b"4821\n0000\n"[..]).expect("pin"), "4821");
        assert_eq!(pin_from(&mut &b"0123\r\n"[..]).expect("pin"), "0123");
        assert!(pin_from(&mut &b""[..]).is_err());
    }

    #[test]
    fn wake_and_unlock_sends_only_what_was_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        match parse(&["wake-and-unlock", "Pixel", "--pin", "0482", "--timeout", "9", "--backend", "stock"]) {
            Ok(Cmd::WakeAndUnlock { device, pin, timeout, backend }) => assert_eq!(
                wake_and_unlock_params(&device, pin, timeout, backend),
                json!({"device": "Pixel", "pin": "0482", "timeout_s": 9, "backend": "stock"})
            ),
            _ => panic!("wake-and-unlock didn't parse"),
        }
        match parse(&["wake-and-unlock", "booted"]) {
            Ok(Cmd::WakeAndUnlock { device, pin, timeout, backend }) => {
                assert_eq!(wake_and_unlock_params(&device, pin, timeout, backend), json!({"device": "booted"}))
            }
            _ => panic!("wake-and-unlock didn't parse"),
        }
    }

    /// #2473: `simee screen-lock` sends only what was given.
    #[test]
    fn screen_lock_sends_only_what_was_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        match parse(&["screen-lock", "Pixel", "--pin", "4821", "--old", "1111", "--backend", "stock"]) {
            Ok(Cmd::ScreenLock { device, pin, password, none, old, backend }) => assert_eq!(
                screen_lock_params(&device, [("pin", pin), ("password", password), ("old", old)], none, backend.as_deref()),
                json!({"device": "Pixel", "pin": "4821", "old": "1111", "backend": "stock"})
            ),
            _ => panic!("screen-lock didn't parse"),
        }
        match parse(&["screen-lock", "Pixel", "--none"]) {
            Ok(Cmd::ScreenLock { none, .. }) => assert!(none),
            _ => panic!("--none didn't parse"),
        }
    }

    /// #1807: `simee launch --malloc-stack-logging` sends the `launch` method's flag, and only when given.
    #[test]
    fn launch_sends_malloc_stack_logging_only_when_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging, .. }) =
            parse(&["launch", "Pixel", "com.example", "--malloc-stack-logging"])
        else {
            panic!("launch --malloc-stack-logging didn't parse");
        };
        assert_eq!(
            launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging),
            json!({"device": "Pixel", "bundle_id": "com.example", "malloc_stack_logging": true})
        );
        let Ok(Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging, .. }) = parse(&["launch", "Pixel", "com.example"]) else {
            panic!("launch didn't parse");
        };
        assert_eq!(
            launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging),
            json!({"device": "Pixel", "bundle_id": "com.example"})
        );
    }

    #[test]
    fn launch_sends_its_android_parts_only_when_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Launch { activity, wait_foreground, extras, flags, user, backend, .. }) = parse(&[
            "launch",
            "Pixel",
            "com.example",
            "--activity",
            ".Main",
            "--wait-foreground",
            "--extras",
            r#"{"k": "v", "n": 3}"#,
            "--flag",
            "FLAG_ACTIVITY_CLEAR_TOP",
            "--flag",
            "0x1",
            "--user",
            "0",
            "--backend",
            "stock",
        ]) else {
            panic!("launch didn't parse");
        };
        let a = LaunchAndroid {
            activity: activity.as_deref(),
            wait_foreground,
            extras: extras.as_deref(),
            flags: &flags,
            user: user.as_deref(),
            backend: backend.as_deref(),
        };
        assert_eq!(
            launch_intent_params(&a).expect("params"),
            [
                ("activity", json!(".Main")),
                ("wait_foreground", json!(true)),
                ("extras", json!({"k": "v", "n": 3})),
                ("flags", json!(["FLAG_ACTIVITY_CLEAR_TOP", "0x1"])),
                ("user", json!("0")),
                ("backend", json!("stock")),
            ]
        );
        assert!(launch_intent_params(&LaunchAndroid::default()).expect("none").is_empty());
        let bad = LaunchAndroid { extras: Some("{k"), ..LaunchAndroid::default() };
        assert!(launch_intent_params(&bad).expect_err("not JSON").contains("--extras"));
    }

    /// #1802: `simee drag-path` takes X Y pairs, at least two points, and gives every segment
    /// after the first point `--segment-ms`.
    #[test]
    fn drag_path_parses_pairs_into_points() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::DragPath { device, points, segment_ms, hold_ms, release_hold_ms, display }) =
            parse(&["drag-path", "Pixel", "100", "200", "300", "400", "500", "-1", "--segment-ms", "150", "--hold-ms", "600"])
        else {
            panic!("drag-path didn't parse");
        };
        assert_eq!(points, [100.0, 200.0, 300.0, 400.0, 500.0, -1.0]);
        assert_eq!(
            drag_path_params(&device, &points, segment_ms, hold_ms, release_hold_ms, &display).expect("pairs"),
            json!({"device": "Pixel", "display": "main", "hold_ms": 600, "points": [
                {"x": 100.0, "y": 200.0},
                {"x": 300.0, "y": 400.0, "duration_ms": 150},
                {"x": 500.0, "y": -1.0, "duration_ms": 150},
            ]})
        );
        assert_eq!(
            drag_path_params("Pixel", &[1.0, 2.0, 3.0, 4.0], None, None, None, "main").expect("pairs")["points"][1],
            json!({"x": 3.0, "y": 4.0})
        );
        let odd = drag_path_params("Pixel", &[1.0, 2.0, 3.0, 4.0, 5.0], None, None, None, "main").expect_err("odd");
        assert!(odd.to_string().contains("X Y pairs"), "{odd}");
        assert!(parse(&["drag-path", "Pixel", "1", "2"]).is_err(), "one point isn't a path");
    }

    /// #1804: `pinch`, `multi-touch` and `drag-path` name an iPhone Duo's screen with
    /// `--display`, as `scroll` and `swipe` do, and send it.
    #[test]
    fn gestures_take_display() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Pinch { device, scale, direction, rotation, at, distance_start, distance_end, duration_ms, display }) =
            parse(&["pinch", "Duo", "--scale", "0.5", "--display", "inner"])
        else {
            panic!("pinch --display didn't parse");
        };
        let params =
            pinch_params(&device, PinchArgs { scale, direction, rotation, at, distance_start, distance_end, duration_ms, display });
        assert_eq!(params["display"], "inner");

        let Ok(Cmd::MultiTouch { device, action, fingers, at, direction, distance, spacing, duration_ms, display }) =
            parse(&["multi-touch", "Duo", "tap", "--display", "outer"])
        else {
            panic!("multi-touch --display didn't parse");
        };
        let params =
            multi_touch_params(&device, MultiTouchArgs { action, fingers, at, direction, distance, spacing, duration_ms, display })
                .expect("a known action");
        assert_eq!(params["display"], "outer");

        let Ok(Cmd::DragPath { device, points, segment_ms, hold_ms, release_hold_ms, display }) =
            parse(&["drag-path", "Duo", "1", "2", "3", "4", "--display", "inner"])
        else {
            panic!("drag-path --display didn't parse");
        };
        assert_eq!(display, "inner", "--display after the points isn't taken as a coordinate");
        let params = drag_path_params(&device, &points, segment_ms, hold_ms, release_hold_ms, &display).expect("pairs");
        assert_eq!(params["display"], "inner");
    }

    /// #1176: `simee drag-and-drop` takes the press and the target, phase times and `--display`.
    #[test]
    fn drag_and_drop_parses() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::DragAndDrop { device, from_x, from_y, to_x, to_y, hold_ms, duration_ms, release_hold_ms, display, icon_drags }) =
            parse(&["drag-and-drop", "Pixel", "100", "200", "100", "-5", "--hold-ms", "800", "--display", "inner"])
        else {
            panic!("drag-and-drop didn't parse");
        };
        assert_eq!((device.as_str(), from_x, from_y, to_x, to_y), ("Pixel", 100.0, 200.0, 100.0, -5.0));
        assert_eq!((hold_ms, duration_ms, release_hold_ms, display.as_str(), icon_drags), (Some(800), None, None, "inner", None));
        // #1841: iOS 27.2's home-screen icons drag with the shim in.
        let Ok(Cmd::DragAndDrop { icon_drags, .. }) = parse(&["drag-and-drop", "iPhone", "1", "2", "3", "4", "--icon-drags", "true"])
        else {
            panic!("--icon-drags didn't parse");
        };
        assert_eq!(icon_drags, Some(true));
        assert!(parse(&["drag-and-drop", "Pixel", "1", "2", "3"]).is_err(), "a target needs its Y");
    }

    #[test]
    fn scene_points_parse() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let tap = parse(&["scene", "tap", "Pixel", "--x", "612.5", "--y", "-3", "--width", "640"]);
        assert!(
            matches!(tap, Ok(Cmd::Scene { action: SceneAction::Tap, x: Some(612.5), y: Some(-3.0), width: Some(640), .. })),
            "a point of the picture, a negative one too (the API says it is outside)"
        );
        assert!(matches!(parse(&["scene", "locate", "Pixel"]), Ok(Cmd::Scene { action: SceneAction::Locate, x: None, .. })));
    }

    #[test]
    fn the_other_link_commands_parse() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["unlink", "--device", "Wear"]), Ok(Cmd::Unlink(ref a)) if a.device.is_some()));
        assert!(matches!(parse(&["links", "--state", "broken", "--json"]), Ok(Cmd::Links(ref a)) if a.json));
        assert!(matches!(parse(&["link-status", "lnk-0123abcd"]), Ok(Cmd::LinkStatus(ref a)) if a.link.is_some()));
    }

    #[test]
    fn a_link_prints_on_one_line() {
        assert_eq!(
            link_ports(&["xr=8080".into(), "xr=9000".into(), "pixel=5000".into()]).expect("ports"),
            json!({"xr": [8080, 9000], "pixel": [5000]})
        );
        assert!(link_ports(&["xr".into()]).is_err() && link_ports(&["xr=70000".into()]).is_err());

        let pending = json!({"id": "lnk-0123abcd", "kind": "watch-phone", "state": "pending", "reason": "waiting for consent",
            "needs": "consent on Pixel", "members": [{"role": "phone", "name": "Pixel", "device": "Pixel"}, {"role": "watch", "name": null, "device": "Wear"}]});
        let mut out = Vec::new();
        link_row(&mut out, &pending).expect("row");
        assert_eq!(
            String::from_utf8(out).expect("text"),
            "lnk-0123abcd watch-phone pending (phone Pixel, watch Wear): waiting for consent [needs: consent on Pixel]\n"
        );
        let mut out = Vec::new();
        link_row(&mut out, &json!({"id": "x", "kind": "network", "state": "active", "reason": "both run", "needs": null, "members": []}))
            .expect("row");
        assert_eq!(String::from_utf8(out).expect("text"), "x network active ()\n");
    }

    #[test]
    fn foreground_prints_the_known_fields_in_order() {
        let r = json!({"bundle_id": "com.android.settings", "pid": 1234, "activity": "com.android.settings.Settings", "task_id": 12,
            "user": 0, "screen_on": true, "locked": false, "keyguard_showing": null, "rotation": 90, "app_switcher": null,
            "backend_used": "stock"});
        let mut out = Vec::new();
        write_foreground(&r, &mut out).expect("write");
        assert_eq!(
            String::from_utf8(out).expect("text"),
            "bundle_id: com.android.settings\npid: 1234\nactivity: com.android.settings.Settings\ntask_id: 12\nuser: 0\n\
             screen_on: true\nlocked: false\nrotation: 90\nbackend_used: stock\n"
        );
    }

    #[test]
    fn numbers_print_like_f64() {
        assert_eq!(format!("{}x{} @{}x", number(&json!(1206.0)), number(&json!(2622)), number(&json!(3.0))), "1206x2622 @3x");
    }

    #[test]
    fn every_command_names_a_real_method() {
        for m in ["devices", "runtimes", "device_types", "create", "delete", "boot", "shutdown", "erase", "screenshot", "tap", "swipe"] {
            assert!(sim_api::METHODS.iter().any(|(name, ..)| *name == m), "{m}");
        }
        for m in [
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
            "app_info",
            "app_state",
            "wait_for_app_state",
            "background_app",
            "crash_app",
            "appearance",
        ] {
            assert!(sim_api::METHODS.iter().any(|(name, ..)| *name == m), "{m}");
        }
        for m in [
            "location",
            "privacy",
            "settings",
            "tasks",
            "window_mode",
            "wear",
            "users",
            "widgets",
            "getprop",
            "system",
            "clock",
            "content",
            "ime",
            "app_compat",
            "app_ops",
            "notification_policy",
            "notifications",
            "notification_post",
            "memory_warning",
            "repair_input",
            "foreground",
            "exec",
            "rotate",
            "fold",
            "rotary",
            "console",
            "watch_gesture",
            "remote_swipe",
            "carplay",
            "xr",
            "vision",
            "vehicle",
            "touchpad",
            "stylus",
            "boot_many",
            "settle",
            "frames",
            "profile",
            "clone",
            "export",
            "import",
            "app_export",
            "app_import",
            "ui_updates",
            "certs",
            "cert_install",
            "cert_remove",
            "inspect_ca",
            "link",
            "unlink",
            "links",
            "link_status",
        ] {
            assert!(sim_api::METHODS.iter().any(|(name, ..)| *name == m), "{m}");
        }
    }

    #[test]
    fn vision_words_become_the_methods_params_and_the_head_one_line() {
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let p = vision_params("V", &words("look -30 5")).expect("look");
        assert_eq!(p, json!({"device": "V", "action": "look", "yaw": -30.0, "pitch": 5.0}));
        let p = vision_params("V", &words("pinch 1920 1210")).expect("pinch");
        assert_eq!(p, json!({"device": "V", "action": "pinch", "x": 1920.0, "y": 1210.0, "phase": "click"}));
        assert_eq!(vision_params("V", &words("recenter")).expect("recenter"), json!({"device": "V", "action": "recenter"}));
        assert!(vision_params("V", &words("spin 3")).is_err());
        let head = json!({"yaw": 30.0, "pitch": -0.5, "position": [0.0, 0.1234567, -1.0], "pinching": false});
        assert_eq!(vision_line(&head), "yaw 30  pitch -0.5  position 0 0.123 -1");
        let held = json!({"yaw": 0.0, "pitch": 0.0, "position": [0.0, 0.0, 0.0], "pinching": true});
        assert!(vision_line(&held).ends_with("  pinching"));
    }

    #[test]
    fn frames_lines_say_idle_for_a_still_screen() {
        let moving =
            json!({"fps": 59.8, "idle": false, "long": 2, "jank": "some", "window_s": 5.0, "interval_p95_ms": 17.24, "frames": 299});
        assert_eq!(frames_line(&moving), "59.8 fps  long=2 (some) over 5 s  p95=17.2 ms  frames=299");
        let still = json!({"fps": 0.0, "idle": true, "long": 0, "jank": "none", "window_s": 5.0, "interval_p95_ms": null, "frames": 0});
        assert_eq!(frames_line(&still), "idle  long=0 (none) over 5 s  p95=-  frames=0");
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(
            matches!(parse(&["frames", "a", "--watch", "--window", "2"]), Ok(Cmd::Frames { watch: true, window: Some(w), .. }) if w == 2.0)
        );
    }

    #[test]
    fn ui_updates_sends_what_was_given_and_prints_nulls_as_dashes() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::UiUpdates(UiUpdatesArgs { device, app, source, duration, top, mapping, json })) =
            parse(&["ui-updates", "Pixel", "com.example.app", "--source", "trace", "--duration", "2.5"])
        else {
            panic!("ui-updates parses");
        };
        assert!(!json);
        assert_eq!(
            ui_updates_params(&device, &app, source, duration, top, mapping),
            json!({"device": "Pixel", "app": "com.example.app", "source": "trace", "duration_s": 2.5})
        );
        assert_eq!(ui_updates_params("d", "a", None, None, Some(3), None), json!({"device": "d", "app": "a", "top": 3}));
        let trace = json!({
            "app": "com.example.app", "source": "trace", "duration_ms": 2500, "exact": true, "frames": 150, "passes": 140,
            "updates": 210, "skips": null, "update_ms": 41.5, "truncated": 4, "record": "r-1",
            "nodes": [{"name": "Counter", "file": "Main.kt", "line": 12, "updates": 140, "skips": null, "total_ms": 30.25}],
        });
        assert_eq!(
            ui_updates_lines(&trace),
            [
                "com.example.app trace over 2500 ms: frames=150 passes=140 updates=210 skips=- update_ms=41.5",
                "     140 updates       - skips      30.25 ms  Counter (Main.kt:12)",
                "  ... 4 more",
                "record=r-1",
            ]
        );
        let inspector = json!({
            "app": "a", "source": "inspector", "duration_ms": 5000, "exact": false, "frames": null, "passes": null, "updates": 0,
            "skips": 0, "update_ms": null, "truncated": 0, "record": null, "nodes": [],
        });
        assert_eq!(ui_updates_lines(&inspector), ["a inspector over 5000 ms: frames=- passes=- updates=0 skips=0 update_ms=- (not exact)"]);
    }

    #[test]
    fn fold_takes_a_posture_or_an_angle_and_continuous() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(
            parse(&["fold", "duo", "--angle", "30", "--continuous"]),
            Ok(Cmd::Fold { posture: None, angle: Some(30.0), continuous: true, .. })
        ));
        assert!(matches!(parse(&["fold", "duo", "--angle", "-5"]), Ok(Cmd::Fold { angle: Some(-5.0), continuous: false, .. })));
        assert!(matches!(parse(&["fold", "duo", "half-opened"]), Ok(Cmd::Fold { posture: Some(_), angle: None, .. })), "as before");
        assert!(parse(&["fold", "duo"]).is_err(), "a posture or an angle");
        assert!(parse(&["fold", "duo", "closed", "--angle", "30"]).is_err(), "not both");
    }

    #[test]
    fn fold_answers_print_what_the_emulator_said() {
        let simee = json!({"angle": 0.0, "posture": "closed", "folded": true, "width": 1080, "height": 2092});
        assert_eq!(fold_line(&simee), "closed (0.0°), folded, 1080x2092");
        // The stock emulator doesn't report the hinge: what was asked.
        assert_eq!(fold_line(&json!({"folded": true})), "folded", "not `null (null°)`");
        assert_eq!(fold_line(&json!({"folded": false})), "unfolded");
        assert_eq!(fold_line(&json!({"angle": 180.0, "posture": "opened"})), "opened (180.0°)");
        // An iPhone Duo names the screen in use.
        let duo = json!({"angle": 180.0, "posture": "opened", "folded": false, "display": "inner", "width": 2007, "height": 2853});
        assert_eq!(fold_line(&duo), "opened (180.0°), unfolded, inner 2007x2853");
        // A continuous fold: the whole degrees sent and their posture.
        assert_eq!(fold_line(&json!({"angle": 30, "target": 30.0, "posture": "half-opened", "continuous": true})), "half-opened (30°)");
    }

    #[test]
    fn xr_words_become_method_parameters() {
        let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(
            xr_params("headset", &words("rotate 0 -0.5 0")).expect("rotate"),
            json!({"device": "headset", "action": "rotate", "x": 0.0, "y": -0.5, "z": 0.0})
        );
        assert_eq!(
            xr_params("headset", &words("options night 0.25")).expect("options"),
            json!({"device": "headset", "action": "options", "environment": "night", "passthrough": 0.25})
        );
        assert!(xr_params("headset", &words("fly")).expect_err("unknown").to_string().starts_with("usage: xr recenter"));
    }

    /// An SDK with a phone image and an AVD home under a fresh temp dir; a session for it.
    fn android_root(tag: &str) -> std::path::PathBuf {
        let root = std::path::PathBuf::from("/tmp").join(format!("simee-cli-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        root
    }

    fn android_session(root: &std::path::Path) -> sim_api::Session {
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        sim_api::Session::with_android(android)
    }

    /// A command's stdout, stderr and error, run through `transport`.
    fn outputs(transport: &mut Transport, args: &[&str]) -> (String, String, Option<String>) {
        let cli = Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).expect("arguments");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = run(cli.command, transport, &mut out, &mut err);
        (String::from_utf8(out).expect("utf-8"), String::from_utf8(err).expect("utf-8"), result.err().map(|e| e.to_string()))
    }

    /// #1567: `finish --body` lists a body's colors with no device, `--bodies` the types it takes,
    /// and an unknown type says where to find them; a finish still needs a device.
    #[test]
    fn finish_lists_a_body_and_the_bodies_without_a_device() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(parse(&["finish"]).is_err(), "a device, a body or the bodies");
        assert!(matches!(parse(&["finish", "--body", "pixel_9"]), Ok(Cmd::Finish { device: None, .. })));
        assert!(matches!(parse(&["finish", "Pixel", "peony"]), Ok(Cmd::Finish { device: Some(_), finish: Some(_), .. })));
        assert!(parse(&["finish", "Pixel", "--bodies"]).is_err(), "--bodies names no device");
        assert!(parse(&["finish", "--platform", "ios"]).is_err(), "--platform narrows --bodies");
        assert_eq!(
            finish_params(None, None, None, true, Some("ios".into()), Some("watch".into())),
            json!({"bodies": true, "platform": "ios", "form_factor": "watch"})
        );
        assert_eq!(
            finish_params(Some("P".into()), Some("peony".into()), None, false, None, None),
            json!({"device": "P", "finish": "peony"})
        );

        let root = android_root("finish");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let (out, _, e) = outputs(&mut local, &["finish", "--body", "iPhone-17-Pro"]);
        assert_eq!(e, None);
        assert!(out.starts_with("iPhone-17-Pro (") && out.contains("\n  cosmic-orange (Cosmic Orange) #"), "{out}");
        let (out, _, e) = outputs(&mut local, &["finish", "--bodies", "--platform", "android", "--form-factor", "phone"]);
        assert_eq!(e, None);
        assert!(out.lines().any(|l| l.starts_with("pixel_9\tandroid\tphone\t")), "{out}");
        assert!(out.lines().all(|l| l.contains("\tandroid\tphone\t")), "{out}");
        let (_, _, e) = outputs(&mut local, &["finish", "--body", "iphone-17-pro"]);
        let e = e.expect("unknown");
        assert!(e.contains("nearest: `iPhone-17-Pro`") && e.contains("simee finish --bodies"), "{e}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// `create --created-by` tags the device for `reclaim --created-by` (#1495); a bad tag
    /// creates nothing.
    #[test]
    fn create_tags_the_device_it_makes() {
        let root = android_root("created-by");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        let made = outputs(&mut local, &["create", "scratch", "--platform", "android", "--system-image", image, "--created-by", "lane"]);
        assert_eq!((made.0.as_str(), made.2), ("scratch\n", None));
        let config = std::fs::read_to_string(root.join("avd/scratch.avd/config.ini")).expect("config");
        assert!(config.lines().any(|l| l == "simee.created_by=lane"), "{config}");
        let bad = outputs(&mut local, &["create", "bad", "--platform", "android", "--system-image", image, "--created-by", "Lane"]);
        assert!(bad.2.as_deref().is_some_and(|e| e.contains("isn't a tag")), "{bad:?}");
        assert!(!root.join("avd/bad.avd").exists());
        std::fs::remove_dir_all(root).ok();
    }

    /// `clone --created-by` tags the copy as `create --created-by` does (#1495); a bad tag
    /// clones nothing.
    #[test]
    fn clone_tags_the_copy_it_makes() {
        let root = android_root("clone-created-by");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "golden", "--platform", "android", "--system-image", image]).2, None);
        let state = emu_avd::state_dir(&root.join("avd/golden.avd"));
        std::fs::create_dir_all(&state).expect("state dir");
        std::fs::write(state.join("userdata.img"), [0u8; 16]).expect("user data");
        let made = outputs(&mut local, &["clone", "golden", "copy", "--created-by", "lane"]);
        assert_eq!((made.0.as_str(), made.2), ("copy\n", None));
        let config = std::fs::read_to_string(root.join("avd/copy.avd/config.ini")).expect("config");
        assert!(config.lines().any(|l| l == "simee.created_by=lane"), "{config}");
        let bad = outputs(&mut local, &["clone", "golden", "bad", "--created-by", "Lane"]);
        assert!(bad.2.as_deref().is_some_and(|e| e.contains("isn't a tag")), "{bad:?}");
        assert!(!root.join("avd/bad.avd").exists());
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_server_and_this_process_print_the_same_bytes() {
        let root = android_root("forward");
        let socket = root.join("api.sock");
        let server_root = root.clone();
        sim_api::serve_in_background_with(socket.clone(), move || android_session(&server_root)).expect("serve");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let mut server = Transport::open(&socket);
        assert!(server.connected(), "a listening server of this build is used");
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "pixel", "--platform", "android", "--system-image", image]).0, "pixel\n");
        assert_eq!(
            outputs(&mut server, &["create", "fold", "--platform", "android", "--system-image", image, "--form-factor", "foldable"]).0,
            "fold\n"
        );
        for args in [
            &["list", "--platform", "android"][..],
            &["list", "--platform", "android", "--json"],
            &["list", "--platform", "android", "--form-factor", "foldable", "--booted"],
            &["form-factors"],
            &["form-factors", "--json", "--platform", "android"],
            &["tap", "fold", "10", "20"],
            &["screenshot", "pixel", "shot.png"],
            &["fold", "pixel", "closed"],
            &["fold", "fold", "ajar"],
            &["console", "fold", "ping"],
            &["vehicle", "pixel"],
        ] {
            let (here, there) = (outputs(&mut local, args), outputs(&mut server, args));
            assert_eq!(here, there, "simee {args:?}");
        }
        let listed = outputs(&mut server, &["list", "--platform", "android"]).0;
        assert!(listed.contains("    fold (fold) (Shutdown) [Android · Foldable]\n"), "{listed}");
        drop(server);
        std::fs::remove_file(&socket).ok();
        assert!(!Transport::open(&socket).connected(), "no server: this process");
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    /// A command's stdout as bytes (a PNG isn't UTF-8) and its error, run through `transport`.
    fn output_bytes(transport: &mut Transport, args: &[&str]) -> (Vec<u8>, Option<String>) {
        let cli = Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).expect("arguments");
        let mut out = Vec::new();
        let result = run(cli.command, transport, &mut out, &mut Vec::new());
        (out, result.err().map(|e| e.to_string()))
    }

    #[cfg(unix)]
    #[test]
    fn a_screenshot_to_stdout_is_the_png_here_and_on_a_server() {
        let root = android_root("stdout");
        let socket = root.join("api.sock");
        let server_root = root.clone();
        sim_api::serve_in_background_with(socket.clone(), move || android_session(&server_root)).expect("serve");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "pixel", "--platform", "android", "--system-image", image]).0, "pixel\n");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        let _emulator = sim_android::testing::fake_emulator(&android, "pixel");
        let file = root.join("shot.png");
        assert_eq!(outputs(&mut local, &["screenshot", "pixel", file.to_str().expect("path")]), (String::new(), String::new(), None));
        let png = std::fs::read(&file).expect("the file");
        assert!(png.starts_with(b"\x89PNG"), "{png:?}");
        let mut server = Transport::open(&socket);
        assert_eq!(output_bytes(&mut local, &["screenshot", "pixel", "-"]), (png.clone(), None), "in this process");
        assert_eq!(output_bytes(&mut server, &["screenshot", "pixel", "-"]), (png.clone(), None), "on the server");
        assert!(server.server.is_some(), "it was forwarded");
        // A file is still written by whichever process runs the method, the server here.
        std::fs::remove_file(&file).ok();
        assert_eq!(output_bytes(&mut server, &["screenshot", "pixel", file.to_str().expect("path")]), (Vec::new(), None));
        assert_eq!(std::fs::read(&file).ok(), Some(png.clone()));
        // Scaled and as JPEG (#200), here and on the server; a .jpg path is JPEG by itself.
        let (full_w, _) = sim_core::frame::png_size(&png).expect("size");
        for transport in [&mut local, &mut server] {
            let (jpeg, failed) = output_bytes(transport, &["screenshot", "pixel", "-", "--format", "jpeg", "--quality", "50"]);
            assert_eq!(failed, None);
            assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]), "{jpeg:?}");
            let (small, failed) = output_bytes(transport, &["screenshot", "pixel", "-", "--max-size", "1"]);
            assert_eq!(failed, None);
            assert_eq!(sim_core::frame::png_size(&small).map(|(w, h)| w.max(h)), Some(1), "full width {full_w}");
        }
        let jpg = root.join("shot.JPG");
        assert_eq!(output_bytes(&mut server, &["screenshot", "pixel", jpg.to_str().expect("path")]), (Vec::new(), None));
        assert!(std::fs::read(&jpg).expect("written").starts_with(&[0xff, 0xd8, 0xff]));
        let (_, failed) = output_bytes(&mut local, &["screenshot", "pixel", "-", "--format", "webp"]);
        assert!(failed.expect("refused").contains("WebP"));
        // A format that disagrees with the extension is written as asked, with a note (#801);
        // one that agrees, or a path without an image extension, says nothing.
        let png_path = root.join("odd.png");
        let shown = png_path.display();
        for transport in [&mut local, &mut server] {
            let (out, note, failed) = outputs(transport, &["screenshot", "pixel", png_path.to_str().expect("path"), "--format", "jpeg"]);
            assert_eq!((out.as_str(), note, failed), ("", format!("simee: writing JPEG to {shown}, whose extension says PNG\n"), None));
            assert!(std::fs::read(&png_path).expect("written").starts_with(&[0xff, 0xd8, 0xff]));
            let (_, note, _) = outputs(transport, &["screenshot", "pixel", jpg.to_str().expect("path"), "--format", "png"]);
            assert!(note.contains("writing PNG to") && note.contains("whose extension says JPEG"), "{note}");
            assert_eq!(outputs(transport, &["screenshot", "pixel", jpg.to_str().expect("path")]).1, "", "a .jpg is JPEG by itself");
        }
        // A path whose directory is missing is named, here and on the server (#801).
        let missing = root.join("no-such-dir").join("e.png");
        for transport in [&mut local, &mut server] {
            let failed = outputs(transport, &["screenshot", "pixel", missing.to_str().expect("path")]).2.expect("refused");
            let dir = missing.parent().expect("dir").display();
            assert!(failed.contains(&format!("can't write {}: its directory {dir} doesn't exist", missing.display())), "{failed}");
        }
        std::fs::remove_file(&socket).ok();
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_socket_falls_back_to_this_process() {
        let root = android_root("stale");
        let socket = root.join("api.sock");
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
        assert!(socket.exists(), "the socket file outlives its listener");
        let start = std::time::Instant::now();
        assert!(!Transport::open(&socket).connected());
        assert!(start.elapsed() < Duration::from_secs(1), "no wait on a stale socket");
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_required_server_that_cant_be_used_fails_the_command_with_why() {
        let root = android_root("require");
        let socket = root.join("api.sock");
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
        let mut transport = Transport { require: true, ..Transport::open(&socket) };
        let (out, _, err) = outputs(&mut transport, &["form-factors"]);
        assert_eq!(out, "", "nothing ran here");
        let err = err.expect("fails instead of running here");
        assert!(err.starts_with("SIMEE_REQUIRE_SERVER is set and `form_factors` would run in this process: no simee server at "), "{err}");
        assert!(err.contains("simee serve --socket ") && err.contains("api.sock`"), "{err}");
        // The error that ends the command doesn't also say the command can run here.
        assert!(!err.contains("when no server answers") && err.matches("api.sock").count() == 2, "{err}");
        // Without the requirement the same command runs here, and the reason stays known.
        let mut transport = Transport::open(&socket);
        assert!(outputs(&mut transport, &["form-factors"]).2.is_none());
        assert!(transport.unused.as_deref().is_some_and(|u| u.starts_with(sim_api::NO_SERVER)), "{:?}", transport.unused);
        // A matching server satisfies it.
        let live = root.join("live.sock");
        sim_api::serve_in_background(live.clone()).expect("serve");
        let mut transport = Transport { require: true, ..Transport::open(&live) };
        assert!(outputs(&mut transport, &["form-factors"]).2.is_none());
        assert!(transport.server.is_some());
        std::fs::remove_dir_all(root).ok();
    }

    /// A starter from a function, counting its hints.
    #[cfg(unix)]
    struct FnStart<F>(F, std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[cfg(unix)]
    impl<F: FnMut(&std::path::Path) -> Result<sim_api::Client, autostart::Failure>> autostart::Start for FnStart<F> {
        fn start(&mut self, socket: &std::path::Path) -> Result<sim_api::Client, autostart::Failure> {
            (self.0)(socket)
        }
        fn refused_hint(&self, _socket: &std::path::Path, why: &str) -> String {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            format!("simee: test hint ({why})")
        }
    }

    #[cfg(unix)]
    fn starter(f: impl FnMut(&std::path::Path) -> Result<sim_api::Client, autostart::Failure> + 'static) -> Starter {
        Box::new(FnStart(f, std::sync::Arc::default()))
    }

    /// A starter that serves `socket` in this process and counts its calls.
    #[cfg(unix)]
    fn counting_starter(count: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Starter {
        let count = std::sync::Arc::clone(count);
        starter(move |socket: &std::path::Path| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            sim_api::serve_in_background(socket.to_owned()).map_err(|e| autostart::Failure::Failed(e.to_string()))?;
            sim_api::Client::handshake(socket, sim_api::HANDSHAKE_TIMEOUT).map_err(autostart::Failure::Failed)
        })
    }

    #[cfg(unix)]
    #[test]
    fn auto_start_is_off_by_default_and_starts_once_when_asked() {
        use std::sync::atomic::Ordering;
        let root = android_root("autostart");
        // Off: nothing serves the socket, the command runs here, nothing is started.
        let socket = root.join("api.sock");
        let mut transport = Transport::open(&socket);
        assert!(outputs(&mut transport, &["form-factors"]).2.is_none());
        assert!(transport.server.is_none() && transport.autostart.is_none());
        // On, over a stale socket file: one start, then every method goes to it.
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut transport = Transport { autostart: Some(counting_starter(&count)), ..Transport::open(&socket) };
        let here = outputs(&mut Transport::local(), &["form-factors"]).0;
        assert_eq!(outputs(&mut transport, &["form-factors"]).0, here);
        assert!(transport.server.is_some(), "forwarded to the started server");
        assert_eq!(outputs(&mut transport, &["form-factors", "--platform", "android"]).2, None);
        assert_eq!(count.load(Ordering::SeqCst), 1, "one start per command");
        // The next command finds it answering: no start.
        let mut next = Transport { autostart: Some(counting_starter(&count)), ..Transport::open(&socket) };
        assert!(next.connected());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn auto_start_never_runs_for_methods_that_stay_in_the_caller() {
        let root = android_root("autostart-caller");
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut transport = Transport { autostart: Some(counting_starter(&count)), ..Transport::open(&root.join("api.sock")) };
        // `audio_state` is in `IN_CALLER`: it runs here (and may fail here), with no start.
        let _ = transport.call("audio_state", json!({"device": "none"}));
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(transport.server.is_none());
        std::fs::remove_dir_all(root).ok();
    }

    // Needs a Unix socket path: on Windows the API is a named pipe and auto-start is unsupported.
    #[cfg(unix)]
    #[test]
    fn a_failed_auto_start_fails_the_command_and_a_refused_server_runs_here() {
        let root = android_root("autostart-fail");
        let socket = root.join("api.sock");
        let failing =
            starter(|_: &std::path::Path| Err(autostart::Failure::Failed("`simee serve` (pid 7) didn't answer on x within 10 s".into())));
        let mut transport = Transport { autostart: Some(failing), ..Transport::open(&socket) };
        let (out, _, err) = outputs(&mut transport, &["form-factors"]);
        assert_eq!(out, "", "nothing ran here");
        let err = err.expect("fails");
        assert!(
            err.starts_with("SIMEE_AUTOSTART is set and no server could be started for `form_factors`: `simee serve` (pid 7)"),
            "{err}"
        );
        // A server that answers as another build is never replaced: the command runs here, as before.
        let hints = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let refused: Starter = Box::new(FnStart(
            |_: &std::path::Path| Err(autostart::Failure::Refused("the server is another build or environment: {}".into())),
            std::sync::Arc::clone(&hints),
        ));
        let mut transport = Transport { autostart: Some(refused), ..Transport::open(&socket) };
        assert!(outputs(&mut transport, &["form-factors", "--platform", "android"]).2.is_none());
        assert!(outputs(&mut transport, &["form-factors"]).2.is_none());
        assert!(
            transport.unused.as_deref().is_some_and(|u| u.contains("can't be used: the server is another build")),
            "{:?}",
            transport.unused
        );
        assert_eq!(hints.load(std::sync::atomic::Ordering::SeqCst), 1, "how to stop it is said once, verbose or not");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn boot_timings_print_as_words() {
        let ok = json!({"device": "U", "boot_s": 1.5, "settled": true, "settle_s": 9.0, "procs": 280, "cpu_pct": 3.2,
            "profile": {"name": "slim", "disabled": 60, "failed": [], "took_s": 4.5}});
        assert_eq!(
            boot_line(&ok),
            "device=U boot_s=1.5 settled=true settle_s=9.0 procs=280 cpu_pct=3.2 profile=slim disabled=60 failed=0 profile_s=4.5"
        );
        // The CPU split and a re-applied profile's `already` show when the server reports them.
        let split = json!({"device": "U", "boot_s": 1.5, "settled": true, "settle_s": 9.0, "procs": 117, "cpu_pct": 5.6,
            "foreground_cpu_pct": 2.6, "background_cpu_pct": 3.0,
            "profile": {"name": "slim", "disabled": 1, "already": 57, "failed": [], "took_s": 1.1}});
        assert_eq!(
            boot_line(&split),
            "device=U boot_s=1.5 settled=true settle_s=9.0 procs=117 cpu_pct=5.6 foreground_cpu_pct=2.6 background_cpu_pct=3.0 \
             profile=slim disabled=1 failed=0 already=57 profile_s=1.1"
        );
        // Read back from the overrides file launchd used: no launchctl ran.
        let held = json!({"device": "U", "boot_s": 1.5,
            "profile": {"name": "slim", "disabled": 62, "already": 62, "failed": [], "not_loaded": [], "verified": "file", "took_s": 0.0}});
        assert_eq!(boot_line(&held), "device=U boot_s=1.5 profile=slim disabled=62 failed=0 already=62 verified=file profile_s=0.0");
        assert_eq!(boot_line(&json!({"device": "V", "error": "no device matches `V`"})), "device=V error=no device matches `V`");
        let avd = json!({"device": "farm-1", "boot_s": 12.3, "console_port": 5556, "serial": "emulator-5556"});
        assert_eq!(boot_line(&avd), "device=farm-1 boot_s=12.3 console_port=5556 serial=emulator-5556");
        let broken = json!({"device": "W", "boot_s": 2.0, "profile": {"name": "slim", "error": "no launchctl", "took_s": 0.0}});
        assert_eq!(boot_line(&broken), "device=W boot_s=2.0 profile=slim profile_error=no launchctl profile_s=0.0");
    }

    #[test]
    fn a_boot_whose_ui_never_read_maps_to_a_failure() {
        assert_eq!(ui_not_ready(&json!({"device": "U", "ui_ready": false, "ui_error": "no button"})), Some("no button".into()));
        assert_eq!(ui_not_ready(&json!({"ui_ready": false})), Some("the UI wasn't readable".into()));
        assert_eq!(ui_not_ready(&json!({"ui_ready": true, "ui_s": 2.0})), None);
        assert_eq!(ui_not_ready(&json!({"device": "U"})), None);
    }

    #[test]
    fn a_device_that_booted_but_didnt_settle_is_not_a_boot_failure() {
        let late = json!({"device": "U", "boot_s": 3.0, "settled": false, "waited_s": 603.2, "procs": 250, "cpu_pct": 40.0,
            "settle_error": "device did not settle within 600s (40 % of a core over the last 10s)"});
        assert_eq!(
            not_settled_line(&late),
            "simee: U: booted, not settled after 603.2 s (device did not settle within 600s (40 % of a core over the last 10s))"
        );
        let r = json!({"concurrency": 2, "all_s": 610.0, "failed": 0, "unsettled": 1,
            "devices": [late, {"device": "V", "boot_s": 2.0, "settled": true, "settle_s": 80.0}]});
        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_boot_many(&r, 2, false, &mut out, &mut err).expect("unsettled exits 0");
        let out = String::from_utf8(out).expect("utf-8");
        assert!(out.ends_with("all_s=610.0 concurrency=2 failed=0 unsettled=1\n"), "{out}");
        assert!(String::from_utf8(err).expect("utf-8").contains("U: booted, not settled after 603.2 s"));
        let mut failed = r.clone();
        failed["failed"] = json!(1);
        let e = print_boot_many(&failed, 2, true, &mut Vec::new(), &mut Vec::new()).expect_err("a failed boot fails");
        assert_eq!(e.to_string(), "1 of 2 devices failed to boot");
    }

    #[test]
    fn a_boot_many_device_that_waited_out_an_anr_says_so() {
        let note = "System UI ANR after boot: waited it out; its \"isn't responding\" dialog cleared after 8.2s";
        let r = json!({"concurrency": 1, "all_s": 90.0, "failed": 0, "unsettled": 0,
            "devices": [{"device": "A", "boot_s": 90.0, "note": note}, {"device": "B", "boot_s": 80.0}]});
        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_boot_many(&r, 2, false, &mut out, &mut err).expect("a note is no failure");
        assert_eq!(String::from_utf8(err).expect("utf-8"), format!("simee: A: {note}\n"));
    }

    #[test]
    fn mcp_is_a_subcommand_that_runs_no_device_command() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["mcp"]), Ok(Cmd::Mcp { http: None, token_file: None, no_auth: false, insecure_remote: false, .. })));
        let mut transport = Transport::local();
        let stdio = Cmd::Mcp {
            action: None,
            http: None,
            token_file: None,
            no_auth: false,
            insecure_remote: false,
            tls: Box::default(),
            oauth: Box::default(),
            safety: Default::default(),
        };
        let e = run(stdio, &mut transport, &mut Vec::new(), &mut Vec::new()).expect_err("served by main, not run");
        assert!(e.to_string().contains("`mcp-audit` and `ui` don't run through a transport"));
    }

    #[test]
    fn devices_is_a_visible_alias_of_list() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["list"]), Ok(Cmd::List { .. })));
        assert!(matches!(parse(&["devices"]), Ok(Cmd::List { .. })));
        assert!(matches!(parse(&["devices", "--booted", "--json"]), Ok(Cmd::List { booted: true, json: true, .. })));
        let help = <Cli as clap::CommandFactory>::command().render_help().to_string();
        assert!(help.contains("[alias: devices]"), "{help}");
    }

    #[test]
    fn ui_opens_the_desktop_and_desktop_is_a_hidden_alias() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["ui", "--yes"]), Ok(Cmd::Ui(a)) if a.yes));
        assert!(matches!(parse(&["desktop", "--path"]), Ok(Cmd::Ui(a)) if a.path));
        let help = <Cli as clap::CommandFactory>::command().render_help().to_string();
        let listed = |name: &str| help.lines().any(|l| l.trim_start().starts_with(&format!("{name} ")));
        assert!(listed("ui") && !listed("desktop"), "{help}");
    }

    #[test]
    fn mcp_install_and_config_are_subcommands_that_do_not_mix_with_serving_flags() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["mcp", "install", "cursor", "--dry-run"]), Ok(Cmd::Mcp { action: Some(_), http: None, .. })));
        assert!(matches!(parse(&["mcp", "config", "claude-desktop"]), Ok(Cmd::Mcp { action: Some(_), .. })));
        assert!(parse(&["mcp", "--http", "install", "cursor"]).is_err());
        assert!(parse(&["mcp", "install", "nonsense"]).is_err());
    }

    #[test]
    fn mcp_http_takes_an_address_a_token_file_and_an_acknowledgement() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Mcp { http: Some(addr), token_file: None, no_auth: false, insecure_remote: false, .. }) = parse(&["mcp", "--http"])
        else {
            panic!("--http alone")
        };
        assert_eq!(addr, sim_mcp::http::DEFAULT_ADDR);
        let Ok(Cmd::Mcp { http: Some(addr), token_file: Some(path), no_auth: false, insecure_remote: true, .. }) =
            parse(&["mcp", "--http", "0.0.0.0:9000", "--token-file", "/tmp/t", "--insecure-remote"])
        else {
            panic!("every flag")
        };
        assert_eq!((addr.as_str(), path.to_str()), ("0.0.0.0:9000", Some("/tmp/t")));
        assert!(matches!(parse(&["mcp", "--http", "--no-auth"]), Ok(Cmd::Mcp { no_auth: true, token_file: None, .. })));
        assert!(parse(&["mcp", "--http", "--no-auth", "--token-file", "/tmp/t"]).is_err(), "no token, or a token file: not both");
        assert!(parse(&["mcp", "--token-file", "/tmp/t"]).is_err(), "a token file needs --http");
        assert!(parse(&["mcp", "--insecure-remote"]).is_err(), "so does the acknowledgement");
        assert!(parse(&["mcp", "--no-auth"]).is_err(), "and --no-auth");
        // With no flag, authentication is on (the state directory's token file).
        let plain = McpTls::default();
        let config = mcp_http_config("127.0.0.1:0", None, false, false, &plain).expect("config");
        assert!(config.addr.ip().is_loopback() && config.token_file.is_none() && !config.no_auth && config.tls.is_none());
        assert!(mcp_http_config("127.0.0.1:0", None, true, false, &plain).expect("config").no_auth);
        assert!(mcp_http_config("localhost:8377", None, false, false, &plain).expect("a name resolves").addr.ip().is_loopback());
        assert!(mcp_http_config("nonsense", None, false, false, &plain).is_err());
        // The acknowledgement is also spelled `--insecure`.
        assert!(matches!(parse(&["mcp", "--http", "0.0.0.0:9000", "--insecure"]), Ok(Cmd::Mcp { insecure_remote: true, .. })));
    }

    #[test]
    fn mcp_http_takes_a_certificate_and_key_or_a_self_signed_one() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Mcp { tls, .. }) = parse(&["mcp", "--http", "0.0.0.0:9000", "--tls-cert", "c.pem", "--tls-key", "k.pem"]) else {
            panic!("a certificate and key")
        };
        let config = mcp_http_config("127.0.0.1:0", None, false, false, &tls).expect("config");
        assert!(matches!(&config.tls, Some(sim_mcp::http::Tls::Files { cert, key }) if cert.ends_with("c.pem") && key.ends_with("k.pem")));
        let Ok(Cmd::Mcp { tls, .. }) = parse(&["mcp", "--http", "--tls-self-signed", "--tls-name", "box.lan", "--tls-name", "10.0.0.5"])
        else {
            panic!("self-signed")
        };
        let config = mcp_http_config("127.0.0.1:0", None, false, false, &tls).expect("config");
        assert!(matches!(&config.tls, Some(sim_mcp::http::Tls::SelfSigned { dir: None, names }) if names == &["box.lan", "10.0.0.5"]));
        assert!(parse(&["mcp", "--http", "--tls-cert", "c.pem"]).is_err(), "a certificate needs its key");
        assert!(parse(&["mcp", "--http", "--tls-key", "k.pem"]).is_err(), "and a key its certificate");
        assert!(parse(&["mcp", "--http", "--tls-self-signed", "--tls-cert", "c.pem", "--tls-key", "k.pem"]).is_err(), "not both");
        assert!(parse(&["mcp", "--http", "--tls-name", "box.lan"]).is_err(), "a name is for the self-signed certificate");
        assert!(parse(&["mcp", "--tls-self-signed"]).is_err(), "TLS needs --http");
        assert!(parse(&["mcp", "--tls-cert", "c.pem", "--tls-key", "k.pem"]).is_err(), "so does a certificate");
    }

    #[test]
    fn mcp_http_takes_oauth_settings_together_or_not_at_all() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Mcp { oauth, .. }) = parse(&[
            "mcp",
            "--http",
            "--oauth-resource",
            "https://box.lan:8377/mcp",
            "--oauth-issuer",
            "https://auth.lan",
            "--oauth-jwks",
            "keys.json",
            "--oauth-scope",
            "mcp",
            "--oauth-authorization-server",
            "https://as.lan",
        ]) else {
            panic!("oauth")
        };
        let config = oauth.config().expect("configured");
        assert_eq!((config.resource.as_str(), config.issuer.as_str()), ("https://box.lan:8377/mcp", "https://auth.lan"));
        assert_eq!((config.scopes, config.authorization_servers), (vec!["mcp".to_owned()], vec!["https://as.lan".to_owned()]));
        let Ok(Cmd::Mcp { oauth, .. }) = parse(&["mcp", "--http"]) else { panic!("plain") };
        assert!(oauth.config().is_none());
        assert!(parse(&["mcp", "--http", "--oauth-resource", "https://h/mcp"]).is_err(), "an issuer and keys are needed");
        assert!(parse(&["mcp", "--http", "--oauth-issuer", "https://a"]).is_err(), "an issuer alone is nothing");
        assert!(
            parse(&["mcp", "--oauth-resource", "https://h/mcp", "--oauth-issuer", "https://a", "--oauth-jwks", "k"]).is_err(),
            "needs --http"
        );
        assert!(
            parse(&["mcp", "--http", "--no-auth", "--oauth-resource", "https://h/mcp", "--oauth-issuer", "https://a", "--oauth-jwks", "k"])
                .is_ok(),
            "the server refuses this pair itself"
        );
    }

    /// #2528: `simee prototype-launch` sends only what was given, `env` as an object.
    #[test]
    fn prototype_launch_sends_its_parameters() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::PrototypeLaunch { device, bundle_id, env, backend, args }) =
            parse(&["prototype-launch", "d", "dev.example", "--env", "A=1", "--backend", "native", "--", "-flag", "x"])
        else {
            panic!("prototype-launch didn't parse");
        };
        assert_eq!(
            prototype_launch_params(&device, &bundle_id, &env, backend.as_deref(), &args),
            json!({"device": "d", "bundle_id": "dev.example", "env": {"A": "1"}, "backend": "native", "args": ["-flag", "x"]})
        );
        let Ok(Cmd::PrototypeLaunch { device, bundle_id, env, backend, args }) = parse(&["prototype-launch", "d", "dev.example"]) else {
            panic!("bare prototype-launch didn't parse");
        };
        assert_eq!(
            prototype_launch_params(&device, &bundle_id, &env, backend.as_deref(), &args),
            json!({"device": "d", "bundle_id": "dev.example"})
        );
        assert!(parse(&["prototype-launch", "d"]).is_err(), "the bundle id is required");
    }

    #[test]
    fn ctrlproxy_takes_an_action_and_the_runners_xctestrun() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(
            parse(&["ctrlproxy", "d", "start", "--xctestrun", "/x.xctestrun", "--port", "8766", "--backend", "stock"]),
            Ok(Cmd::Ctrlproxy { device, action: Some(a), xctestrun: Some(x), port: Some(8766), backend: Some(b), .. })
                if device == "d" && a == "start" && x == "/x.xctestrun" && b == "stock"
        ));
        assert!(matches!(parse(&["ctrlproxy", "d"]), Ok(Cmd::Ctrlproxy { action: None, .. })), "status by default");
        assert!(parse(&["ctrlproxy", "d", "stop", "--port", "70000"]).is_err(), "a port is 16 bits");
        assert!(matches!(
            parse(&["ctrlproxy", "d", "install", "--apk", "/a.apk", "--version", "0.0.1"]),
            Ok(Cmd::Ctrlproxy { apk: Some(a), version: Some(v), .. }) if a == "/a.apk" && v == "0.0.1"
        ));
    }

    #[test]
    fn prototype_takes_an_action_and_its_parts() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(
            parse(&["prototype", "d", "patch", "--id", "home", "--patch", "[]", "--base-revision", "3"]),
            Ok(Cmd::Prototype { action, id: Some(id), patch: Some(_), base_revision: Some(3), all: false, .. }) if action == "patch" && id == "home"
        ));
        assert!(matches!(parse(&["prototype", "d", "dismiss", "--all"]), Ok(Cmd::Prototype { all: true, .. })));
        assert!(matches!(
            parse(&["prototype", "d", "await_event", "--id", "h", "--timeout-ms", "50"]),
            Ok(Cmd::Prototype { timeout_ms: Some(50), .. })
        ));
        assert!(parse(&["prototype", "d"]).is_err(), "an action is required");
        assert_eq!(prototype_ops(r#"[{"op":"remove","path":"/data/a"}]"#).expect("ops")[0]["op"], "remove");
        assert!(prototype_ops("{}").is_err());
    }

    #[test]
    fn siri_takes_a_device_and_a_phrase() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(
            parse(&["siri", "d", "what time is it", "--backend", "native"]),
            Ok(Cmd::Siri { device, phrase, backend: Some(b) }) if device == "d" && phrase == "what time is it" && b == "native"
        ));
        assert!(parse(&["siri", "d"]).is_err(), "the phrase is required");
    }

    #[test]
    fn boot_many_sends_only_what_was_asked() {
        // `--settle` is the default now (kept for scripts); `--no-settle` turns it off.
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["boot-many", "a", "--settle"]), Ok(Cmd::BootMany { no_settle: false, .. })));
        assert!(matches!(parse(&["boot-many", "a", "--no-settle"]), Ok(Cmd::BootMany { no_settle: true, .. })));
        assert!(matches!(parse(&["boot-many", "a"]), Ok(Cmd::BootMany { settle_cpu: None, .. })), "the API's default");
        assert!(matches!(parse(&["boot-many", "a", "--settle-cpu", "all"]), Ok(Cmd::BootMany { settle_cpu: Some(SettleCpu::All), .. })));
        assert!(matches!(
            parse(&["boot", "a", "--settle", "--settle-cpu", "foreground"]),
            Ok(Cmd::Boot { settle_cpu: Some(SettleCpu::Foreground), .. })
        ));
        assert!(parse(&["boot", "a", "--settle-cpu", "background"]).is_err());
        assert!(matches!(parse(&["settle", "a"]), Ok(Cmd::Settle { settle_cpu: None, .. })), "the API's default");
        // `ready: "ui"` and its path (#2485); a path without `--ready` is refused.
        assert!(matches!(parse(&["settle", "a"]), Ok(Cmd::Settle { ready: None, backend: None, .. })));
        let ui = parse(&["settle", "a", "--ready", "ui", "--backend", "stock"]);
        assert!(matches!(ui, Ok(Cmd::Settle { ready: Some(r), backend: Some(b), .. }) if r == "ui" && b == "stock"));
        assert!(parse(&["settle", "a", "--backend", "stock"]).is_err());
        assert!(matches!(parse(&["boot", "a", "--ready", "ui"]), Ok(Cmd::Boot { ready: Some(r), .. }) if r == "ui"));
        assert!(matches!(parse(&["settle", "a", "--settle-cpu", "all"]), Ok(Cmd::Settle { settle_cpu: Some(SettleCpu::All), .. })));
        assert!(parse(&["settle", "a", "--settle-cpu", "background"]).is_err());
        assert!(parse(&["boot-many", "a", "--settle", "--no-settle"]).is_err());
        assert!(matches!(parse(&["boot-many", "a", "--first-port", "5600"]), Ok(Cmd::BootMany { first_port: Some(5600), .. })));
        assert!(matches!(parse(&["boot-many", "a", "b", "--park-spare", "1"]), Ok(Cmd::BootMany { park_spare: Some(1), .. })));
        assert!(matches!(
            parse(&["boot-many", "--clone-from", "G", "--count", "4"]),
            Ok(Cmd::BootMany { clone_from: Some(_), count: Some(4), .. })
        ));
        assert!(parse(&["boot-many", "a", "--clone-from", "G", "--count", "4"]).is_err(), "devices or a golden, not both");
        assert!(parse(&["boot-many", "--clone-from", "G"]).is_err(), "a golden needs a count");
        assert!(parse(&["boot-many"]).is_err(), "devices or a golden");
        assert!(matches!(
            parse(&["golden", "ensure", "iPhone 17", "iOS 27.2", "--rebuild"]),
            Ok(Cmd::Golden { command: GoldenCmd::Ensure { rebuild: true, .. } })
        ));
        assert!(matches!(
            parse(&["golden", "ensure", "iPhone 17", "iOS 27.2", "--profile", "slim"]),
            Ok(Cmd::Golden { command: GoldenCmd::Ensure { profile: Some(ref p), rebuild: false, .. } }) if p == "slim"
        ));
        assert!(matches!(parse(&["boot-many", "a"]), Ok(Cmd::BootMany { park_spare: None, .. })), "none parked unless asked");
        assert!(matches!(parse(&["park", "a"]), Ok(Cmd::Park { force: false, .. })));
        assert!(matches!(parse(&["device-lease", "a"]), Ok(Cmd::DeviceLease { ref action, ttl: None, .. }) if action == "status"));
        assert!(matches!(parse(&["reset", "a"]), Ok(Cmd::Reset { ref action, ref keep, .. }) if action == "apply" && keep.is_empty()));
        assert!(matches!(parse(&["reset", "a", "capture"]), Ok(Cmd::Reset { ref action, .. }) if action == "capture"));
        assert!(matches!(parse(&["reset", "a", "--keep", "x.y", "--keep", "z.w"]), Ok(Cmd::Reset { ref keep, .. }) if keep.len() == 2));
        assert!(matches!(parse(&["reset", "a", "--no-keep-driver"]), Ok(Cmd::Reset { no_keep_driver: true, .. })));
        assert!(matches!(parse(&["reset", "a"]), Ok(Cmd::Reset { no_keep_driver: false, .. })));
        assert!(matches!(parse(&["device-lease", "a", "acquire", "--ttl", "5"]), Ok(Cmd::DeviceLease { ttl: Some(_), .. })));
        assert!(matches!(parse(&["journal", "a"]), Ok(Cmd::Journal { revert: false, .. })));
        assert!(matches!(parse(&["journal", "a", "--revert", "--to-seq", "3"]), Ok(Cmd::Journal { revert: true, to_seq: Some(3), .. })));
        assert!(parse(&["journal", "a", "--to-seq", "3"]).is_err(), "--to-seq needs --revert");
        assert!(parse(&["device-lease", "a", "grab"]).is_err());
        assert_eq!(Cli::try_parse_from(["simee", "--owner", "ci", "devices"]).expect("arguments").owner.as_deref(), Some("ci"));
        assert_eq!(with_owner(json!({"device": "a"}), Some("ci")), json!({"device": "a", "owner": "ci"}));
        assert_eq!(with_owner(json!({"owner": "me"}), Some("ci")), json!({"owner": "me"}));
        assert_eq!(with_owner(json!({"device": "a"}), None), json!({"device": "a"}));
        assert!(matches!(parse(&["park", "a", "--force"]), Ok(Cmd::Park { force: true, .. })));
        assert!(matches!(parse(&["unpark", "a"]), Ok(Cmd::Unpark { no_ready: false, ready_timeout: 30, .. })));
        assert!(matches!(
            parse(&["unpark", "a", "--no-ready", "--ready-timeout", "5"]),
            Ok(Cmd::Unpark { no_ready: true, ready_timeout: 5, .. })
        ));
        // Android devices boot silent unless `--audio`.
        assert!(matches!(parse(&["boot", "a"]), Ok(Cmd::Boot { audio: false, .. })));
        assert!(matches!(parse(&["boot", "a", "--audio"]), Ok(Cmd::Boot { audio: true, .. })));
        assert!(matches!(parse(&["boot", "a"]), Ok(Cmd::Boot { companions: false, .. })), "linked devices stay as they are");
        assert!(matches!(parse(&["boot", "a", "--companions"]), Ok(Cmd::Boot { companions: true, .. })));
        // The balloon (#2719): off unless asked; a target is a whole number of MiB.
        assert!(matches!(parse(&["boot", "a"]), Ok(Cmd::Boot { balloon: false, balloon_mib: None, .. })));
        assert!(matches!(parse(&["boot", "a", "--balloon-mib", "1024"]), Ok(Cmd::Boot { balloon_mib: Some(1024), .. })));
        assert!(matches!(parse(&["boot-many", "a", "b", "--balloon"]), Ok(Cmd::BootMany { balloon: true, .. })));
        assert!(matches!(parse(&["park", "a", "--balloon-mib", "512"]), Ok(Cmd::Park { balloon_mib: Some(512), .. })));
        assert!(parse(&["boot", "a", "--balloon-mib", "1G"]).is_err());
        let mut p = json!({});
        set_balloon(&mut p, false, None);
        assert_eq!(p, json!({}), "nothing sent unless asked");
        set_balloon(&mut p, true, Some(1024));
        assert_eq!(p, json!({"balloon": true, "balloon_mib": 1024}));
        let line = |b: Value| balloon_line("q", &b);
        assert_eq!(line(json!(null)), None);
        assert_eq!(
            line(json!({"target_mib": 1024, "balloon_bytes": 1u64 << 30})).as_deref(),
            Some("simee: q: balloon 1024 MiB (target 1024 MiB)")
        );
        assert_eq!(line(json!({"target_mib": 1024, "error": "no"})).as_deref(), Some("simee: q: no"));
    }

    #[test]
    fn pencil_is_the_stylus_command() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["pencil", "iPad", "1", "2", "--to", "3", "4"]), Ok(Cmd::Stylus { to: Some(_), .. })));
        assert!(matches!(parse(&["stylus", "iPad", "1", "2", "down"]), Ok(Cmd::Stylus { button: false, pressure: None, .. })));
    }

    /// A fake server's reply to a method: its result or its error.
    #[cfg(unix)]
    type Answer = fn(&str) -> std::result::Result<Value, String>;

    #[cfg(unix)]
    /// A server on `socket` that records each method it is sent and answers with `answer`; `None`
    /// never answers (a wedged server).
    fn fake_server(socket: &std::path::Path, answer: Option<Answer>) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
        fake_server_params(socket, answer).0
    }

    /// [`fake_server`], recording each request's params too.
    #[cfg(unix)]
    fn fake_server_params(socket: &std::path::Path, answer: Option<Answer>) -> (Seen<String>, Seen<Value>) {
        use std::io::BufRead;
        let listener = std::os::unix::net::UnixListener::bind(socket).expect("bind");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let params = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (record, record_params) = (seen.clone(), params.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (record, record_params) = (record.clone(), record_params.clone());
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("clone");
                    for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                        let req: Value = serde_json::from_str(&line).expect("request");
                        let method = req["method"].as_str().unwrap_or("").to_owned();
                        record.lock().expect("lock").push(method.clone());
                        record_params.lock().expect("lock").push(req["params"].clone());
                        match answer {
                            Some(answer) => {
                                let reply = match answer(&method) {
                                    Ok(result) => json!({"id": req["id"], "ok": true, "result": result}),
                                    Err(error) => json!({"id": req["id"], "ok": false, "error": error}),
                                };
                                writeln!(writer, "{reply}").expect("write");
                            }
                            None => std::thread::park(),
                        }
                    }
                });
            }
        });
        (seen, params)
    }

    /// What a fake server has been sent, as it arrives.
    #[cfg(unix)]
    type Seen<T> = std::sync::Arc<std::sync::Mutex<Vec<T>>>;

    /// #207: `--admission` and `--admission-timeout` on `boot` and `boot-many` reach the call's params as
    /// the API's `admission` and `admission_timeout_s`, and are absent unless given.
    #[test]
    fn admission_flags_reach_boot_and_boot_many() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(matches!(parse(&["boot", "a", "--admission", "wait"]), Ok(Cmd::Boot { admission: Some(AdmissionMode::Wait), .. })));
        assert!(matches!(
            parse(&["boot-many", "a", "--admission", "refuse"]),
            Ok(Cmd::BootMany { admission: Some(AdmissionMode::Refuse), .. })
        ));
        assert!(matches!(parse(&["boot", "a"]), Ok(Cmd::Boot { admission: None, admission_timeout: None, .. })), "the API's default");
        assert!(parse(&["boot", "a", "--admission", "sometimes"]).is_err());
        assert!(parse(&["boot", "a", "--admission-timeout", "5"]).is_err(), "a timeout needs a mode");
        // `boot` and `boot_many` run in the caller (`sim_api::IN_CALLER`), so no server sees the
        // params: they are checked where the arms build them.
        let mut p = json!({"device": "a"});
        set_admission(&mut p, None, None);
        assert_eq!(p, json!({"device": "a"}), "absent unless given");
        set_admission(&mut p, Some(AdmissionMode::Wait), Some(30));
        assert_eq!(p, json!({"device": "a", "admission": "wait", "admission_timeout_s": 30}));
        for (mode, name) in [(AdmissionMode::Ignore, "ignore"), (AdmissionMode::Refuse, "refuse")] {
            let mut p = json!({});
            set_admission(&mut p, Some(mode), None);
            assert_eq!(p, json!({"admission": name}));
        }
    }

    /// #409: the device set is this command's, said on every call: `--set`, else this process's
    /// `SIMEE_IOS_DEVICE_SET` (made absolute), else the default set (`""`). A server with another
    /// set in its environment never picks the set (it would be the owner's default set).
    #[cfg(unix)]
    #[test]
    fn the_commands_own_device_set_reaches_a_server_on_every_call() {
        let root = android_root("set-forward");
        let cwd = std::env::current_dir().expect("cwd");
        for (i, (flag, env, sent)) in [
            (None, Some("/farm/sims"), "/farm/sims".to_owned()),
            (None, Some("farm/sims"), cwd.join("farm/sims").display().to_string()),
            (Some("/mine"), Some("/farm/sims"), "/mine".to_owned()),
            (Some(""), Some("/farm/sims"), String::new()),
            (None, None, String::new()),
        ]
        .into_iter()
        .enumerate()
        {
            let socket = root.join(format!("{i}.sock"));
            let (seen, params) =
                fake_server_params(&socket, Some(|m| Ok(if m == "identity" { sim_api::identity().clone() } else { Value::Null })));
            let mut transport = Transport { set: command_set(flag, env), ..Transport::open(&socket) };
            assert_eq!(outputs(&mut transport, &["shutdown", "booted"]).2, None, "{flag:?} {env:?}");
            assert_eq!(*seen.lock().expect("lock"), ["identity", "shutdown"], "{flag:?} {env:?}: forwarded");
            assert_eq!(params.lock().expect("lock")[1], json!({"device": "booted", "set": sent}), "{flag:?} {env:?}");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_never_answers_runs_the_command_here() {
        let root = android_root("wedged");
        let socket = root.join("api.sock");
        let seen = fake_server(&socket, None);
        let mut local = Transport::local();
        let expected = outputs(&mut local, &["form-factors"]);
        let start = std::time::Instant::now();
        let mut transport = Transport { handshake: Duration::from_millis(100), ..Transport::open(&socket) };
        assert_eq!(outputs(&mut transport, &["form-factors"]), expected);
        assert!(start.elapsed() < Duration::from_millis(600), "{:?}", start.elapsed());
        assert!(!transport.connected());
        assert_eq!(*seen.lock().expect("lock"), ["identity"], "only the handshake reached it");
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn another_build_or_an_old_server_runs_the_command_here() {
        let root = android_root("skew");
        let mut local = Transport::local();
        let expected = outputs(&mut local, &["form-factors", "--json"]);
        // An older build has no `identity` (it answers an error); another build answers another one.
        let old: Answer = |m| Err(format!("unknown method `{m}`; call `help`"));
        let other: Answer = |_| Ok(json!({"build": "0.0.0+0", "exe": "elsewhere", "env": "0"}));
        for (tag, answer) in [("old", old), ("other", other)] {
            let socket = root.join(format!("{tag}.sock"));
            let seen = fake_server(&socket, Some(answer));
            let mut transport = Transport::open(&socket);
            assert_eq!(outputs(&mut transport, &["form-factors", "--json"]), expected, "{tag}");
            assert_eq!(*seen.lock().expect("lock"), ["identity"], "{tag}: nothing forwarded");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn an_in_process_command_waits_only_for_input_still_being_sent() {
        let root = android_root("flush");
        // An Android command's input has left by the time it returns, and no HID send is pending.
        let local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let start = std::time::Instant::now();
        local.flush();
        assert!(start.elapsed() < Duration::from_millis(50), "no fixed pause: {:?}", start.elapsed());
        // A command that never ran here has nothing to wait for.
        let start = std::time::Instant::now();
        Transport::open(&root.join("none.sock")).flush();
        assert!(start.elapsed() < Duration::from_millis(50), "{:?}", start.elapsed());
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn boot_runs_here_even_with_a_matching_server() {
        let root = android_root("boot");
        let socket = root.join("api.sock");
        let seen = fake_server(&socket, Some(|m| Ok(if m == "identity" { sim_api::identity().clone() } else { json!([]) })));
        let mut transport = Transport { local: Some(Box::new(android_session(&root))), ..Transport::open(&socket) };
        // Resolved and rejected by this process's (empty) AVD home: nothing is started.
        let err = transport.call("boot", json!({"device": "nope", "platform": "android"})).expect_err("no such AVD");
        assert!(err.to_string().starts_with("no device matches `nope` (searched the Android AVDs in `"), "{err}");
        assert!(seen.lock().expect("lock").is_empty(), "boot doesn't even handshake");
        assert_eq!(transport.call("devices", json!({"platform": "android"})).expect("devices"), json!([]));
        assert_eq!(*seen.lock().expect("lock"), ["identity", "devices"]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn ios_only_boot_flags_are_refused_on_android_with_the_reason() {
        let root = android_root("boot-flags");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "pixel", "--platform", "android", "--system-image", image]).0, "pixel\n");
        for (flags, key) in [(&["--settle"][..], "settle"), (&["--profile", "slim"], "profile"), (&["--shaped"], "shaped")] {
            let args: Vec<&str> = ["boot", "pixel"].into_iter().chain(flags.iter().copied()).collect();
            let (out, _, err) = outputs(&mut local, &args);
            assert_eq!(out, "");
            let err = err.expect("refused");
            assert!(err.starts_with(&format!("`boot` takes `{key}` for iOS devices only (")), "{err}");
        }
        let (_, _, err) = outputs(&mut local, &["boot-many", "pixel", "--profile", "slim"]);
        assert!(err.expect("refused").starts_with("`boot_many` takes `profile` for iOS devices only"));
        // `create --profile` (#871) is the iOS provisioning step: an AVD isn't made with it.
        let (out, _, err) =
            outputs(&mut local, &["create", "fold", "--platform", "android", "--system-image", image, "--profile", "automobile"]);
        assert_eq!(out, "");
        assert!(err.expect("refused").starts_with("`create` takes `profile` for iOS devices only"));
        std::fs::remove_dir_all(root).ok();
    }

    /// A user-store CA is marked `(added)` once, and simee's own `(simee)` alone; a shipped one has no mark.
    #[test]
    fn certs_list_marks_each_row_once() {
        let row = |store: &str, sha: &str, added: bool, simee: bool| json!({"store": store, "expires": "2036-01-01", "sha256": sha, "label": sha, "added": added, "simee": simee});
        let rows = json!({"certs": [
            row("user", "aaaaaaaaaaaaaaaaaa", true, false),
            row("user", "bbbbbbbbbbbbbbbbbb", true, true),
            row("system", "cccccccccccccccccc", true, false),
            row("system", "dddddddddddddddddd", false, false),
        ], "inspection_ca": {"present": false, "trusted": false}, "notes": []});
        let (mut out, mut err) = (Vec::new(), Vec::new());
        certs(CertsCmd::List { device: "d".into(), json: false }, &mut |_, _| Ok(rows.clone()), &mut out, &mut err).expect("list");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "user   2036-01-01 aaaaaaaaaaaaaaaa aaaaaaaaaaaaaaaaaa (added)\n\
             user   2036-01-01 bbbbbbbbbbbbbbbb bbbbbbbbbbbbbbbbbb (simee)\n\
             system 2036-01-01 cccccccccccccccc cccccccccccccccccc (added)\n\
             system 2036-01-01 dddddddddddddddd dddddddddddddddddd\n\
             simee inspection CA: not trusted\n"
        );
    }

    /// `certs ca` calls `inspect_ca` with no device: the CA, then a line per device given one.
    #[test]
    fn certs_ca_prints_the_host_ca_and_its_devices() {
        let report = json!({
            "ca": {"label": "simee inspection CA 1a2b", "sha256": "f17c965e96132e569f89", "expires": "2027-12-31", "certificate": "/s/inspect/ca.pem"},
            "devices": [
                {"platform": "android", "device": "pixel", "inspecting": true, "proxy_port": 50123, "current": true},
                {"platform": "ios", "device": "ABCD", "inspecting": false, "proxy_port": null, "current": false},
            ],
        });
        let mut called = Vec::new();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        certs(
            CertsCmd::Ca { json: false },
            &mut |m, p| {
                called.push((m.to_owned(), p));
                Ok(report.clone())
            },
            &mut out,
            &mut err,
        )
        .expect("ca");
        assert_eq!(called, [("inspect_ca".to_owned(), json!({}))]);
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "simee inspection CA: simee inspection CA 1a2b, expires 2027-12-31, sha256 f17c965e96132e56\n\
             file: /s/inspect/ca.pem\n\
             android pixel on    proxy 127.0.0.1:50123\n\
             ios     ABCD  stale (an older CA)\n"
        );
        let none = json!({"ca": null, "devices": [], "note": "no simee inspection CA on this host yet"});
        let mut out = Vec::new();
        certs(CertsCmd::Ca { json: false }, &mut |_, _| Ok(none.clone()), &mut out, &mut err).expect("none");
        assert_eq!(String::from_utf8(out).expect("utf8"), "simee inspection CA: none\n");
        assert_eq!(String::from_utf8(err).expect("utf8"), "simee: no simee inspection CA on this host yet\n");
    }

    /// `simee certs` installs a PEM file, lists it beside the image's CAs, and removes it.
    #[cfg(unix)]
    #[test]
    fn certs_commands_install_list_and_remove_through_the_api() {
        const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";
        let root = android_root("certs");
        let mut local = Transport { local: Some(Box::new(android_session(&root))), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "pixel", "--platform", "android", "--system-image", image]).0, "pixel\n");
        let adb = sim_android::testing::fake_adb(&android_backend(&root));
        let _emulator = sim_android::testing::fake_emulator(&android_backend(&root), "pixel");
        let pem = root.join("ca.pem");
        std::fs::write(&pem, ROOT).expect("pem");
        let (out, note, e) = outputs(&mut local, &["certs", "install", "pixel", pem.to_str().expect("path")]);
        assert_eq!(e, None);
        assert_eq!(out, "installed: Example Root CA (system, sha256 f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0)\n");
        assert!(note.contains("until the device reboots"), "{note}");
        assert!(adb.ca_trusted());
        let (out, _, e) = outputs(&mut local, &["certs", "list", "pixel"]);
        assert_eq!(e, None);
        assert_eq!(out, "system 2036-11-26 f17c965e96132e56 Example Root CA (added)\nsimee inspection CA: not trusted\n");
        let (out, _, e) = outputs(
            &mut local,
            &[
                "certs",
                "remove",
                "pixel",
                "F1:7C:96:5E:96:13:2E:56:9F:89:73:DA:92:9C:0C:14:38:0C:63:75:3A:5C:57:9D:C1:F9:D0:B0:3C:61:4B:F0",
            ],
        );
        assert_eq!(e, None);
        assert_eq!(out, "removed: Example Root CA (system)\n");
        assert!(!adb.ca_trusted());
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn camera_commands_link_swap_and_unlink_through_the_api() {
        let root = android_root("camera");
        let cameras = [("OBS-1", "OBS Virtual Camera", true), ("CAMO-1", "Camo Camera", true), ("FT-1", "FaceTime HD Camera", false)];
        let session = android_session(&root).with_cameras(&cameras, true);
        let mut local = Transport { local: Some(Box::new(session)), ..Transport::local() };
        let image = "system-images;android-36;google_apis;arm64-v8a";
        assert_eq!(outputs(&mut local, &["create", "pixel", "--platform", "android", "--system-image", image]).0, "pixel\n");
        let saved = || std::fs::read_to_string(root.join("avd/pixel.avd/simee/cameras.ini")).unwrap_or_default();
        // Shut down: saved for its boot.
        assert_eq!(
            outputs(&mut local, &["camera", "link", "pixel", "--back", "qr:hello"]),
            ("pixel back: qr:hello (saved)\n".into(), String::new(), None)
        );
        // Part of a name finds the camera; it is saved by its id.
        let (out, _, e) = outputs(&mut local, &["camera", "link", "pixel", "--front", "obs"]);
        assert_eq!(e, None);
        assert_eq!(out, "pixel back: qr:hello (saved)\npixel front: webcam:OBS-1 [OBS Virtual Camera] (saved)\n");
        let (_, _, e) = outputs(&mut local, &["camera", "link", "pixel", "camera"]);
        let e = e.expect("ambiguous");
        assert!(
            e.contains("matches more than one camera: OBS Virtual Camera (OBS-1), Camo Camera (CAMO-1), FaceTime HD Camera (FT-1)"),
            "{e}"
        );
        assert_eq!(saved(), "back=qr:hello\nfront=webcam:OBS-1\n", "the failed link changed nothing");
        assert_eq!(outputs(&mut local, &["camera", "links"]).0, out, "every device's links");
        // Running: relinked live through the console, then unlinked back to the AVD's own (none).
        let emulator = sim_android::testing::fake_emulator(&android_backend(&root), "pixel");
        let (out, _, e) = outputs(&mut local, &["camera", "link", "pixel", "--both", "emulated"]);
        assert_eq!(e, None);
        assert_eq!(out, "pixel back: pattern:testcard (linked)\npixel front: pattern:testcard (linked)\n");
        assert_eq!(outputs(&mut local, &["camera", "unlink", "pixel", "--back"]).0, "pixel back: none (unlinked)\n");
        // The boot links first (stopped after that by an iOS-only flag: no boot wait on the fake).
        let (_, _, e) = outputs(&mut local, &["boot", "pixel", "--camera-front", "solid:orange", "--settle"]);
        assert!(e.expect("settle is iOS's").contains("for iOS devices only"));
        let console: Vec<String> =
            emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
        assert_eq!(
            console,
            [
                "camera link back pattern:testcard",
                "camera link front pattern:testcard",
                "camera link back none",
                "camera link front solid:orange"
            ]
        );
        assert_eq!(saved(), "front=solid:orange\n");
        let (out, _, _) = outputs(&mut local, &["camera", "sources", "--kind", "virtual"]);
        assert_eq!(
            out,
            "camera permission: authorized\nwebcam:OBS-1                     OBS Virtual Camera (virtual)\nwebcam:CAMO-1                    Camo Camera (virtual)\n"
        );
        assert!(outputs(&mut local, &["camera", "sources", "--kind", "synthetic"]).0.contains("qr:hello"));
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        assert!(parse(&["camera", "link", "pixel", "--back", "--front", "qr:x"]).is_err(), "one facing");
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    fn android_backend(root: &std::path::Path) -> sim_android::Android {
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android
    }

    #[test]
    fn path_parameters_are_made_absolute() {
        let here = std::env::current_dir().expect("cwd");
        assert_eq!(absolute("shot.png"), here.join("shot.png").display().to_string());
        let abs = std::env::temp_dir().join("x.png").display().to_string();
        assert_eq!(absolute(&abs), abs);
    }

    #[test]
    fn intent_and_app_links_parse_into_their_parameters() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Intent { device, kind, action, categories, extras, flags, wait, .. }) = parse(&[
            "intent",
            "pixel",
            "--kind",
            "broadcast",
            "--action",
            "a.B",
            "--category",
            "c.D",
            "--category",
            "c.E",
            "--extras",
            r#"{"n": 3}"#,
            "--flag",
            "ACTIVITY_NEW_TASK",
            "--wait",
        ]) else {
            panic!("intent didn't parse")
        };
        let p =
            intent_params(&device, &kind, &[("action", action.as_deref()), ("data", None)], &categories, extras.as_deref(), &flags, wait)
                .expect("params");
        assert_eq!(
            p,
            json!({"device": "pixel", "kind": "broadcast", "action": "a.B", "categories": ["c.D", "c.E"], "extras": {"n": 3},
                "flags": ["ACTIVITY_NEW_TASK"], "wait": true})
        );
        let e = intent_params("d", "start", &[], &[], Some("{nope"), &[], false).expect_err("not JSON");
        assert!(e.contains("--extras isn't JSON"), "{e}");
        assert!(matches!(
            parse(&["app-links", "pixel", "com.a", "set", "--domain", "a.com", "--state", "selected"]),
            Ok(Cmd::AppLinks { .. })
        ));
    }

    #[test]
    fn android_xr_is_listed_as_a_vision_form_factor() {
        let mut s = sim_api::Session::default();
        let rows = sim_api::call_method(&mut s, "form_factors", &json!({"platform": "android"})).expect("rows");
        let out = form_factors_text(&rows);
        assert!(out.contains("vision    android  Android XR · Vision (inputs: Eye tracking, Hand tracking, Keyboard)"), "{out}");
        assert!(!out.contains("unsupported"), "{out}");
    }
}
