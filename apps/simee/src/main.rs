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
mod desktop_cli;
mod doctor;
mod mcp_install;
mod mcp_safety;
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
    /// iOS: `create NAME DEVICE_TYPE RUNTIME`. Android: `create NAME --platform android
    /// --system-image system-images;android-36;google_apis;arm64-v8a`.
    Create {
        name: String,
        /// iOS device type (name or identifier).
        device_type: Option<String>,
        /// iOS runtime (name or identifier).
        runtime: Option<String>,
        /// ios (default) or android.
        #[arg(long)]
        platform: Option<String>,
        /// Android system image, as an SDK package or a path.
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
        /// Seconds to wait for the first frame.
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
        /// iOS: park the last N devices once they settle (warm spares at about 0 CPU; see `park`).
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
    /// iOS: park a booted, settled spare (SIGSTOP its processes, never its launchd_sim), so it
    /// costs the host about nothing until `unpark` or a device command that needs it running
    /// (`info`, `processes` and screenshots leave it parked). Worth it for a
    /// spare that idles more than about 5 minutes; tools outside simee hang on it while parked.
    Park {
        device: String,
        /// Park a device that isn't settled (its work stops where it is).
        #[arg(long)]
        force: bool,
    },
    /// iOS: unpark a device (SIGCONT what `park` stopped) and wait until it is ready.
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
    Shutdown { device: String },
    /// Erase all content and settings (device must be shut down).
    Erase { device: String },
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
    /// side), and print how old it is. A device that is off answers with the frame kept before it
    /// shut down.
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
        /// Hold time in milliseconds (default: the platform's, Android 60, iOS 10).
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
    /// touch drags that rest before each lift (no fling). Prints how many strokes it took.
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
        /// iOS: `outer` or `inner` for an iPhone Duo's screen (`main` is the one in use).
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
    },
    /// Press a hardware button: home, lock (power), side, siri, apple-pay, action (iOS); back,
    /// volume-up, volume-down, recents, menu (Android); up, down, left, right, select, play-pause
    /// (TV remotes: the Siri Remote on Apple TV, where menu and back are its Menu button).
    Button {
        device: String,
        button: String,
        /// Hold time in milliseconds (default: 10 for home and lock on an iPhone or iPad, else 80).
        #[arg(long)]
        hold: Option<u64>,
    },
    /// Type text on the hardware keyboard (US layout).
    Type { device: String, text: String },
    /// Press a key by HID usage (page 7), e.g. 40 for Return.
    Key { device: String, usage: u32 },
    /// Open a URL.
    OpenUrl { device: String, url: String },
    /// Install an .app bundle.
    Install { device: String, path: String },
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
    },
    /// Terminate an app.
    Terminate { device: String, bundle_id: String },
    /// Time an app's start (cold, warm or hot): median and p90 over `--runs` starts.
    StartupTime {
        device: String,
        bundle_id: String,
        /// cold (the default), warm or hot.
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
    /// Grant or revoke a privacy permission for an app (photos, camera, contacts, all, ...).
    Privacy { device: String, action: String, service: String, bundle_id: String },
    /// Simulate a memory warning.
    MemoryWarning { device: String },
    /// iOS: bring back the input path simee uses after the device switched its input to dtuhidd
    /// (Xcode 27's Device Hub does; touches and keys are dropped until then). Restarts backboardd
    /// and SpringBoard, about 10 s.
    RepairInput { device: String },
    /// Rotate a device 90° clockwise, or (iOS) to an orientation. Without one, iOS turns one step from
    /// the orientation the device reports now, so a turn made elsewhere counts.
    Rotate {
        device: String,
        /// portrait, landscape-right, portrait-upside-down or landscape-left (iOS).
        #[arg(long)]
        orientation: Option<String>,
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
    /// wire format v1 (docs/observe.md) as one JSON line. Android only for now (iOS: #2118)
    Observe(observe_cli::ObserveArgs),
    /// The device's UI as it changes: the observe frame, then each diff as a JSON line, until the
    /// feed ends, `--count` frames, or Ctrl+C (docs/observe.md "Watching")
    Watch(observe_cli::WatchArgs),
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

fn main() -> Result<()> {
    let cli = Cli::parse();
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
            let result = sim_api::call(&path, method, with_set(params, set.as_deref()));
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
    let Some(set) = set else { return params };
    let mut params = if params.is_null() { json!({}) } else { params };
    if let Some(p) = params.as_object_mut() {
        p.entry("set").or_insert_with(|| json!(set));
    }
    params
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
    /// Starts a server when none answers (`SIMEE_AUTOSTART`); `None`: never.
    autostart: Option<Starter>,
    /// Auto-start was asked for and failed: a method that could go to a server fails, saying why.
    start_failed: bool,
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
            autostart: None,
            start_failed: false,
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
            match sim_api::Client::handshake(&socket, sim_api::HANDSHAKE_TIMEOUT) {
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
        let params = with_set(params, self.set.as_deref());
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
        let params = with_set(params, self.set.as_deref());
        let Some(client) = self.server.as_mut() else { anyhow::bail!("no server answered") };
        let result = client.call(method, &params);
        warn_deprecated(method);
        result.map_err(anyhow::Error::msg)
    }

    fn call_binary(&mut self, method: &str, params: Value) -> Result<(Value, Option<Vec<u8>>)> {
        self.route(method, params, true)
    }

    fn route(&mut self, method: &str, params: Value, binary: bool) -> Result<(Value, Option<Vec<u8>>)> {
        let params = with_set(params, self.set.as_deref());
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
                write!(out, "{}", list_text(&serde_json::from_value::<Vec<DeviceInfo>>(devices)?))?;
            }
        }
        Cmd::Doctor { json } => {
            let r = doctor::report(call("host", json!({})).ok().as_ref());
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
            let runtimes = call("runtimes", json!({}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&runtimes)?)?;
            } else {
                for r in items(&runtimes) {
                    let note = if r["available"] == true { "" } else { " (unavailable)" };
                    let (name, version, build, id) = (text(&r["name"]), text(&r["version"]), text(&r["build"]), text(&r["identifier"]));
                    writeln!(out, "{name} ({version} - {build}) - {id}{note}")?;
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
        Cmd::Create { name, device_type, runtime, platform, system_image, form_factor, device, profile, companion, kind, created_by } => {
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
            let d = call("create", params)?;
            writeln!(out, "{}", text(&d["udid"]))?;
            if let Some(id) = d["link"]["id"].as_str() {
                writeln!(err, "linked: {id} ({}, {})", text(&d["link"]["kind"]), text(&d["link"]["state"]))?;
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
            companions,
            admission,
            admission_timeout,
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
            if companions {
                params["companions"] = json!(true);
            }
            set_admission(&mut params, admission, admission_timeout);
            for (key, source) in [("camera_back", camera_back), ("camera_front", camera_front)] {
                if let Some(source) = source {
                    params[key] = json!(camera_source(&source));
                }
            }
            let timed = call("boot", params)?;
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
            let r = call("boot_many", params)?;
            for c in r["cloned"].as_array().into_iter().flatten() {
                writeln!(err, "simee: cloned {} as {} in {} s", text(&c["device"]), text(&c["name"]), c["clone_s"])?;
            }
            let n = if clone_from.is_some() { count.unwrap_or(0) as usize } else { devices.len() };
            print_boot_many(&r, n, json, out, err)?;
        }
        Cmd::Park { device, force } => {
            let r = call("park", json!({"device": device, "force": force}))?;
            writeln!(out, "{}", park_line(&r))?;
            if let Some(note) = r["note"].as_str() {
                writeln!(err, "simee: {note}")?;
            }
            for e in items(&r["errors"]) {
                writeln!(err, "simee: not stopped: {}", text(e))?;
            }
        }
        Cmd::Unpark { device, no_ready, ready_timeout } => {
            let r = call("unpark", json!({"device": device, "ready": !no_ready, "ready_timeout_s": ready_timeout}))?;
            let mut line = String::new();
            for key in ["device", "parked", "continued", "recovered", "gone", "cont_ms", "parked_s", "answer_ms", "ready_ms"] {
                if let Some(v) = r.get(key).filter(|v| !v.is_null()) {
                    line.push_str(&format!("{}{key}={}", if line.is_empty() { "" } else { " " }, text(v)));
                }
            }
            writeln!(out, "{line}")?;
            if let Some(e) = r["ready_error"].as_str() {
                writeln!(err, "simee: continued, not ready: {e}")?;
            }
        }
        Cmd::Settle { device, timeout, settle_cpu } => {
            let mut params = json!({"device": device, "timeout_s": timeout});
            if let Some(c) = settle_cpu {
                params["foreground"] = json!(c == SettleCpu::Foreground);
            }
            let r = call("settle", params)?;
            let mut line = format!("settle_s={} procs={} cpu_pct={}", r["settle_s"], r["procs"], r["cpu_pct"]);
            for key in ["foreground_cpu_pct", "background_cpu_pct"] {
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
        Cmd::Shutdown { device } => drop(call("shutdown", json!({"device": device}))?),
        Cmd::Erase { device } => drop(call("erase", json!({"device": device}))?),
        // To stdout: the image comes back raw (a binary reply from a server), never as base64.
        Cmd::Screenshot { device, path, display, scale, max_size, format, quality, simulate, severity } => {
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
                anyhow::bail!("{} has no frame yet", r["device"].as_str().unwrap_or("the device"));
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
            writeln!(out, "{} strokes", r["strokes"])?;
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
        Cmd::DragAndDrop { device, from_x, from_y, to_x, to_y, hold_ms, duration_ms, release_hold_ms, display } => {
            let mut params = json!({
                "device": device, "from": {"x": from_x, "y": from_y}, "to": {"x": to_x, "y": to_y}, "display": display,
            });
            put(
                &mut params,
                [("hold_ms", json!(hold_ms)), ("duration_ms", json!(duration_ms)), ("release_hold_ms", json!(release_hold_ms))],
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
        Cmd::Key { device, usage } => {
            call("key", json!({"device": device, "usage": usage}))?;
            input = true;
        }
        Cmd::OpenUrl { device, url } => drop(call("open_url", json!({"device": device, "url": url}))?),
        Cmd::Install { device, path } => drop(call("install", json!({"device": device, "path": absolute(&path)}))?),
        Cmd::Uninstall { device, bundle_id } => drop(call("uninstall", json!({"device": device, "bundle_id": bundle_id}))?),
        Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging } => {
            writeln!(out, "{}", call("launch", launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging))?["pid"])?
        }
        Cmd::Terminate { device, bundle_id } => drop(call("terminate", json!({"device": device, "bundle_id": bundle_id}))?),
        Cmd::StartupTime { device, bundle_id, kind, runs } => {
            let r = call("startup_time", json!({"device": device, "bundle_id": bundle_id, "kind": kind, "runs": runs}))?;
            writeln!(
                out,
                "{} start of {bundle_id}: median {} ms, p90 {} ms over {} runs",
                r["kind"].as_str().unwrap_or(&kind),
                number(&r["median_ms"]),
                number(&r["p90_ms"]),
                r["runs"]
            )?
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
        Cmd::Privacy { device, action, service, bundle_id } => {
            drop(call("privacy", json!({"device": device, "action": action, "service": service, "bundle_id": bundle_id}))?)
        }
        Cmd::MemoryWarning { device } => drop(call("memory_warning", json!({"device": device}))?),
        Cmd::RepairInput { device } => {
            let r = call("repair_input", json!({"device": device}))?;
            let path = |v: &Value| v["path"].as_str().unwrap_or("unknown").to_owned();
            let ms = r["elapsed_ms"].as_u64().unwrap_or(0);
            writeln!(out, "input path: {} before, {} after ({ms} ms)", path(&r["before"]), path(&r["after"]))?;
            if let Some(note) = r["after"]["note"].as_str() {
                writeln!(out, "{note}")?;
            }
        }
        Cmd::Rotate { device, orientation } => {
            let r = call("rotate", json!({"device": device, "orientation": orientation}))?;
            if let Some(o) = r["orientation"].as_str() {
                writeln!(out, "{o}")?;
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
        Cmd::Exec { device, env, program, args } => {
            let env: serde_json::Map<String, Value> =
                env.iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), Value::from(v))).collect();
            let result = call("exec", json!({"device": device, "program": program, "args": args, "env": env}))?;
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
        GoldenCmd::Ensure { device_type, runtime, name, rebuild, settle_timeout, json } => {
            let mut params = json!({"device_type": device_type, "runtime": runtime, "rebuild": rebuild});
            if let Some(n) = name {
                params["name"] = json!(n);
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
    for key in ["stopped", "procs", "passes", "gone", "stop_ms", "settle_check_s"] {
        if let Some(v) = r.get(key) {
            line.push_str(&format!(" {key}={v}"));
        }
    }
    line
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
fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or_default()
}

/// `list` without `--json`: devices grouped under their runtime, as `simctl list` prints them, each
/// labeled with its sub-platform and form factor.
fn list_text(devices: &[DeviceInfo]) -> String {
    let mut out = String::new();
    let mut runtime = "";
    for d in devices {
        if d.runtime_id != runtime {
            runtime = &d.runtime_id;
            out.push_str(&format!("-- {runtime} --\n"));
        }
        let note = if d.available { "" } else { " (unavailable)" };
        let runner = d.runner.map_or(String::new(), |r| format!(" (emulator: {})", r.as_str()));
        out.push_str(&format!("    {} ({}) ({}){note} [{}]{runner}\n", d.name, d.udid, d.state.as_str(), d.label()));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let devices: Vec<DeviceInfo> = serde_json::from_value(json!([
            {"udid": "A", "name": "iPhone 17", "state": "Booted", "runtime_id": "rt.iOS-26-5", "device_type_id": "t", "available": true,
             "platform": "ios", "form_factor": "phone", "sub_platform": "ios"},
            {"udid": "B", "name": "iPad", "state": "Shutting Down", "runtime_id": "rt.iOS-26-5", "device_type_id": "t", "available": false,
             "platform": "ios", "form_factor": "tablet", "sub_platform": "ipados"},
            {"udid": "C", "name": "Odd", "state": "Shutdown", "runtime_id": "rt.watchOS-26-0", "device_type_id": "t", "available": true,
             "platform": "ios", "form_factor": null, "sub_platform": null},
        ]))
        .expect("devices");
        assert_eq!(
            list_text(&devices),
            "-- rt.iOS-26-5 --\n    iPhone 17 (A) (Booted) [iOS · Phone]\n    iPad (B) (Shutting Down) (unavailable) [iPadOS · Tablet]\n\
             -- rt.watchOS-26-0 --\n    Odd (C) (Shutdown) [iOS]\n"
        );
    }

    #[test]
    fn list_names_the_emulator_of_running_android_devices() {
        let devices: Vec<DeviceInfo> = serde_json::from_value(json!([
            {"udid": "p1", "name": "p1", "state": "Booted", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": "simee"},
            {"udid": "p2", "name": "p2", "state": "Booted", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": "stock"},
            {"udid": "p3", "name": "p3", "state": "Shutdown", "runtime_id": "r", "device_type_id": "t", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": null},
        ]))
        .expect("devices");
        let out = list_text(&devices);
        assert!(out.contains("p1 (p1) (Booted) [Android · Phone] (emulator: simee)\n"), "{out}");
        assert!(out.contains("(emulator: stock)\n"), "{out}");
        assert!(out.contains("p3 (p3) (Shutdown) [Android · Phone]\n"), "{out}");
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

    /// #1807: `simee launch --malloc-stack-logging` sends the `launch` method's flag, and only when given.
    #[test]
    fn launch_sends_malloc_stack_logging_only_when_given() {
        let parse = |args: &[&str]| Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied())).map(|c| c.command);
        let Ok(Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging }) =
            parse(&["launch", "Pixel", "com.example", "--malloc-stack-logging"])
        else {
            panic!("launch --malloc-stack-logging didn't parse");
        };
        assert_eq!(
            launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging),
            json!({"device": "Pixel", "bundle_id": "com.example", "malloc_stack_logging": true})
        );
        let Ok(Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging }) = parse(&["launch", "Pixel", "com.example"]) else {
            panic!("launch didn't parse");
        };
        assert_eq!(
            launch_params(&device, &bundle_id, ui_trace, malloc_stack_logging),
            json!({"device": "Pixel", "bundle_id": "com.example"})
        );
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
        let Ok(Cmd::DragAndDrop { device, from_x, from_y, to_x, to_y, hold_ms, duration_ms, release_hold_ms, display }) =
            parse(&["drag-and-drop", "Pixel", "100", "200", "100", "-5", "--hold-ms", "800", "--display", "inner"])
        else {
            panic!("drag-and-drop didn't parse");
        };
        assert_eq!((device.as_str(), from_x, from_y, to_x, to_y), ("Pixel", 100.0, 200.0, 100.0, -5.0));
        assert_eq!((hold_ms, duration_ms, release_hold_ms, display.as_str()), (Some(800), None, None, "inner"));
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
    fn numbers_print_like_f64() {
        assert_eq!(format!("{}x{} @{}x", number(&json!(1206.0)), number(&json!(2622)), number(&json!(3.0))), "1206x2622 @3x");
    }

    #[test]
    fn every_command_names_a_real_method() {
        for m in ["devices", "runtimes", "device_types", "create", "delete", "boot", "shutdown", "erase", "screenshot", "tap", "swipe"] {
            assert!(sim_api::METHODS.iter().any(|(name, ..)| *name == m), "{m}");
        }
        for m in ["button", "type", "key", "open_url", "install", "uninstall", "launch", "terminate", "startup_time", "apps", "appearance"]
        {
            assert!(sim_api::METHODS.iter().any(|(name, ..)| *name == m), "{m}");
        }
        for m in [
            "location",
            "privacy",
            "memory_warning",
            "repair_input",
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
        assert!(matches!(parse(&["boot-many", "a"]), Ok(Cmd::BootMany { park_spare: None, .. })), "none parked unless asked");
        assert!(matches!(parse(&["park", "a"]), Ok(Cmd::Park { force: false, .. })));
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
        let mut transport = Transport::open(&socket);
        assert_eq!(outputs(&mut transport, &["form-factors"]), expected);
        assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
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
        assert_eq!(err.to_string(), "no device matches `nope` (searched the Android AVDs)");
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
    fn android_xr_is_listed_as_a_vision_form_factor() {
        let mut s = sim_api::Session::default();
        let rows = sim_api::call_method(&mut s, "form_factors", &json!({"platform": "android"})).expect("rows");
        let out = form_factors_text(&rows);
        assert!(out.contains("vision    android  Android XR · Vision (inputs: Eye tracking, Hand tracking, Keyboard)"), "{out}");
        assert!(!out.contains("unsupported"), "{out}");
    }
}
