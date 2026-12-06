//! What each method in [`METHODS`](crate::METHODS) does and where it belongs, beyond its name and
//! parameters: its effect (what a front end's approval prompts read: the MCP server's tool
//! annotations) and its group (the MCP server's toolsets). Every method is classified here on
//! purpose (a test fails for one that isn't), since a client may auto-approve what is read-only.

/// What a method does to a device or the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing, on the device or the host.
    Read,
    /// Sets something to a value; repeating it changes nothing more.
    Set,
    /// Does something each time it is called (input, a boot) without destroying anything.
    Act,
    /// May lose data, run code or change what's running; repeating it can differ.
    Danger,
    /// Destroys or overwrites something; repeating it changes nothing more.
    Destroy,
}

impl Effect {
    /// Whether it changes nothing.
    pub fn read_only(self) -> bool {
        self == Effect::Read
    }

    /// Whether it may destroy or overwrite something, or run code that might.
    pub fn destructive(self) -> bool {
        matches!(self, Effect::Danger | Effect::Destroy)
    }

    /// Whether calling it again with the same arguments changes nothing more.
    pub fn idempotent(self) -> bool {
        matches!(self, Effect::Read | Effect::Set | Effect::Destroy)
    }

    /// One sentence for a description an agent reads.
    pub fn sentence(self) -> &'static str {
        match self {
            Effect::Read => "Read-only: changes nothing.",
            Effect::Set => "Sets a value; repeating it changes nothing more.",
            Effect::Act => "Acts on the device each time it is called.",
            Effect::Danger => "Caution: runs code, restarts or replaces state, or writes files; repeating it can differ.",
            Effect::Destroy => "Destructive: deletes, stops or overwrites something; deleted data is not recovered.",
        }
    }
}

/// The effect of `method`, or `None` for one nobody has classified (a front end then assumes the
/// worst: it writes, and may destroy).
pub fn effect(method: &str) -> Option<Effect> {
    use Effect::*;
    Some(match method {
        "prefs_stores" | "prefs_read" | "prefs_watch" => Read,
        // The UI reader (#2121): reads the screen; starting the reader takes the device's one
        // UiAutomation connection, which another client then can't have until it is released.
        "observe" | "watch" => Read,
        "prefs_write" | "prefs_delete" | "prefs_batch" => Destroy,
        // An app's SQLite databases (#185): listing, the schema and a query read (read-only, a
        // query on `-readonly` and `query_only`); `db_exec` writes the app's live data, as `prefs_write` does.
        "db_list" | "db_tables" | "db_query" => Read,
        "db_exec" => Destroy,
        // A device's trusted CAs (#685): installing one changes what the device trusts, as
        // `network_inspect` does; removing one takes trust away.
        "certs" => Read,
        // The host's inspection CA and the devices given it (#1372): files read, nothing made.
        "inspect_ca" => Read,
        "cert_install" => Danger,
        "cert_remove" => Destroy,
        // Read a corpse of the app: nothing on the device changes.
        // `mem_heap` on Android freezes the app for a moment while ART writes the dump and keeps it as a
        // record of simee's own (the perf store's, retention-capped): it observes the app and changes
        // nothing on the device, as `mem_leaks`' scan, which stops its threads for a moment, doesn't.
        "mem_leaks" | "mem_heap" | "mem_vmmap" | "mem_history" | "mem_meminfo" | "mem_alloc_sites" | "hang_watch" => Read,
        // Observes an app over a window and keeps it as a record of simee's own, as `mem_heap` does.
        // The inspector's agent is a debugger attached to the app for the window (its breakpoints
        // cleared at the end, its file left in the app's code cache for the next one); the trace
        // source is the system's own `perfetto`. On iOS it reads the trace of a library inserted at
        // `launch {ui_trace}`, or records with `xctrace`. None changes what the app or the device does,
        // except `ui_updates {relaunch: true}`, which terminates an untraced app and launches it again
        // (`call_effect`).
        "ui_updates" | "a11y_tree" | "a11y_element" => Read,
        // ART's method tracing of the app for the window: a profiler on the app, nothing kept on the device.
        "method_trace" => Read,
        // Samples the vCPUs from the hypervisor: nothing changes in the guest but kptr_restrict,
        // lowered for one kallsyms read and put back; the profile's files go in the AVD's state dir.
        "profile_vm" => Read,
        // A stream sends the screen to a URL (and, with input, takes a viewer's touches); status
        // only renews a lease; stop ends it.
        "stream_start" => Danger,
        "stream_status" | "streams" => Read,
        "stream_stop" => Destroy,
        // A recording writes files under the state directory and encodes the screen (#1040); stopping
        // it twice changes nothing more; `recording` with `keep` sets a flag (`call_effect`).
        "record_start" | "record_mark" => Act,
        "record_stop" | "recording_attach" => Set,
        // The ring (#1049) holds the screen in memory; arming it twice changes nothing. A save
        // writes a new recording, as a start does.
        "record_ring" => Set,
        "record_save" => Act,
        "record_status" | "recordings" | "recording" | "recording_frame" => Read,
        // Rows leave redacted; `reveal` raises the call to Danger (`call_effect`, as `network_flows`).
        "recording_events" => Read,
        // Replaces whatever host file is at the caller's path (like `export`); `reveal` writes secrets too (`call_effect`).
        "recording_export" => Danger,
        "recording_delete" => Destroy,
        // The performance store: reads, opening a record on the host, and deleting. Retention reads
        // with no parameters; with them it prunes at once what the new limits drop (`records_gb: 0`
        // deletes every record), so it is a deletion like `perf_record_delete`.
        "perf_series" | "perf_metrics" | "perf_records" | "perf_record" | "mem_artifacts" | "mem_artifact" => Read,
        "perf_record_open" => Act,
        "perf_retention" | "perf_record_delete" | "mem_artifact_delete" => Destroy,
        // The farm (#207): its status reads; the ceiling, given one, is set for every process.
        "farm_status" => Read,
        "farm_ceiling" => Set,
        // The 3D view of this process (#156): reads, and sets the camera and a device's turn.
        "scene_get" => Read,
        "scene_set" => Set,
        // Like `screenshot`: reads the device and the scene; `scene_render` may write its PNG to `path`.
        "scene_describe" | "scene_render" | "scene_locate" => Read,
        // A tap on the device, where a point of the scene lands.
        "scene_tap" => Act,
        // Plays steps of `scene_set`; one that folds a device folds the guest.
        "scene_play" => Set,
        // A check reads the store and keeps a failure as a budget_breach record of simee's own (the
        // store's, retention-capped), as `mem_heap` keeps a dump: it changes nothing else. Recording a
        // baseline overwrites one of the same name.
        "perf_check" | "perf_baselines" => Read,
        // Mock rules (#708): listing reads; setting is under Danger, with `network_shape`.
        "network_mocks" => Read,
        // Breakpoints (#709): listing what is held reads (credentials redacted); setting the rules
        // and releasing a hold (which can edit what the app receives) are under Danger below.
        "network_paused" => Read,
        // The host's SDK, AVD homes and goldens, listed (#859).
        "tooling_inventory" => Read,
        // Reads the manifest cache and fetches manifests older than a day: no archive, no change to the SDK (#860).
        "tooling_check" => Read,
        // The approval policy and pins (#863): each reads with no parameters and sets with them.
        "tooling_policy" | "tooling_pin" => Set,
        // Downloads into the SDK's download area and unpacks beside the install: nothing in use changes (#862).
        "tooling_stage" => Act,
        // They replace installed packages (the old copy is kept for a week, then deleted).
        "tooling_apply" | "tooling_rollback" => Danger,
        // The plan reads; a run deletes (`call_effect`). Its candidates are idle, unreferenced and unpinned.
        "tooling_cleanup" => Destroy,
        // Guided Apple setup (#1357): the plan reads (it saves itself under its token in simee's own
        // state, nothing of the host's); a run installs Homebrew, formulae, an Xcode and
        // runtimes and accepts Apple's license, under the plan's token.
        "tooling_setup_plan" => Read,
        // Disk use (#1495): the listing reads; marks set; a reclaim's plan reads and its run deletes (`call_effect`).
        "storage" => Read,
        "storage_mark" => Set,
        // iOS goldens (#1100): ensure returns the valid one or builds it (and replaces a stale one);
        // asking again changes nothing more.
        "golden_ensure" => Set,
        "golden_list" => Read,
        "reclaim" => Destroy,
        "tooling_setup" => Danger,
        // simee's own Xcode pin (#866): a read with no parameters; setting it changes only simee's and its children's `DEVELOPER_DIR`.
        "tooling_xcode" => Set,
        "perf_baseline" => Destroy,
        "help" | "identity" | "host" | "devices_usage" | "form_factors" | "devices" | "runtimes" | "device_types" | "screen"
        | "safe_area" | "screenshot" | "thumbnail" | "wait_idle" | "frames" | "frame_stats" | "apps" | "ca_debug_state" | "logs"
        | "processes" | "connections" | "traffic" | "containers" | "ls" | "read" | "du" | "crash_reports" | "info" | "defaults_read"
        | "network_state" | "network_flows" | "network_env" | "audio_state" | "settle" | "admission_check" | "camera_sources"
        | "camera_links" | "links" | "link_status" => Read,
        // Replaces whatever host file is at the caller's path (like `export`); with bodies or reveal
        // it writes secrets too (`call_effect`).
        "network_har" => Danger,
        // A device parked (or unparked) again changes nothing more (#653).
        "park" | "unpark" => Set,
        // Saved with the device and applied live: linking the same source again changes nothing.
        "camera_link" | "camera_unlink" => Set,
        // Linking the same devices again returns the link they make. CoreSimulator's unpair may shut
        // the watch down and erase it (docs/design/device-links.md, open question 12).
        "link" => Set,
        "unlink" => Destroy,
        "appearance"
        | "location"
        | "status_bar"
        | "clear_status_bar"
        | "content_size"
        | "increase_contrast"
        | "accessibility"
        | "accessibility_reset"
        | "dynamic_island"
        | "backlight"
        | "keyboard_language"
        | "hardware_keyboard"
        | "keyboard_layout"
        | "ca_debug"
        | "network_clear"
        | "audio_volume"
        | "audio_route"
        | "audio_mute"
        | "fold"
        | "environment"
        | "device_finish"
        | "carplay"
        | "profile"
        | "privacy"
        | "car_stop" => Set,
        // The console's battery, radio and sensors (#160): each reads back what it set.
        "battery" | "cellular" | "sensor" | "port_reverse" => Set,
        // Fault injection (#165): kills apps and fills /data; repeating a trim or kill can differ.
        "fault" => Danger,
        "fault_state" => Read,
        // Android's display density and size (#159): reads back what it set; reset puts both back.
        "display_density" => Set,
        // The clipboard (#162): reading changes nothing; setting the same text again changes nothing more.
        "clipboard_get" => Read,
        "clipboard_set" => Set,
        // Language, locale, time zone and right-to-left (#164): an Android language or locale change
        // can `am restart` the framework, which stops every app, as `terminate` stops one.
        "locale" => Danger,
        // Photos and videos into the library (#163): each call adds copies (Android names them
        // apart, never replacing a file), so a repeat adds more.
        "add_media" => Act,
        // Reads; with a target, sizes the balloon and reads back what it holds.
        "memory" => Set,
        // A call rings and an SMS is stored each time; a shake swings the accelerometer and puts it back.
        "phone_call" | "sms" | "shake" => Act,
        // A route moves the location over time; a motion trace reads the sensors or plays them and puts them back (#191).
        "location_route" | "motion_trace" => Act,
        "create" | "boot" | "boot_many" | "clone" | "rename" | "tap" | "swipe" | "scroll" | "touch" | "button" | "type" | "key"
        | "open_url" | "install" | "memory_warning" | "biometric" | "rotate" | "rotary" | "watch_gesture" | "remote_swipe" | "xr"
        | "touchpad" | "select" | "stylus" | "pointer" | "vision" | "vehicle" | "audio_capture_stop" | "contrast_check" | "import"
        | "car_start" => Act,
        // Several fingers at once, a drag along a path, and a drag and drop (#1176).
        "pinch" | "multi_touch" | "drag_path" | "drag_and_drop" => Act,
        // Restarts backboardd and SpringBoard (#1177): the app in front goes to the background, as with home.
        "repair_input" => Act,
        // Runs programs, starts apps with an environment, replaces a network profile (inject "boot"
        // reboots the device), delivers a payload, writes a recording or a bundle to a path, drives
        // the console, signals a process. `notify` is here for Android, where it is an `am broadcast`
        // with arbitrary typed extras, sent as the shell user (who holds many development
        // permissions) to any exported receiver of any app: closer to `push` than to a tap.
        // `network_inspect` changes what the device trusts (a root CA) and reads its HTTPS;
        // `network_replay` sends a captured request again, with the device's credentials, to a
        // server that may act on it (a POST twice). `network_mock` changes what apps receive
        // (answers, delays, rewrites), as `network_shape` does what they can reach.
        "exec"
        | "launch"
        | "startup_time"
        | "push"
        | "notify"
        | "network_shape"
        | "network_mock"
        | "network_breakpoints"
        | "network_release"
        | "network_inspect"
        | "network_replay"
        | "console"
        | "audio_capture_start"
        | "kill"
        | "app_export"
        | "export" => Danger,
        "delete" | "erase" | "shutdown" | "rm" | "uninstall" | "terminate" | "reset_keychain" | "clear_container" | "write"
        | "defaults_write" | "app_import" => Destroy,
        _ => return None,
    })
}

/// The effect of one call, which its arguments can move from its method's [`effect`]. Raised: a
/// `network_flows` with `reveal: true` returns decrypted bodies and credential headers as sent
/// (bearer tokens, cookies), and a `network_har` with `bodies` or `reveal` writes them to a file
/// ([`crate::reveals_secrets`]), so each is `Danger`; a read-only client can't make it and any
/// other confirms it. Lowered: a `farm_ceiling` with no `ceiling` only reads.
pub fn call_effect(method: &str, params: &serde_json::Value) -> Option<Effect> {
    if crate::inspect::reveals_secrets(method, params) {
        return Some(Effect::Danger);
    }
    // With no ceiling given, `farm_ceiling` only reads it.
    if method == "farm_ceiling" && params.get("ceiling").is_none_or(serde_json::Value::is_null) {
        return Some(Effect::Read);
    }
    // With nothing to change, the tooling policy and pins only read.
    if method == "tooling_policy" && !crate::tooling::policy_sets(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_pin" && !crate::tooling::pin_sets(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_xcode" && !crate::tooling::xcode_sets(params) {
        return Some(Effect::Read);
    }
    // `recording` reads a manifest; with `keep` it pins or unpins the recording, with `label` it names it.
    if method == "recording" && ["keep", "label"].iter().any(|k| params.get(k).is_some_and(|v| !v.is_null())) {
        return Some(Effect::Set);
    }
    // `logs` reads; `stop_stream: true` stops the device's kept stream, which other clients and
    // watches use, and drops its kept history.
    if method == "logs" && params.get("stop_stream").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Set);
    }
    // `watch` reads; `stop: true` ends the device's feed, which every caller in the process shares
    // (their next poll starts a new one and is reset), as `logs {stop_stream: true}` does.
    if method == "watch" && params.get("stop").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Set);
    }
    // A cleanup is a dry run unless it says otherwise: it plans and reads.
    if method == "tooling_cleanup" && !crate::tooling::cleanup::executes(params) {
        return Some(Effect::Read);
    }
    if method == "reclaim" && !crate::storage::executes(params) {
        return Some(Effect::Read);
    }
    // `ui_updates {relaunch: true}` terminates an app that wasn't launched with the tracer and
    // launches it again (#738): `launch`'s class, Danger (it restarts what's running and resets the
    // app's state). Not `terminate`'s Destroy: the app is running again afterwards, nothing is
    // left deleted or stopped, and a second call differs from the first (it finds the app traced).
    if method == "ui_updates" && params.get("relaunch").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Danger);
    }
    effect(method)
}

/// Whether `method` reaches beyond the device and the host: `open_url` hands a URL to the device,
/// which may fetch it from anywhere, `stream_start` sends the screen to a media server that
/// relays it to any viewer, `tooling_check` fetches Google's SDK manifests and `tooling_stage` its
/// archives, and `tooling_setup` downloads Homebrew, formulae, an Xcode and runtimes. Everything else stays on this machine.
pub fn open_world(method: &str) -> bool {
    matches!(method, "open_url" | "stream_start" | "tooling_check" | "tooling_stage" | "tooling_apply" | "tooling_setup")
}

/// What a method is for: the MCP server's toolsets, which a client picks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Listing, creating, booting and destroying devices.
    Lifecycle,
    /// Installing, launching and stopping apps, and what they may do.
    Apps,
    /// Touches, buttons, keys, gestures and the hardware a form factor has.
    Input,
    /// The screen, contrast and logs.
    Observe,
    /// The device's settings and simulated conditions.
    Settings,
    /// Processes, sockets, memory, render overlays, programs, the console.
    Debug,
    /// The device's files and preference domains.
    Files,
    /// An app's typed preference stores.
    Prefs,
    /// Network shaping.
    Network,
    /// The device's audio on the host.
    Audio,
    /// The screen streamed over WebRTC (WHIP).
    Stream,
    /// The device's cameras and the host's camera sources.
    Camera,
    /// The host and the server itself.
    Host,
    /// Performance history: series, records and their retention.
    Perf,
    /// Recording a device: takes, markers and the recordings on disk.
    Record,
}

impl Group {
    pub const ALL: [Group; 15] = [
        Group::Lifecycle,
        Group::Apps,
        Group::Input,
        Group::Observe,
        Group::Settings,
        Group::Debug,
        Group::Files,
        Group::Prefs,
        Group::Network,
        Group::Audio,
        Group::Stream,
        Group::Camera,
        Group::Host,
        Group::Perf,
        Group::Record,
    ];

    /// The name a client picks it by.
    pub fn name(self) -> &'static str {
        match self {
            Group::Lifecycle => "lifecycle",
            Group::Apps => "apps",
            Group::Input => "input",
            Group::Observe => "observe",
            Group::Settings => "settings",
            Group::Debug => "debug",
            Group::Files => "files",
            Group::Prefs => "prefs",
            Group::Network => "network",
            Group::Audio => "audio",
            Group::Stream => "stream",
            Group::Camera => "camera",
            Group::Host => "host",
            Group::Perf => "perf",
            Group::Record => "record",
        }
    }

    pub fn from_name(name: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == name)
    }
}

/// The group of `method`, or `None` for one nobody has placed.
pub fn group(method: &str) -> Option<Group> {
    use Group::*;
    Some(match method {
        "help" | "identity" | "host" | "devices_usage" | "farm_status" | "farm_ceiling" | "scene_get" | "scene_set" | "scene_describe"
        | "scene_render" | "scene_locate" | "scene_tap" | "scene_play" | "tooling_inventory" | "tooling_check" | "tooling_policy"
        | "tooling_pin" | "tooling_stage" | "tooling_apply" | "tooling_rollback" | "tooling_cleanup" | "tooling_setup_plan"
        | "tooling_setup" | "tooling_xcode" | "storage" | "reclaim" | "storage_mark" => Host,
        "form_factors" | "devices" | "runtimes" | "device_types" | "create" | "delete" | "boot" | "boot_many" | "admission_check"
        | "settle" | "profile" | "clone" | "rename" | "export" | "import" | "shutdown" | "erase" | "info" | "park" | "unpark" => Lifecycle,
        "golden_ensure" | "golden_list" => Lifecycle,
        // Pairing is creating and booting devices together (docs/design/device-links.md).
        "link" | "unlink" | "links" | "link_status" => Lifecycle,
        "screen" | "safe_area" | "screenshot" | "thumbnail" | "wait_idle" | "frames" | "frame_stats" | "contrast_check" | "logs"
        | "ui_updates" | "a11y_tree" | "a11y_element" | "method_trace" | "observe" | "watch" | "profile_vm" => Observe,
        "tap" | "swipe" | "scroll" | "touch" | "button" | "type" | "key" | "select" | "rotate" | "fold" | "xr" | "touchpad" | "stylus"
        | "rotary" | "watch_gesture" | "remote_swipe" | "pointer" | "vision" | "biometric" | "sensor" | "shake" | "motion_trace"
        | "repair_input" => Input,
        "pinch" | "multi_touch" | "drag_path" | "drag_and_drop" => Input,
        "open_url" | "install" | "uninstall" | "launch" | "startup_time" | "terminate" | "apps" | "privacy" | "push" => Apps,
        "appearance"
        | "location"
        | "status_bar"
        | "clear_status_bar"
        | "content_size"
        | "increase_contrast"
        | "accessibility"
        | "accessibility_reset"
        | "dynamic_island"
        | "backlight"
        | "keyboard_language"
        | "hardware_keyboard"
        | "keyboard_layout"
        | "memory_warning"
        | "notify"
        | "carplay"
        | "vehicle"
        | "car_start"
        | "car_stop"
        | "battery"
        | "phone_call"
        | "sms"
        | "environment"
        | "device_finish"
        | "location_route" => Settings,
        // Simulated conditions (#165).
        "fault" | "fault_state" => Settings,
        "display_density" => Settings,
        // Beside `type`, which pastes through the same clipboard.
        "clipboard_get" | "clipboard_set" => Input,
        "locale" => Settings,
        "add_media" => Settings,
        "ca_debug" | "ca_debug_state" | "exec" | "processes" | "kill" | "connections" | "traffic" | "mem_leaks" | "mem_heap"
        | "mem_vmmap" | "mem_history" | "mem_meminfo" | "mem_alloc_sites" | "hang_watch" | "memory" | "crash_reports" | "console" => Debug,
        "containers" | "ls" | "read" | "write" | "rm" | "du" | "clear_container" | "defaults_read" | "defaults_write"
        | "reset_keychain" | "app_export" | "app_import" => Files,
        // An app's databases are files in its containers, reached as `ls` and `read` reach them.
        "db_list" | "db_tables" | "db_query" | "db_exec" => Files,
        "prefs_stores" | "prefs_read" | "prefs_write" | "prefs_delete" | "prefs_batch" | "prefs_watch" => Prefs,
        "network_shape"
        | "network_state"
        | "network_flows"
        | "network_har"
        | "network_replay"
        | "network_mock"
        | "network_mocks"
        | "network_breakpoints"
        | "network_paused"
        | "network_release"
        | "network_inspect"
        | "network_clear"
        | "port_reverse"
        | "network_env"
        | "cellular" => Network,
        "certs" | "cert_install" | "cert_remove" | "inspect_ca" => Network,
        "audio_state" | "audio_volume" | "audio_route" | "audio_capture_start" | "audio_capture_stop" | "audio_mute" => Audio,
        "stream_start" | "stream_status" | "stream_stop" | "streams" => Stream,
        "camera_sources" | "camera_link" | "camera_unlink" | "camera_links" => Camera,
        m if crate::perf::is_method(m) => Perf,
        m if crate::record::is_method(m) => Record,
        _ => return None,
    })
}

/// The methods a general agent needs to drive a device: find and boot it, see its screen, touch,
/// type and press buttons, install and run an app, read its logs. The MCP server's default
/// toolset (`core`), with its device view.
pub const CORE: &[&str] = &[
    "devices",
    "boot",
    "shutdown",
    "info",
    "screen",
    "screenshot",
    "tap",
    "swipe",
    "type",
    "key",
    "button",
    "rotate",
    "open_url",
    "install",
    "uninstall",
    "launch",
    "terminate",
    "apps",
    "logs",
    "appearance",
    "location",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::METHODS;

    /// The tooling policy and pins read with nothing to change and set otherwise (#863).
    #[test]
    fn tooling_policy_and_pin_read_until_they_set() {
        use serde_json::json;
        assert_eq!(call_effect("tooling_policy", &json!({})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_policy", &json!({"download": null})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_policy", &json!({"apply": "never"})), Some(Effect::Set));
        assert_eq!(call_effect("tooling_policy", &json!({"snapshot_lock": true})), Some(Effect::Set));
        assert_eq!(call_effect("tooling_pin", &json!({})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_pin", &json!({"item": "platform-tools", "unpin": true})), Some(Effect::Set));
    }

    /// `logs` reads, until `stop_stream: true` stops the device's kept stream.
    #[test]
    fn logs_with_stop_stream_sets() {
        use serde_json::json;
        assert_eq!(call_effect("logs", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": false})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": null})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": true})), Some(Effect::Set));
    }

    /// `observe` and `watch` read, until `watch {stop: true}` ends the device's shared feed.
    #[test]
    fn watch_with_stop_sets() {
        use serde_json::json;
        assert_eq!(call_effect("observe", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("observe", &json!({"device": "d", "stop": true})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": false})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": null})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": true})), Some(Effect::Set));
    }

    /// `ui_updates` reads, until `relaunch: true` lets it terminate and launch the app (#738): then
    /// it is `launch`'s class, which a read-only client can't call.
    #[test]
    fn ui_updates_with_relaunch_is_in_launch_class() {
        use serde_json::json;
        assert_eq!(call_effect("ui_updates", &json!({"app": "a"})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": false})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": null})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": true})), Some(Effect::Danger));
        assert_eq!(call_effect("ui_updates", &json!({"relaunch": true})), effect("launch"));
    }

    #[test]
    fn every_method_has_an_effect_and_a_group() {
        let unclassified: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| effect(m).is_none()).collect();
        assert!(unclassified.is_empty(), "classify these in `effect` in catalog.rs: {unclassified:?}");
        let unplaced: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| group(m).is_none()).collect();
        assert!(unplaced.is_empty(), "place these in `group` in catalog.rs: {unplaced:?}");
        for m in CORE {
            assert!(METHODS.iter().any(|(name, ..)| name == m), "{m} is not a method");
        }
        for g in Group::ALL {
            assert_eq!(Group::from_name(g.name()), Some(g));
            assert!(METHODS.iter().any(|(m, ..)| group(m) == Some(g)), "{g:?} is empty");
        }
        // A rename changes state, as a clone does: never read-only, never in the core toolset.
        assert_eq!((effect("rename"), effect("clone")), (Some(Effect::Act), Some(Effect::Act)));
        assert!(group("rename") == Some(Group::Lifecycle) && !CORE.contains(&"rename"));
        // A farm's tools, kept out of `core`'s tools/list (#653).
        for m in ["park", "unpark"] {
            assert!(group(m) == Some(Group::Lifecycle) && !CORE.contains(&m) && effect(m) == Some(Effect::Set), "{m}");
        }
        assert_eq!(effect("a_new_method"), None);
    }

    #[test]
    fn what_destroys_runs_code_or_overwrites_is_destructive() {
        for m in [
            "delete",
            "erase",
            "kill",
            "clear_container",
            "reset_keychain",
            "shutdown",
            "uninstall",
            "terminate",
            "rm",
            "write",
            "defaults_write",
            "prefs_write",
            "prefs_delete",
            "prefs_batch",
            "db_exec",
            "exec",
            "launch",
            "push",
            "network_shape",
            "network_inspect",
            "console",
            "audio_capture_start",
            "export",
            "stream_start",
            "stream_stop",
            "locale",
        ] {
            let e = effect(m).expect(m);
            assert!(e.destructive() && !e.read_only(), "{m}");
        }
        for m in ["devices", "screenshot", "logs", "processes", "prefs_read", "mem_leaks", "db_list", "db_tables", "db_query"] {
            assert!(effect(m).is_some_and(Effect::read_only), "{m}");
        }
        assert!(!effect("tap").expect("tap").idempotent() && effect("appearance").expect("appearance").idempotent());
        assert!(open_world("open_url") && open_world("stream_start") && !open_world("tap") && !open_world("stream_status"));
        assert!(open_world("tooling_check") && !open_world("tooling_inventory"));
        assert!(open_world("tooling_stage") && open_world("tooling_apply") && !open_world("tooling_rollback"));
    }
}
