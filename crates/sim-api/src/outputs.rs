//! What each method returns, as a JSON Schema, for front ends that describe a method's result (the
//! MCP server's output schemas).
//!
//! [`OUTPUTS`] writes each result in a short type grammar, the way [`METHODS`](crate::METHODS)
//! writes parameters:
//!
//! ```text
//! null | string | number | boolean | object | any     a JSON type (object: any object; any: anything)
//! "a"|"b"                                              one of these strings
//! [T]                                                  an array of T
//! {name: T, other?: T, "1s": T}                        an object; `?` keys may be missing
//! {*: T}                                               an object of T, keys unknown
//! {...@name, more: T}                                  the fields of a shared part, and more
//! @name                                                a shared type from DEFS
//! A | B                                                either
//! ```
//!
//! The objects are open (a result may grow a key before its schema does), and a key is required
//! only where every platform always sets it. A method's result that differs by platform is the
//! union of them (`rotate`: `{orientation}` on iOS, `{rotation, note?}` on Android).

use serde_json::{Map, Value, json};

use crate::METHODS;

/// Shared types, by name.
const DEFS: &[(&str, &str)] = &[
    (
        "storage_item",
        r#"{platform: "android"|"ios"|null, kind: "device"|"image"|"runtime"|"snapshot"|"recording"|"cache"|null, source: string, id: string,
            name: string, path?: string, bytes?: number, last_used_unix?: number, last_used_from?: "inventory"|"mtime", in_use: boolean|null,
            in_use_by?: [string], depends_on?: string, depends_on_installed?: boolean, used_by?: [string], linked?: [string], kept: boolean,
            created_by?: string, broken?: string, home?: string, reclaimable?: boolean, protected?: string,
            action?: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup"}"#,
    ),
    (
        "apple_inventory",
        r#"{platform: "ios", developer_dir?: object, xcode_select?: string|null,
            helpers?: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
            device_sets: [{path: string, sources: [string], exists: boolean, devices?: number, booted?: number, error?: string}],
            items: [{kind: "xcode"|"sim_runtime"|"sim_device"|"ios_golden", id: string, path: string|null, revision?: string|null, bytes?: number,
                last_used_unix?: number, referenced_by: [object], in_use: boolean|null, in_use_by: [string], managed: boolean, note?: string}],
            mismatches: [@sdk_match], totals: {*: {count: number, bytes?: number}}, bytes?: number, errors?: [string]}"#,
    ),
    (
        "apple_check",
        r#"{platform: "ios", updates: number, mismatches: number, matches: [@sdk_match],
            items: [{kind: "xcode"|"sim_runtime", id: string, installed: string|null, status: "up_to_date"|"update"|"ahead"|"unknown",
                newest?: object, channel?: string, reason?: string, fix?: string}], note?: string, errors?: [string]}"#,
    ),
    (
        "sdk_match",
        r#"{xcode: string, sdk?: string, platform?: string|null, sdk_build?: string, runtime?: string|null,
            status: "match"|"substitute"|"missing"|"unknown", installed?: [object], reason?: string, fix?: string}"#,
    ),
    // fault and fault_state (#165): each value as the device reports it, null where it can't say.
    (
        "fault_state_fields",
        r#"active: [string], doze: boolean|null, idle_state: string|null, battery_saver: boolean|null, data_saver: boolean|null,
            thermal_override: boolean|null, thermal_status: string|null, always_finish_activities: boolean|null,
            storage: {total_bytes: number, free_bytes: number}|null, ballast_bytes: number|null,
            packages: [{package: string, bucket: string|null, bucket_before: string|null, bucket_set: boolean, inactive: boolean|null}]"#,
    ),
    ("device", "{...@device_fields}"),
    (
        "device_fields",
        r#"udid: string, name: string, state: string, runtime_id: string, device_type_id: string, available: boolean,
            platform: "ios"|"android", form_factor: string|null, sub_platform: string|null,
            runner: "stock"|"simee"|null"#,
    ),
    (
        "admission",
        r#"{verdict: "admit"|"hold"|"backoff", reasons: [string], predicted: {subject: string, devices: number, admissible: number,
            costs: [object], boot_cpu_pct: number, idle_cpu_pct: number, boot_memory_bytes: number, idle_memory_bytes: number,
            memory_used_pct: object|null, memory_available_bytes: object|null, load: object|null}, host_basis?: string}"#,
    ),
    (
        "scene_fields",
        r#"revision: number, camera: {yaw: number, pitch: number, zoom: number, pan_x: number, pan_y: number, one_to_one: number},
            devices: {*: {flip: boolean, spin: number, hinge?: number}}, duration_ms: number|null, views: [string]"#,
    ),
    ("scene", "{...@scene_fields}"),
    (
        "scene_point",
        r#"{device: string, at: [number], on_screen: boolean, scene_revision: number, uv?: [number], x?: number, y?: number,
            screen?: {width: number, height: number, display: "main"|"inner"|"outer"}}"#,
    ),
    ("pacing", "{waited_s: number, timed_out: boolean, canceled: boolean, steps: [object]}"),
    ("rate", r#"{"1s": number|null, "1m": number|null}"#),
    (
        "usage",
        "{kind?: \"simulator\"|\"emu\"|\"emulator\", id: string, pid?: number, pids: number, cpu_pct: @rate, resident_bytes: number|null,
            footprint_bytes: number|null, guest_ram_resident_bytes?: number|null, disk_read_bytes_per_s: @rate, disk_write_bytes_per_s: @rate, energy_w: @rate|null,
            name?: string, platform?: string, form_factor?: string|null, sub_platform?: string|null, links?: [string]}",
    ),
    (
        "profile",
        r#"{platform: string, form_factor: string, sub_platform: string|null, width: number, height: number,
            density: {unit: "dpi"|"scale", value: number}, shape: string,
            fold: {angle: number, folded_width: number, folded_height: number}|null, inputs: [string]}"#,
    ),
    ("store", "{id: string, kind: string, name: string, bundle_id: string, platform: string}"),
    (
        "camera_link",
        r#"{device: string, platform: string, facing: "back"|"front", source: string, name?: string, live?: string|null,
            state: "linked"|"saved"|"relinked"|"unsaved"|"off"|"source missing"|"permission missing", fix?: string}"#,
    ),
    (
        "link",
        r#"{id: string, kind: "watch-phone"|"car-phone"|"headset-phone"|"network", mechanism: string,
            state: "pending"|"active"|"broken", reason: string, since: string|null, active: boolean|null,
            members: [{device: string, name: string|null, platform: "ios"|"android", role: string, running: boolean}],
            forwards?: [{device: string, port: number, host_port: number|null}]}"#,
    ),
    (
        "link_hint",
        r#"{kind: string, role: string, mechanism?: string,
            peers: [{platform: string, name: string, role: string, form_factor?: string, runtime?: string}]}"#,
    ),
    (
        "perf_record",
        r#"{id: string, kind: string, device: string, platform: "ios"|"android", app?: string|null, t0: number, t1: number,
            tool: string, tool_version?: string|null, format: string, bytes: number, path: string, open_with?: string|null,
            summary?: any, dir?: string, artifact?: string}"#,
    ),
    (
        "mem_artifact_fields",
        r#"id: string, device: string, platform: "ios"|"android", app: string|null, kind: "hprof"|"memgraph"|"mem_report",
            tool: string, format: string, time: number, bytes: number, file: string, path: string, summary?: any,
            evicted?: [string]"#,
    ),
    ("mem_artifact", "{...@mem_artifact_fields}"),
    ("perf_retention", "{raw_h: number, mid_d: number, long_d: number, records_gb: number}"),
    ("prefs_change", r#"store: string, visible: "now"|"after_relaunch", app: "untouched"|"stopped"|"relaunched", note?: string"#),
    ("frame", "{address: string, symbol: string, image?: string, source?: string}"),
    // One method of a `method_trace` window (#723).
    (
        "trace_node",
        "{name: string, signature: string, file: string|null, calls: number, total_ms: number, self_ms: number, cpu_ms: number,
            threads: [string]}",
    ),
    // A request or response body HTTPS inspection kept (#182): `data` is UTF-8 text or base64.
    ("body", r#"{content_type?: string, size: number, truncated: boolean, encoding: "utf8"|"base64", data: string, decoded?: string}"#),
    (
        "record",
        "{id: string, kind: string, device: string, platform: string, app: string|null, t0: number, t1: number, tool: string,
            tool_version: string|null, format: string, bytes: number, path: string, file: string, open_with: string|null,
            summary: object}",
    ),
    (
        "mem",
        "pid: number, process?: string, package?: string|null, identifier?: string, path?: string, physical_footprint_bytes?: number|null,
            physical_footprint_peak_bytes?: number|null, warnings?: [string], raw?: string",
    ),
    (
        "shape",
        "{offline: boolean, latency_ms: number, down_kbps: number, up_kbps: number, loss_pct: number, port_base: number,
            port_count: number, rules: [{pattern: string, offline: boolean|null, latency_ms: number|null, down_kbps: number|null,
            up_kbps: number|null, loss_pct: number|null}]}",
    ),
    (
        "stream",
        r#"stream_id: string, device: string, name: string, platform: string, whip_url: string, whip_resource: string|null,
            state: "starting"|"running"|"ended", reason?: string, input: boolean, input_note?: string, lease_ttl_s: number, lease_expires_in_s: number,
            stages: [{stage: string, ms: number}], stats: {encoded: number, sent: number, heartbeats: number, keyframes: number,
            bytes: number, fps: number|null, bitrate_bps: number|null, bitrate_estimate_bps: number|null, pli: number, fir: number,
            input_events: number, input_errors: number, last_input_error?: string}"#,
    ),
    (
        "take",
        r#"id: string, device: string, name: string, dir?: string, elsewhere?: boolean, state: "recording"|"finalizing"|"complete"|"partial", t_ns: number, keep: boolean,
            shared_encoder: boolean, video: object|null, span: {t0_ns: number, t1_ns: number}, markers: number, lease_s?: number|null,
            lease_expires_in_s?: number, warnings: [string], error?: string"#,
    ),
    (
        "recording_summary",
        r#"{id: string, device: string, name: string, platform: "ios"|"android"|null, state: string, origin: object, keep: boolean, label: string|null,
            started_unix_ms: number, span: {t0_ns: number, t1_ns: number}, video: object|null, markers: number, warnings: [string]}"#,
    ),
    (
        "finding",
        r#"{x: number, y: number, width: number, height: number, kind: "text"|"large_text"|"component", foreground: string,
            background: string, ratio: number, required: number}"#,
    ),
    (
        "load",
        "cpu_s?: number, background_cpu_s?: number, procs?: number, cpu_pct?: number|null, background_cpu_pct?: number|null,
            foreground_cpu_pct?: number|null",
    ),
    ("reading", "{property: string, id: string, area_id: number, status: string, value: any}"),
    ("parked", "{...@parked_fields}"),
    // An iOS golden as `golden_ensure` and `golden_list` return it (#1100).
    (
        "golden",
        "{udid: string, name: string, device_type: string, runtime: string, runtime_build: string, xcode: string|null, created_unix: number,
            set: string|null, valid: boolean, stale_reason: string|null}",
    ),
    (
        "parked_fields",
        "device: string, stopped: number, procs: number, passes: number, gone: number, stop_ms: number, errors?: [string], note?: string",
    ),
];

/// (method, what a successful call returns). `null` is a call with nothing to report.
pub const OUTPUTS: &[(&str, &str)] = &[
    ("help", "[{method: string, params: string, doc: string, platforms: [string]}]"),
    ("identity", "{build: string, exe: string|null, env: string}"),
    (
        "host",
        r#"{snapshot: object, averages: [object], load_trend: string, thermal_state: string|null, thresholds: object,
            verdict: {verdict: "admit"|"hold"|"backoff", reason: string, reasons: [string], load_limit: number|null}, reasons: [string], history_note?: string}"#,
    ),
    (
        "devices_usage",
        "{available: boolean, reason?: string, samples: number, window_s: @rate, devices: [@usage], simee: @usage, host: object}",
    ),
    (
        "form_factors",
        "[{form_factor: string, platform: string, supported: boolean, sub_platform?: string|null, label?: string,
            inputs?: [{input: string, label: string}], profile?: @profile, reason?: string}]",
    ),
    (
        "devices",
        "[{...@device_fields, links?: [object], displays?: [{name: string, kind: string, width: number|null, height: number|null, scale: number|null, on: boolean}], parked?: boolean, parked_since?: string|null,
            golden?: {runtime: string, runtime_build: string, xcode: string|null, created_unix: number}}]",
    ),
    ("runtimes", "[{identifier: string, name: string, version: string, build: string, available: boolean, platform: string}]"),
    (
        "tooling_inventory",
        r#"@apple_inventory | {platform: "android", sdk_root: string|null, renderer_lib64: string|null, avd_homes: [{path: string, sources: [string], exists: boolean}],
            running: [{serial: string, avd: string, pid: number, emulator: "simee"|"stock"}],
            items: [{kind: "system_image"|"renderer"|"ffmpeg"|"sdk_emulator"|"platform_tools"|"downloads"|"avd"|"orphan_avd_dir"|"golden",
                id: string, path: string, revision?: string, bytes?: number, last_used_unix?: number, referenced_by: [object],
                in_use: boolean|null, in_use_by: [string], installed_by?: "simee"|"sdkmanager", managed: boolean, note?: string,
                home?: string, image?: string|null, found?: boolean, usable?: boolean, origin?: "env"|"path", encoders?: {"libvpx-vp9": boolean, audio: string|null}, loaded?: boolean, image_installed?: boolean|null, empty?: boolean,
                entries?: number, partial?: [string], staged?: [string]}],
            totals: {*: {count: number, bytes?: number}}, bytes?: number, note?: string, apple?: object}"#,
    ),
    (
        "tooling_stage",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "tooling_apply",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "tooling_rollback",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "storage",
        r#"{items: [@storage_item], totals: {*: {count: number, bytes: number, reclaimable_bytes: number}}, bytes: number, reclaimable_bytes: number,
            suggestions: [{title: string, rule: object, count: number, bytes: number}], note: string, notes: [string], now_unix: number}"#,
    ),
    (
        "reclaim",
        r#"{dry_run: boolean, rule: object, plan_token: string, selected: [@storage_item],
            kept: [{id: string, name: string, kind: string|null, platform: string|null, bytes: number|null, why: string}],
            count: number, reclaimable_bytes: number, note: string, notes: [string], unknown?: [string], next?: string,
            status?: "replanned", executed?: boolean, needs_confirmation?: boolean, done?: number, freed_bytes?: number,
            results?: [{id: string, kind: string|null, platform: string|null, action: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup",
                status: string, reason?: string, freed_bytes?: number}]}"#,
    ),
    ("storage_mark", r#"{changed: boolean, marks: {*: {kept?: boolean, created_by?: string}}, path: string}"#),
    (
        "tooling_cleanup",
        r#"{platform: "android", method: string, dry_run: boolean, executed?: boolean, status?: "replanned", plan_token: string,
            candidates: [{step: "compact"|"delete", kind: "system_image"|"renderer"|"golden"|"orphan_avd_dir"|"avd"|"staged"|"previous"|"partial_download",
                id: string, path: string, bytes?: number, reason: string, device: boolean, policy_id: string, last_used_unix?: number, home?: string}],
            kept: [{kind: string, id: string, path: string, why: string}], avd_homes: [object],
            reclaimable_bytes: number, compactable_bytes: number, device_bytes: number,
            next?: string, done?: number, already_done?: number, new_since_plan?: [string], freed_bytes?: number, needs_confirmation?: boolean,
            results?: [{id: string, kind: string, step: string, path: string, status: string, reason?: string, freed_bytes?: number}],
            note?: string, policy_note?: string}"#,
    ),
    (
        "tooling_check",
        r#"@apple_check | {platform: "android", checked_at: number, host?: string, channel?: string, offline?: boolean, stale: boolean, stale_reason?: string,
            updates: number, manifests?: [{url: string, age_secs: number|null}], errors?: [string],
            items: [{kind: "system_image"|"platform_tools"|"renderer", id: string, installed: string|null, installed_by?: "simee"|"sdkmanager",
                status: "up_to_date"|"update"|"ahead"|"unknown", channel: string, channel_from: "install"|"setting", pinned: boolean,
                newest?: {revision: string, channel: string, archive_bytes: number}, license?: string, reason?: string, note?: string}],
            note?: string, apple?: object}"#,
    ),
    (
        "tooling_policy",
        r#"{policy: {download: "ask"|"auto"|"never", apply: "ask"|"auto"|"never", delete: "ask"|"auto"|"never", window: string|null},
            effective: {download: string, apply: string, delete: string},
            lock: {path: string, exists: boolean, packages: number|null, error?: string,
                drift?: [{id: string, locked: string, installed: string|null, kind: "missing"|"different"|"unknown"}]},
            pins: [string], state_file: string, state_error?: string, window_error?: string, note?: string, notes?: [string]}"#,
    ),
    ("tooling_pin", "{pins: [string], item?: string, pinned?: boolean, changed?: boolean}"),
    (
        "tooling_setup_plan",
        r#"{platform: "ios", detected: {helpers: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
                xcodes: [object], xcode_select: string|null, homebrew_ask: boolean},
            target: {app: string, installed: boolean, why: string}|null,
            steps: [{id: string, what: string, command: string, sudo: boolean, installs: [string], accepts: string|null}],
            licenses: [{name: string, covers: string, license_id: string|null, step: string}],
            plan_token: string, notes: [string], blocked?: string, next: string}"#,
    ),
    (
        "tooling_xcode",
        r#"{pin: {dir: string, exists: boolean, simulator_kit: boolean, version: string|null}|null,
            in_use: {dir: string, source: string, reason: string}|{error: string}, state_file: string,
            installed: [{dir: string, version: string|null, simulator_kit: boolean}], changed?: boolean, note?: string}"#,
    ),
    (
        "tooling_setup",
        r#"{platform: "ios", executed: boolean, plan_token: string, status?: "replanned", note?: string,
            results?: [{command: string, status: "done"|"already_done"|"needs_terminal"|"needs_sign_in"|"failed"|"cancelled"|"not_run",
                id?: string, reason?: string, exit?: string, output_tail?: string}],
            done?: number, complete?: boolean, stopped?: string, log?: string,
            licenses_accepted?: [{name: string, license_id: string|null, xcode: string, version: string|null, build: string|null, accepted_at: number}],
            detected?: object, target?: object|null, steps?: [object], licenses?: [object], notes?: [string], blocked?: string, next?: string}"#,
    ),
    (
        "device_types",
        "[{identifier: string, name: string, model: string, product_family: string, screen_width: number, screen_height: number,
            screen_scale: number, platform: string, form_factor: string|null}]",
    ),
    ("create", "{...@device_fields, admission?: @admission}"),
    ("delete", "null"),
    (
        "boot",
        "{device?: string, boot_s?: number, was_booted?: boolean, profile?: object, settled?: boolean, settle_s?: number,
            settle_error?: string, waited_s?: number, ...@load, admission?: @admission, pacing?: @pacing}",
    ),
    (
        "boot_many",
        "{concurrency: number, all_s: number, failed: number, unsettled: number, canceled?: boolean,
            devices: [{device: string, error?: string, boot_s?: number, started_s?: number, done_s?: number, console_port?: number,
            serial?: string, settled?: boolean, settle_s?: number, settle_error?: string, parked?: @parked, park_error?: string}],
            parked?: number, cloned?: [{device: string, name: string, clone_s: number}], admission?: @admission, pacing?: @pacing}",
    ),
    (
        "golden_ensure",
        "{golden: @golden, built: boolean, build_s?: number, boot?: object, replaced?: {udid: string, runtime_build: string, why: string}}",
    ),
    ("golden_list", "[@golden]"),
    ("park", "{...@parked_fields, settle_check_s?: number}"),
    (
        "unpark",
        "{device: string, parked: boolean, continued: number, recovered: number, gone: number, skipped: number, cont_ms: number,
            parked_s: number|null, ready_ms: number|null, ready?: boolean, answer_ms?: number, ready_error?: string, stale_record?: boolean,
            errors?: [string]}",
    ),
    ("admission_check", "@admission"),
    (
        "farm_status",
        r#"{ceiling: number|null, running: number, devices: [object], queue: [{position: number, pid: number, method: string,
            subject: string, devices: [string], state: "waiting"|"booting", waited_s: number, booting_s?: number}],
            headroom: [{platform: string, form_factor: string, admissible: number, verdict: "admit"|"hold"|"backoff",
            reasons: [string]}], dir: string|null, recordings: {dir: string, recordings: number, bytes: number,
            kept_bytes: number, quota: number, backlog: {recordings: number, bytes: number, ceiling: number}}|null}"#,
    ),
    ("farm_ceiling", "{ceiling: number|null}"),
    ("scene_get", "@scene"),
    ("scene_set", "{...@scene_fields, fold?: object, fold_error?: string}"),
    (
        "scene_describe",
        r#"{device: string, platform: "ios"|"android", scene_revision: number,
            body: {id: string, name: string, source: "published"|"generic", note: string, size_mm: [number], foldable: boolean,
                hinge_range: [number]|null},
            finish: {choice: string, frame: string, frame_color: string, back: string, back_color: string, note?: string},
            environment: object|null,
            camera: {yaw: number, pitch: number, zoom: number, pan_x: number, pan_y: number, one_to_one: number},
            turn: {flip: boolean, spin: number},
            placement: {display: "main"|"inner"|"outer", face: "front"|"back", quarters: number, hinge: number},
            screens: [{display: "main"|"inner"|"outer", face: "front"|"back", px: [number], ppi: number, size_mm: [number],
                rect_mm: [number], center_mm: [number], diagonal_in: number, live: boolean}],
            slot: {width: number, height: number},
            projection: {fovy_deg: number, eye_mm: [number], target_mm: [number], from_behind: boolean, view_proj: [number],
                flat_screen: [number], screen_corners: [[number]]|null}}"#,
    ),
    (
        "scene_render",
        "{width: number, height: number, png?: string, path?: string, device: string, body: string, frame: boolean, frame_error?: string, scene_revision: number}",
    ),
    (
        "scene_play",
        r#"{state?: "planned"|"finished"|"stopped", name?: string, steps?: number, calls?: number, played?: number, total_ms?: number,
            devices?: [string], timeline?: [{at_ms: number, step: number, set: object}], running?: boolean, done?: number,
            stopping?: boolean, stopped?: boolean}"#,
    ),
    ("scene_locate", "@scene_point"),
    ("scene_tap", "@scene_point"),
    ("settle", "{settle_s: number, ...@load}"),
    ("profile", "{name: string, failed: [string], disabled?: number, already?: number, not_loaded?: [string], enabled?: number}"),
    ("clone", "{...@device_fields, admission?: @admission}"),
    (
        "export",
        "{device: string, to: string, summary: object, identity: object, captures: {disks: boolean, ram: boolean}, resume: string,
            secrets: [object], guest_identity: object, dropped: [string], left_out?: [string], links: [@link_hint]}",
    ),
    (
        "import",
        "{device: @device, system_image?: string, mismatch?: string|null, runtime?: {identifier: string, name: string,
            version: string, build: string}, dropped: [string], extracted: object, exported_as: string, guest_identity?: object,
            note?: string, notes?: [string], resume?: string, relink_hints: [@link_hint]}",
    ),
    (
        "app_export",
        "{device: string, bundle_id: string, to: string, version?: string|null, build?: string|null, access: string,
            parts: [{kind: string, path: string, layout: string, name?: string, files: number, bytes: number}], summary: object,
            identity: object, secrets: [object], dropped: [string], left_out?: [string]}",
    ),
    (
        "app_import",
        "{device: string, bundle_id: string, from: string, applied: [string], skipped: [string], installed: boolean, uid?: number,
            exported_from: string, version?: string|null, build?: string|null}",
    ),
    ("rename", "{device: string, name: string, previous: string, note?: string}"),
    ("shutdown", "null"),
    ("erase", "null"),
    ("link", "{link: @link}"),
    ("unlink", "{unlinked: [string], teardown: [{id: string, watch?: string, shut_down?: boolean, error?: string}]}"),
    ("links", "[@link]"),
    ("link_status", "{link: @link, checks: [{name: string, ok: boolean, detail: string}]}"),
    (
        "perf_series",
        r#"{device: string, from: number, to: number, series: [{metric: string, unit: string|null, tier: "raw"|"mid"|"long",
            step_ms: number, raw: boolean, points: [{t: number, min: number, max: number, mean: number, p95: number,
            count: number}]}], records: [@perf_record]}"#,
    ),
    (
        "perf_metrics",
        r#"{root: string, devices: [{device: string, records: number, metrics: [{metric: string, unit: string|null,
            tiers: [{tier: "raw"|"mid"|"long", from: number, to: number, points: number}]}]}], retention: @perf_retention}"#,
    ),
    ("perf_records", "{records: [@perf_record]}"),
    ("perf_record", "@perf_record"),
    ("perf_record_open", "{id: string, artifact: string, open_with: string|null, commands: [[string]], note: string|null}"),
    ("perf_record_delete", "{deleted: string, bytes: number}"),
    // #686: the memory tools' kept dumps and reports.
    ("mem_artifacts", "{artifacts: [@mem_artifact], total_bytes: number, budget_bytes: number}"),
    ("mem_artifact", "{...@mem_artifact_fields, size?: number, truncated?: boolean, text?: string, base64?: string, note?: string}"),
    ("mem_artifact_delete", "{deleted: string, bytes: number}"),
    (
        "perf_retention",
        "{root: string, retention: @perf_retention, changed: boolean, pruned?: {segments: number, segment_bytes: number, records: number, record_bytes: number}}",
    ),
    // #670: a check's report, a saved baseline, and the list of them.
    (
        "perf_check",
        r#"{verdict: "pass"|"fail"|"not_evaluated", passed: boolean, fail_on: "error"|"warning"|"never",
            counts: {pass: number, warn: number, fail: number, not_evaluated: number},
            results: [{rule: string, metric: string, stat: string, op: "<="|"<"|">="|">", severity: "warning"|"error",
                unit: string|null, value: number|null, limit: number|null, baseline: number|null, delta: number|null,
                delta_pct: number|null, noise: number|null, score: number|null, samples: number, exact: boolean,
                verdict: "pass"|"warn"|"fail"|"not_evaluated", reason: string|null}],
            device: string, app: string|null, platform: "ios"|"android", form_factor: string|null, from: number, to: number,
            baseline: object|null, host_load: number|null, host_load_source: "window"|"now", max_host_load: number,
            host_loaded: boolean, notes: [string], record: object|null,
            record_error?: string}"#,
    ),
    (
        "perf_baseline",
        r#"{name: string, device: string, app?: string, from: number, to: number, created: number, updated: number,
            expires: number, expired: boolean, runs: number, weight: number, host_load: number|null,
            metrics: {*: {unit?: string, samples: number, exact?: boolean, stats: {*: number}, spread: {*: number}}}, merged?: boolean,
            replaced?: boolean, notes?: [string]}"#,
    ),
    (
        "perf_baselines",
        r#"{baselines: [{name: string, device: string, app: string|null, from: number, to: number, created: number, updated: number,
            expires: number, expired: boolean, runs: number, metrics: [string]}]} | {name: string, device: string, metrics: object}"#,
    ),
    ("screen", "{width: number, height: number}"),
    (
        "safe_area",
        r#"{platform: string, source: "os"|"measured"|"model", width: number, height: number, rotation: number, scale: number|null,
            insets: {top: number, left: number, bottom: number, right: number}, insets_pt?: object,
            cutouts: [{left: number, top: number, width: number, height: number}], cutouts_pt?: [object],
            cutout_path?: {spec: string, bounds: object|null}, measured_on?: [string], note?: string}"#,
    ),
    (
        "screenshot",
        "{width: number, height: number, png?: string, jpeg?: string, path?: string, format?: string, image_width?: number, image_height?: number}",
    ),
    (
        "thumbnail",
        "{device: string, platform: string, refreshed: boolean, captured_ms: number|null, label: string, age_ms?: number, width?: number, \
         height?: number, png?: string, path?: string, refresh_error?: string}",
    ),
    ("wait_idle", "{waited_ms: number, frames: number, width?: number, height?: number, png?: string, path?: string}"),
    (
        "frames",
        "{device: string, platform: string, source: string, fps: number, frames: number, window_s: number, interval_p50_ms: number|null, \
            interval_p95_ms: number|null, interval_p99_ms: number|null, long: number, jank: string, idle_s: number, idle: boolean, \
            vsync_hz: number, total: number, since_s: number}",
    ),
    (
        "frame_stats",
        "{device: string, platform: string, source: string, reset: boolean, age_ms: number, package: string, total_frames: number, janky_frames: number, \
            janky_pct: number|null, p50_ms: number|null, p90_ms: number|null, p95_ms: number|null, p99_ms: number|null, missed_vsync: number, \
            high_input_latency: number, slow_ui_thread: number, slow_bitmap_uploads: number, slow_draw_commands: number, \
            deadline_missed: number}",
    ),
    (
        "stream_start",
        "{stream_id: string, whip_resource: string, lease_ttl_s: number, device: string, input?: boolean, input_note?: string}",
    ),
    ("stream_status", "{...@stream}"),
    ("stream_stop", "{...@stream, deleted: boolean, delete_error?: string}"),
    ("streams", "[{...@stream}]"),
    (
        "record_start",
        "{id: string, lease_token: string, state: string, shared_encoder: boolean, device: string, lease_s: number|null, fps: number, max_size: number|null, dir: string, reason?: string, screen_note?: string}",
    ),
    ("record_stop", "object"),
    ("record_status", "{...@take} | {ring: string|object, takes: [{...@take}]}"),
    ("record_mark", "{t_ns: number|null, marked?: [{id: string, t_ns: number}], ring_t_ns?: number}"),
    (
        "record_ring",
        "{armed: boolean, device: string, seconds?: number, bytes?: number, logs?: boolean, fill?: number, held_ns?: number, segments?: number, evicted?: number, saves?: number, markers?: number, owner?: number, video?: object, note?: string, error?: string}",
    ),
    (
        "record_save",
        "{id: string, device: string, dir: string, origin: object, keep: boolean, span: {t0_ns: number, t1_ns: number}, segments: number, bytes: number, tfdt_base_ns: number, markers: number}",
    ),
    ("recordings", "{recordings: [@recording_summary], next_cursor: string|null}"),
    ("recording", "object"),
    (
        "recording_events",
        "{id: string, track: \"events\"|\"logs\"|\"network\"|\"perf\", source?: string, rows: [object], next_cursor: string|null, redacted: boolean}",
    ),
    (
        "recording_frame",
        "{width: number, height: number, png?: string, jpeg?: string, path?: string, format?: string, image_width?: number, image_height?: number, t_ns: number, requested_t_ns: number, source: \"segments\"|\"webm\"}",
    ),
    (
        "recording_attach",
        "{id: string, attached: {name: string, path: string, kind: string, t0_ns: number, t1_ns: number, record_id?: string}, attachments: [object]}",
    ),
    (
        "recording_export",
        "{id: string, format: \"har\"|\"perfetto\", path: string, bytes: number, redacted: boolean, warnings: [string], entries?: number, clipped?: number, skipped?: number, rows?: {events: number, logs: number, flows: number, samples: number}}",
    ),
    ("recording_delete", "{deleted: string}"),
    (
        "contrast_check",
        r#"{failing: number, scale: number, scale_source: "param"|"device"|"assumed", width?: number, height?: number, png?: string,
            path?: string, checked?: number, findings?: [@finding], appearances?: {*: object}, restored?: "light"|"dark"}"#,
    ),
    (
        "a11y_tree",
        "{source: \"ax\"|\"uiautomator\", read_ms: number, nodes: number, total: number, truncated: number, scale?: number, tree?: object, elements?: [object]}",
    ),
    (
        "a11y_element",
        "{source: \"ax\"|\"uiautomator\", read_ms: number, x: number, y: number, element: object|null, ancestors: [object], center?: {x: number, y: number}}",
    ),
    ("tap", "null"),
    ("swipe", "null"),
    ("scroll", "{strokes: number}"),
    ("pinch", "{distance_start: number, distance_end: number, scale: number, rotation_degrees: number}"),
    ("multi_touch", "{fingers: number, finger_spacing: number, warning?: string}"),
    ("drag_path", "null"),
    ("drag_and_drop", "{hold_ms: number, duration_ms: number, release_hold_ms: number, distance: number}"),
    ("touch", "null"),
    ("button", "null"),
    ("type", "null"),
    ("key", "null"),
    (
        "repair_input",
        r#"{before: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown", note?: string},
            after: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown", note?: string}, elapsed_ms: number}"#,
    ),
    ("open_url", "null"),
    ("install", "null"),
    ("uninstall", "null"),
    ("launch", "{pid: number|null, activity?: string}"),
    ("terminate", "null"),
    (
        "startup_time",
        "{kind: string, method: string, runs: number, median_ms: number, p90_ms: number, min_ms: number, max_ms: number, samples_ms: [number], discarded?: [string], activity?: string, os_transition_median_ms?: number}",
    ),
    ("apps", "[string]"),
    ("appearance", "null"),
    ("location", "null"),
    (
        "location_route",
        r#"{device: string, platform: "android"|"ios", state: "playing"|"paused"|"finished"|"stopped"|"failed"|"idle", loop?: boolean,
            elapsed_s?: number, duration_s?: number, progress?: number, lap?: number, points?: number, leg?: number,
            distance_m?: number, total_distance_m?: number, updates?: number, interval_ms?: number,
            fix?: {latitude: number, longitude: number, altitude: number|null, speed_mps: number, bearing_deg: number}, error?: string}"#,
    ),
    (
        "privacy",
        "null | {bundle_id: string, service: string, granted: boolean, target_sdk: number|null, permissions: {*: boolean|null}, \
         app_ops: {*: string|null}, commands: [string]}",
    ),
    ("push", "null"),
    ("status_bar", "null"),
    ("clear_status_bar", "null"),
    ("content_size", "null | {size: string|null, font_scale: number|null, commands: [string]}"),
    (
        "display_density",
        "{dpi: number|null, physical_dpi: number|null, override_dpi: number|null, resolution: string|null, \
         physical_resolution: string|null, override_resolution: string|null, commands: [string]}",
    ),
    ("clipboard_get", "{text: string}"),
    ("clipboard_set", "null"),
    (
        "locale",
        "{setting: string, value: [string]|string|boolean|null, bundle_id?: string, commands: [string], restarted: boolean, \
         restart_ms?: number, note: string}",
    ),
    (
        "add_media",
        "{added: [{path: string, kind: string, format: string, name?: string, device_path?: string, scan?: string|null, \
         uri?: string|null, indexed?: boolean}], album?: string, commands?: [string], note?: string}",
    ),
    ("increase_contrast", "null"),
    (
        "accessibility",
        "{fields: {*: {supported: boolean|string, needs_relaunch: boolean, rendered_in_captures: boolean|null, note: string|null, \
         value?: string|boolean|number|null}}, commands: [string]}",
    ),
    (
        "accessibility_reset",
        "{fields: {*: {supported: boolean|string, needs_relaunch: boolean, rendered_in_captures: boolean|null, note: string|null, \
         value?: string|boolean|number|null}}, commands: [string]}",
    ),
    ("dynamic_island", "null"),
    ("backlight", "null"),
    ("keyboard_language", "null"),
    ("hardware_keyboard", "null"),
    (
        "keyboard_layout",
        "{layout: string|null, hw: string|null, input_source: string|null, keyboards: [string], previous: [string], commands: [string], \
         switched_to: string|null, known: [string], restore_to?: {*: [string]|null}}",
    ),
    ("ca_debug", "null"),
    ("ca_debug_state", "[{id: number, option: string, label: string, on: any}]"),
    ("reset_keychain", "null"),
    ("memory_warning", "null"),
    ("notify", "null"),
    ("biometric", "null"),
    ("exec", "{pid: number|null, stdout: string, stderr: string, exit_code?: number|null, truncated?: boolean}"),
    ("logs", "[string] | {stream_stopped: boolean, lines: [string]}"),
    (
        "processes",
        "[{pid: number, ppid: number, cpu: number, rss_kb: number, elapsed: string, name: string, path: string, package?: string|null}]",
    ),
    ("kill", "null"),
    (
        "connections",
        "[{pid: number|null, process: string, protocol: string, local: string, remote: string, state: string, uid?: number, bytes_in?: number, bytes_out?: number, opened?: number, host?: string} | {kind: string, id: number, name: string, type: string, rcode: string|null, addresses: [string], cnames: [string], asked: number|null, answered: number|null}]",
    ),
    ("traffic", "[{pid: number|null, process: string, bytes_in: number, bytes_out: number, uid?: number}]"),
    (
        "mem_leaks",
        "{...@mem, leak_count: number, stacks: boolean, leaks: [object], nodes?: number|null, malloced_bytes?: number|null,
            leaked_bytes?: number|null, note?: string, listed_count?: number, truncated?: boolean, abi?: string}",
    ),
    (
        "mem_heap",
        "{...@mem, classes: [object], zones?: number|null, nodes?: number|null, bytes?: number|null, class_count?: number,
            heaps?: [{heap: string, nodes: number, bytes: number}], record?: @record, note?: string, retained?: object,
            retained_error?: string}",
    ),
    (
        "mem_vmmap",
        "{...@mem, regions: [object], total: object|null, readonly_libraries?: object, writable_regions?: object,
            malloc_zones?: [object], malloc_total?: object|null, rollup?: object}",
    ),
    (
        "mem_meminfo",
        "{...@mem, total_pss_bytes: number, total: object, categories: [object], dalvik_details?: [object], objects: {*: number}}",
    ),
    (
        "mem_alloc_sites",
        "{...@mem, total_bytes: number, live_bytes: number, record_count: number, site_count: number, truncated: boolean,
            sites: [{count: number, bytes: number, zygote_count: number, sizes: [{size: number, count: number}],
            stack: [{address: string, image?: string, offset?: string}]}], note: string}",
    ),
    (
        "ui_updates",
        "{platform: string, framework: string, source: string, app: string, duration_ms: number, exact: boolean, frames: number|null,
            passes: number|null, updates: number, skips: number|null, update_ms: number|null,
            nodes: [{name: string, file: string|null, line: number|null, updates: number, skips: number|null, total_ms: number|null,
            causes: [string]}], truncated: number, per_frame: [{t_ms: number, updates: number, update_ms: number}]|null,
            record: string|null, limits: [string]}",
    ),
    (
        "method_trace",
        "{platform: string, framework: string, source: string, app: string, pid: number, duration_ms: number, exact: boolean,
            trace_bytes: number, records: number, calls: number, composable_calls: number,
            composables: [@trace_node], composables_truncated: number, methods: [@trace_node], methods_truncated: number,
            threads: [{id: number, name: string, calls: number}], limits: [string]}",
    ),
    (
        "profile_vm",
        "{platform: string, requested_hz: number, rate_hz: number, duration_ms: number, vcpus: number, rounds: number,
            missed_rounds: number, slowed: number, unreadable: number, dropped: number, samples: number,
            overhead: {fraction: number, per_sample_ns: number},
            shares: {kernel: number, user: number, idle: number, kernel_of_busy: number}, kernel_symbols: boolean,
            top: [{function: string, kind: \"kernel\"|\"native\"|\"jit\"|\"unknown\", samples: number, share_of_busy: number}],
            raw: string, folded: string, trace: string, limits: [string]}",
    ),
    (
        "mem_history",
        "{...@mem, events: [{event: string, start: string, end: string, size: number|null, stack: [@frame]}], address: string}",
    ),
    (
        "hang_watch",
        "{watching: boolean, pid: number, bundle_id: string|null, threshold_ms?: number, events?: [{seq: number, kind: string, pid: number, bundle_id: string|null, threshold_ms: number, stalled_ms: number, at_ms: number, stack: string|null, error: string|null}]}",
    ),
    ("containers", "[{bundle_id: string, data: string|null, bundle: string|null, data_bytes: number, bundle_bytes: number}]"),
    ("ls", "[{name: string, dir: boolean, bytes: number}]"),
    ("read", "{bytes: number, base64: string, text: string|null}"),
    ("write", "null"),
    ("rm", "null"),
    ("du", "{bytes: number}"),
    ("clear_container", "null"),
    ("defaults_read", "string"),
    ("defaults_write", "null"),
    ("prefs_stores", "[@store]"),
    ("prefs_read", "[{store: @store, values?: {*: object}, error?: string}]"),
    ("prefs_write", "{...@prefs_change, key: string}"),
    ("prefs_delete", "{...@prefs_change, key: string}"),
    ("prefs_batch", "{...@prefs_change, keys: [string]}"),
    (
        "prefs_watch",
        "{cursor: string, events: [{store: string, key: string, old: object|null, new: object|null, at: string}], ended?: boolean,
            reset?: boolean, missed?: number}",
    ),
    (
        "observe",
        "{wire: number, frame: string, platform: string, device: string, epoch: string, seq: number, captured_ns: number,
            device_uptime_ms: number, source: string, read_ms: number, displays: [object], focus: object|null, windows: [object]}",
    ),
    ("watch", "{cursor: string|null, frames: [object], reset?: boolean, ended?: boolean, error?: string}"),
    ("db_list", "[{path: string, name: string, container: string, bytes: number, wal_bytes: number|null}]"),
    (
        "db_tables",
        "[{name: string|null, type: string|null, sql: string|null, columns: [{name: any, type: any, not_null: boolean, default: any, pk: number}]}]",
    ),
    (
        "db_query",
        "{columns: [string], rows: [[any]], row_count: number, truncated: boolean, token: string|null, other_sets?: number, note?: string} \
         | {unchanged: boolean, token: string}",
    ),
    (
        "db_exec",
        r#"{changes: number|null, columns: [string], rows: [[any]], truncated: boolean, app: "untouched"|"stopped", running: boolean|null,
            through: "sqlite_locking", note: string}"#,
    ),
    ("crash_reports", "[string]"),
    (
        "info",
        "{device: @device, data_path?: string, runtime_root?: string|null, avd_dir?: string|null, system_image?: string|null,
            profile?: @profile|null, running?: object|null, input?: object|null}",
    ),
    (
        "network_shape",
        r#"{profile: @shape, proxy_port: number|null, injected: boolean, inject_mode: "none"|"launchd"|"boot", profile_path?: string,
            commands?: [string]}"#,
    ),
    (
        "network_state",
        "{profile: @shape, proxy_port: number|null, injected: boolean, boot_injected: boolean, network_status?: [string],
            inspecting?: boolean, pinned?: [string], trust_note?: string, inspected_by?: number, stale?: {pid?: number, since_ms?: number,
            ca_sha256?: [string], proxy_port?: number|null, guest_proxy?: string|null, trusted?: boolean, note: string}}",
    ),
    (
        "network_flows",
        r#"[{started: number, started_ms: number, seq: number, proxy_id: number, method: string, host: string, port: number, outcome: string,
            bytes_up: number, bytes_down: number, millis: number, status?: number, scheme?: string, path?: string, url?: string,
            protocol?: string, request_headers?: [[string]], response_headers?: [[string]], request_body_size?: number,
            response_body_size?: number, content_type?: string, ttfb_ms?: number, request_body?: @body, response_body?: @body,
            inspect?: "decrypted"|"plain"|"pinned"|"passthrough", inspect_note?: string, mocked?: string, breakpoint?: string}]"#,
    ),
    (
        "network_har",
        "{path: string, bytes: number, entries: number, tunnels_skipped: number, flows_dropped: number, bodies_dropped: number,
            headers_dropped: number, bodies_truncated: number, bodies: boolean, reveal: boolean, note?: string}",
    ),
    ("network_mock", "{rules: number, file: string|null, inspecting: boolean, note?: string}"),
    ("network_mocks", "{rules: [object], file: string|null, error: string|null, inspecting: boolean}"),
    ("network_breakpoints", "{rules: number, inspecting: boolean, note?: string}"),
    (
        "network_paused",
        r#"{paused: [{id: string, breakpoint: string, stage: "request"|"response", method: string, host: string, path: string,
            request_headers: [[string]], started_ms: number, held_ms: number, timeout_ms: number, remaining_ms: number,
            status?: number, response_headers?: [[string]]}], breakpoints: [object], inspecting: boolean}"#,
    ),
    ("network_release", r#"{released: string, breakpoint: string, stage: "request"|"response", edited: boolean, held_ms: number}"#),
    (
        "network_replay",
        "{flow: number, method: string, url: string, protocol: string, status: number|null, status_text: string|null, outcome: string,
            error: string|null, millis: number, ttfb_ms: number|null, request_body_size: number, response_headers: [[string]],
            response_body_size: number|null, content_type: string|null, response_body: @body|null, trailers_dropped: number}",
    ),
    (
        "network_inspect",
        r#"{inspecting: boolean, proxy_port?: number, guest_proxy?: string, ca?: {subject: string, sha256: string, not_after: number,
            certificate: string}, trust?: string, trust_note?: string, body_limit?: number, was_inspecting?: boolean,
            ca_removed?: boolean, proxy_cleared?: boolean, recovered?: boolean, note?: string}"#,
    ),
    ("network_clear", "null"),
    (
        "port_reverse",
        r#"{running: boolean, reverses: [{device_port: number, host_port: number, recorded: boolean, active: boolean|null}], note?: string}"#,
    ),
    ("fault", r#"{kind: string, commands: [string], state: {...@fault_state_fields}, bucket?: string, ballast_bytes?: number}"#),
    ("fault_state", "{...@fault_state_fields}"),
    (
        "inspect_ca",
        r#"{ca: {label: string, subject: string, issuer: string, sha256: string, not_before: number, not_after: number, expires: string,
            expired: boolean, certificate: string}|null, directory: string, devices: [{platform: string, device: string, inspecting: boolean,
            pid: number, since_ms: number, proxy_port: number|null, ca_sha256: [string], current: boolean}], note?: string}"#,
    ),
    (
        "certs",
        r#"{platform: "android"|"ios", system: number, user: number, certs: [{sha256: string, label: string, subject: string,
            issuer: string, not_before: number, not_after: number, expires: string, expired: boolean, is_ca: boolean,
            store: "system"|"user", removable: boolean, simee: boolean, file?: string, added?: boolean, disabled?: boolean, declared?: boolean}],
            inspection_ca: {present: boolean, trusted: boolean|null, sha256: string|null, subject: string|null, expires: string|null, known_sha256: [string]},
            notes: [string], system_store?: string, overlay?: boolean}"#,
    ),
    (
        "cert_install",
        r#"{installed: boolean, already: boolean, sha256: string, label: string, subject: string, store: "system"|"user",
            file?: string, note?: string}"#,
    ),
    (
        "cert_remove",
        r#"{removed: [{store: "system"|"user", file?: string}], sha256: string, label: string, subject: string, note?: string}"#,
    ),
    ("audio_state", "{settings: object|null, muted: boolean, host_devices: [object]|null}"),
    ("audio_volume", "null"),
    ("audio_route", "null"),
    ("audio_capture_start", "{capture_id: string, started: object}"),
    (
        "audio_capture_stop",
        "{frames?: number, sample_rate?: number, duration_ms?: number, rms?: number, peak?: number, dbfs?: number, path?: string|null,
            error?: string, channels?: number, dropped_frames?: number, format?: string|null, peak_hz?: number|null}",
    ),
    ("audio_mute", "{muted: boolean}"),
    (
        "camera_sources",
        r#"{permission: {status: string, fix: string|null, action: "none"|"ask"|"open-settings"|"reset-and-ask",
            responsible: {name: string, bundle_id: string|null, path: string, is_self: boolean}|null}, sources: [{source: string, name: string, kind: string, virtual: boolean,
            manufacturer?: string|null, model?: string|null, transport?: string|null, formats?: [object], description?: string,
            supported?: boolean}], cameras_error?: string}"#,
    ),
    ("camera_link", r#"{device: string, applied: "live"|"at_boot", links: [@camera_link], name?: string, note?: string}"#),
    (
        "camera_unlink",
        r#"{device: string, unlinked: [string], now: [{facing: string, source: string}], applied: "live"|"at_boot",
            links: [@camera_link]}"#,
    ),
    ("camera_links", "[@camera_link]"),
    (
        "environment",
        r#"{device: string, environment: string, on: boolean, settings: object, environments: [{name: string, label: string, summary: string}],
            summary?: string, sun_elevation_deg?: number, sun_lux?: number, screen_nits?: number, contrast_ratio?: number,
            shade_contrast_ratio?: number, sunfleck_contrast_ratio?: number, surround_ratio?: number,
            gait?: {cadence: number, hold: string, step_hz: number, stride_hz: number, speed_m_s: number}, paused_at?: number}"#,
    ),
    (
        "device_finish",
        "{device: string, finish: string, custom: boolean, swatches?: [{id: string, label: string, frame: string, back: string}]}
            | {body: string, name: string, swatches: [{id: string, label: string, frame: string, back: string}]}
            | {bodies: [{id: string, name: string, platform: string, form_factor: string}]}",
    ),
    ("network_env", "{*: string}"),
    ("console", "[string]"),
    ("battery", "{level: number, ac: boolean, status: string, health: string, present: boolean}"),
    ("cellular", "{voice: string|null, data: string|null}"),
    ("phone_call", r#"[{direction: "inbound"|"outbound", number: string, state: string}]"#),
    ("sms", "null"),
    ("sensor", "{name: string, values: [number]} | {sensors: [string]}"),
    ("shake", "null"),
    (
        "motion_trace",
        r#"{sensors: [string], interval_ms: number, duration_ms: number, samples: [{t_ms: number, sensor: string, values: [number]}]}
            | {samples: number, sensors: [string], duration_ms: number, restored: boolean}"#,
    ),
    (
        "memory",
        r#"{host_rss_bytes: number|null, guest_ram_resident_bytes: number|null, balloon: "none"|"waiting"|"no_driver"|"active", reporting: boolean, balloon_bytes: number,
            target_bytes: number, reported_bytes: number, released_bytes: number,
            guest: {total_bytes: number|null, free_bytes: number|null, available_bytes: number|null, caches_bytes: number|null}}"#,
    ),
    ("rotate", "{orientation?: string, rotation?: number|null, note?: string}"),
    (
        "fold",
        "{angle?: number|null, angle_source?: string, target?: number, posture?: string, springboard_posture?: string, folded?: boolean, display?: string, \
         width?: number, height?: number, postures?: [string], motion?: string, profile?: string|null, band?: string|null, \
         duration?: number|null, orientation?: string|null, seconds?: number}",
    ),
    ("xr", "[string]"),
    ("touchpad", "null"),
    ("select", "null"),
    ("stylus", "null"),
    ("rotary", "null|{delta: number}"),
    ("vehicle", "null|[@reading]|@reading"),
    ("watch_gesture", "null"),
    ("remote_swipe", "null"),
    ("pointer", "null"),
    ("vision", "{yaw: number, pitch: number, position: [number], pinching: boolean}"),
    ("carplay", "null|{display: string, width: number, height: number}"),
    ("car_start", "{pid: number, serial: string, forward_port: number, resolution: string, dpi: number, input: string, headless: boolean}"),
    ("car_stop", "{pid: number, was_running: boolean, forward_removed: boolean}"),
];

/// The JSON Schema of a successful `method`'s result, or `None` for a name that isn't in
/// [`METHODS`] (or has no line in `OUTPUTS` yet: a test lists those).
pub fn output_schema(method: &str) -> Option<Value> {
    let (_, spec) = OUTPUTS.iter().find(|(m, _)| *m == method)?;
    METHODS.iter().any(|(m, ..)| *m == method).then(|| parse(spec).unwrap_or_else(|e| panic!("OUTPUTS[{method}]: {e}")))
}

/// Parses a type written in the grammar above into a schema.
fn parse(spec: &str) -> Result<Value, String> {
    let mut p = Parser { s: spec.as_bytes(), at: 0 };
    let schema = p.union()?;
    p.space();
    if p.at != p.s.len() {
        return Err(format!("unexpected `{}`", &spec[p.at..]));
    }
    Ok(schema)
}

fn def(name: &str) -> Result<&'static str, String> {
    DEFS.iter().find(|(n, _)| *n == name).map(|(_, d)| *d).ok_or_else(|| format!("no shared type `@{name}`"))
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.s.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.space();
        if self.s.get(self.at) == Some(&c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.eat(c) { Ok(()) } else { Err(format!("expected `{}` at {}", c as char, self.at)) }
    }

    fn word(&mut self) -> String {
        self.space();
        let start = self.at;
        while self.s.get(self.at).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            self.at += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.at]).into_owned()
    }

    fn quoted(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let start = self.at;
        while self.s.get(self.at).is_some_and(|c| *c != b'"') {
            self.at += 1;
        }
        let text = String::from_utf8_lossy(&self.s[start..self.at]).into_owned();
        self.expect(b'"')?;
        Ok(text)
    }

    fn union(&mut self) -> Result<Value, String> {
        let mut alts = vec![self.single()?];
        while self.eat(b'|') {
            alts.push(self.single()?);
        }
        Ok(join(alts))
    }

    fn single(&mut self) -> Result<Value, String> {
        self.space();
        match self.s.get(self.at) {
            Some(b'"') => Ok(json!({"type": "string", "enum": [self.quoted()?]})),
            Some(b'[') => {
                self.at += 1;
                let items = self.union()?;
                self.expect(b']')?;
                Ok(json!({"type": "array", "items": items}))
            }
            Some(b'{') => {
                self.at += 1;
                self.object()
            }
            Some(b'@') => {
                self.at += 1;
                parse(def(&self.word())?)
            }
            _ => match self.word().as_str() {
                "any" => Ok(json!({})),
                ty @ ("null" | "string" | "number" | "boolean" | "object") => Ok(json!({"type": ty})),
                other => Err(format!("unknown type `{other}` at {}", self.at)),
            },
        }
    }

    /// After `{`: the fields, the spliced shared ones, or `*: T`.
    fn object(&mut self) -> Result<Value, String> {
        if self.eat(b'*') {
            self.expect(b':')?;
            let values = self.union()?;
            self.expect(b'}')?;
            return Ok(json!({"type": "object", "additionalProperties": values}));
        }
        let (mut properties, mut required) = (Map::new(), Vec::new());
        self.fields(&mut properties, &mut required)?;
        self.expect(b'}')?;
        let mut schema = json!({"type": "object", "properties": properties});
        if !required.is_empty() {
            schema["required"] = required.into();
        }
        Ok(schema)
    }

    fn fields(&mut self, properties: &mut Map<String, Value>, required: &mut Vec<Value>) -> Result<(), String> {
        loop {
            self.space();
            match self.s.get(self.at) {
                Some(b'}') | None => return Ok(()),
                Some(b'.') => {
                    for _ in 0..3 {
                        self.expect(b'.')?;
                    }
                    self.expect(b'@')?;
                    let mut inner = Parser { s: def(&self.word())?.as_bytes(), at: 0 };
                    inner.fields(properties, required)?;
                }
                _ => {
                    let name = if self.s.get(self.at) == Some(&b'"') { self.quoted()? } else { self.word() };
                    if name.is_empty() {
                        return Err(format!("expected a field name at {}", self.at));
                    }
                    let optional = self.eat(b'?');
                    self.expect(b':')?;
                    if !optional {
                        required.push(name.clone().into());
                    }
                    properties.insert(name, self.union()?);
                }
            }
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }
}

/// `A | B`: string choices merge into one `enum`, plain types into one `type` list, a nullable
/// schema takes `null` into its `type`; anything else is `anyOf`.
fn join(alts: Vec<Value>) -> Value {
    if alts.len() == 1 {
        return alts.into_iter().next().unwrap_or_default();
    }
    let plain = |v: &Value| v.as_object().is_some_and(|o| o.len() == 1 && o["type"].is_string());
    let choices = |v: &Value| v["type"] == "string" && v["enum"].is_array() && v.as_object().is_some_and(|o| o.len() == 2);
    if alts.iter().all(choices) {
        let all: Vec<Value> = alts.iter().flat_map(|a| a["enum"].as_array().cloned().unwrap_or_default()).collect();
        return json!({"type": "string", "enum": all});
    }
    if alts.iter().all(plain) {
        return json!({"type": alts.iter().map(|a| a["type"].clone()).collect::<Vec<_>>()});
    }
    let null = json!({"type": "null"});
    let rest: Vec<&Value> = alts.iter().filter(|a| **a != null).collect();
    if rest.len() == 1 && rest[0]["type"].is_string() {
        let mut schema = rest[0].clone();
        schema["type"] = json!([rest[0]["type"], "null"]);
        // A string choice that may be null: the null is a value too.
        if let Some(choices) = schema.get_mut("enum").and_then(Value::as_array_mut) {
            choices.push(Value::Null);
        }
        return schema;
    }
    json!({"anyOf": alts})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_method_says_what_it_returns() {
        let missing: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| output_schema(m).is_none()).collect();
        assert!(missing.is_empty(), "add these to OUTPUTS in outputs.rs: {missing:?}");
        for (m, _) in OUTPUTS {
            assert!(METHODS.iter().any(|(name, ..)| name == m), "{m} is not a method");
        }
        assert_eq!(output_schema("nope"), None);
    }

    #[test]
    fn admission_and_pacing_are_described_once_and_boots_schema_stays_small() {
        // Schemas are inlined (no $ref), and `boot` is in every client's tool list (#292): its
        // output is one object, with the admission and pacing written out once and kept shallow.
        let boot = output_schema("boot").expect("boot").to_string();
        assert!(boot.len() < 2000, "boot's output schema is {} bytes", boot.len());
        for shared in ["\"verdict\":{", "\"admissible\":{", "\"steps\":{"] {
            assert_eq!(boot.matches(shared).count(), 1, "{shared} twice in boot's schema: {boot}");
        }
        for m in ["boot_many", "create", "clone"] {
            let s = output_schema(m).expect(m).to_string();
            assert_eq!(s.matches("\"admissible\":{").count(), 1, "{m}");
        }
        assert!(output_schema("admission_check").is_some_and(|s| s.to_string().contains("\"costs\"")));
    }

    #[test]
    fn the_grammar_reads_types_objects_unions_and_shared_parts() {
        assert_eq!(parse("null"), Ok(json!({"type": "null"})));
        assert_eq!(parse("[string]"), Ok(json!({"type": "array", "items": {"type": "string"}})));
        assert_eq!(
            parse(r#"{a: number, b?: string|null, "1s": "x"|"y"}"#),
            Ok(json!({"type": "object", "properties": {
                "a": {"type": "number"}, "b": {"type": ["string", "null"]}, "1s": {"type": "string", "enum": ["x", "y"]}},
                "required": ["a", "1s"]}))
        );
        assert_eq!(parse("{*: string}"), Ok(json!({"type": "object", "additionalProperties": {"type": "string"}})));
        let rotate = output_schema("rotate").expect("rotate");
        assert_eq!(rotate["type"], "object");
        assert!(rotate.get("required").is_none(), "iOS sets `orientation`, Android `rotation` and `note`");
        let vehicle = output_schema("vehicle").expect("vehicle");
        assert_eq!(vehicle["anyOf"].as_array().map(Vec::len), Some(3));
        let leaks = output_schema("mem_leaks").expect("mem_leaks");
        assert!(leaks["properties"]["pid"].is_object() && leaks["properties"]["leak_count"].is_object());
        assert!(leaks["required"].as_array().is_some_and(|r| r.contains(&json!("pid"))));
        assert_eq!(output_schema("devices").expect("devices")["items"]["properties"]["platform"]["enum"], json!(["ios", "android"]));
        assert_eq!(parse("{a: }").map(|_| ()).map_err(|e| !e.is_empty()), Err(true));
        assert!(parse("wat").is_err() && parse("@nope").is_err() && parse("[string").is_err());
    }
}
