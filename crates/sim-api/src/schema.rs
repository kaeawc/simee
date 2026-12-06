//! JSON Schemas for the method table's parameters, for front ends that need to describe a method's
//! input (the MCP server's tool definitions).
//!
//! [`METHODS`](crate::METHODS) writes each method's parameters as a short grammar:
//!
//! ```text
//! device, x, y, hold_ms?, display?(main|carplay)      names; `?` optional; (a|b) choices
//! name, platform?(ios|android); iOS: device_type      `;` starts a platform's parameters
//! text? | base64?                                      `|` is "one of these"
//! device, level(0-100)                                 (a-b) is a range; (x) is the default
//! kind?("x")                                           a quoted (x) is the one choice, no default
//! ```
//!
//! [`input_schema`] reads that grammar, so a new method (or a new parameter on one) is described
//! the moment it is in the table. A parameter's type comes from [`param_type`], which knows each
//! parameter name; a name it doesn't know has no `type` (anything goes) until one is added there.

use serde_json::{Map, Value, json};

use crate::METHODS;

/// How a parameter name is typed in a schema.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Str,
    Num,
    Int,
    Bool,
    /// An object whose values are strings (an environment).
    StrMap,
    /// Any object.
    Obj,
    /// An array of objects.
    Objects,
    /// An array of strings.
    Strings,
    /// An array of numbers.
    Numbers,
    /// A document given inline or by path: a string (a path or the text), an object or an array.
    Doc,
}

/// The type of the parameter `name` of `method`: the same for every method that takes it, bar the
/// few listed first (`stylus`'s `button` is the barrel button, `button`'s a name).
fn param_type(method: &str, name: &str) -> Option<Ty> {
    use Ty::*;
    Some(match name {
        "button" if method == "stylus" => Bool,
        // pinch, multi_touch and drag_path (#1176): drag_path's points are {x, y, duration_ms?}.
        "points" if method == "drag_path" => Objects,
        // drag_and_drop's press and target are {x, y}.
        "from" | "to" if method == "drag_and_drop" => Obj,
        "distance_start" | "distance_end" | "rotation_degrees" | "finger_spacing" | "distance" => Num,
        "fingers" | "release_hold_ms" => Int,
        // perf_* (#664): times are Unix ms.
        "from" | "to" if method.starts_with("perf_") => Int,
        "metrics" => Strings,
        "last_s" | "step_s" | "raw_h" | "mid_d" | "long_d" => Int,
        "records_gb" => Num,
        // perf_check, perf_baseline, perf_baselines (#670)
        "budget" => Doc,
        "baseline" => Str,
        "tolerance" | "weight" | "max_host_load" => Num,
        "ttl_d" | "min_samples" => Int,
        "allow_inexact" => Bool,
        "replace" if method == "perf_baseline" => Bool,
        "id" | "app" => Str,
        // Android's alias of `bundle_id` (#802), added by `input_schema` where Android reads one.
        "package" => Str,
        "devices" | "args" | "commands" => Strings,
        // prefs_*
        "store" | "cursor" => Str,
        "wait_ms" => Int,
        "stop" if method == "prefs_watch" || method == "watch" => Bool,
        "ops" => Objects,
        // db_* (#185); their `limit` is mem_*'s, below.
        "sql" => Str,
        // db_query's live view: a token an earlier read answered.
        "if_changed" => Str,
        "params" if method.starts_with("db_") => Obj,
        "snapshot" | "stop_app" => Bool,
        // mem_* (and launch's stack logging for them)
        "address" | "record" | "path_to" => Str,
        "raw" | "malloc_stack_logging" | "gc_first" | "details" | "retained" => Bool,
        // mem_* keeping a report, mem_artifact's content (#686)
        "save" | "content" => Bool,
        "limit" => Int,
        // launch's SwiftUI tracer, for ui_updates
        "ui_trace" => Bool,
        // type (#1120): put the guest clipboard back after a paste; empty the field first.
        "restore_clipboard" | "clear" => Bool,
        // iOS input (#1177): repair a dtuhidd input switch before sending.
        "repair" => Bool,
        // select (#1120): what to extend the selection over, and by how many steps.
        "extent" => Str,
        // camera_* and boot's camera links (#323)
        "facing" | "source" | "kind" | "camera_back" | "camera_front" => Str,
        // ui_updates on Android (#743): the app's R8 mapping.txt on the host; the window and how
        // many nodes to list (#775)
        "mapping" => Str,
        "duration_s" => Num,
        "top" => Int,
        // ui_updates on iOS (#742): keep the raw .ag-trace or Instruments .trace with the record
        "keep_trace" => Bool,
        // ... and the trace's level 3 events: skips, and causes as classes (#733, #735)
        "skips" | "causes" if method == "ui_updates" => Bool,
        // ... and terminating an app that wasn't launched with the tracer, to launch it with it (#738)
        "relaunch" if method == "ui_updates" => Bool,
        // ... and the app build's dSYM on the host, for nodes' file and line (#734)
        "dsym" if method == "ui_updates" => Str,
        // link, unlink, links and link_status (docs/design/device-links.md)
        "link" | "companion" => Str,
        "active" => Bool,
        "ports" if method == "link" => Obj,
        "state" if method == "links" => Str,
        // boot, boot_many, create and clone's admission, and admission_check (#275)
        "admission" => Str,
        "admission_timeout_s" | "count" => Int,
        // scene_get and scene_set (#156): the 3D view's camera in degrees and a device's turn in quarters
        "view" => Str,
        "zoom" | "pan_x" | "pan_y" | "one_to_one" => Num,
        "flip" | "reset" => Bool,
        "spin" => Int,
        // scene_describe and scene_render (#156): the slot in pixels, a foldable's drawn hinge in degrees.
        "width" | "height" if method.starts_with("scene_") => Int,
        "hinge" => Num,
        "transparent" => Bool,
        "frame" if method == "scene_render" => Bool,
        // scene_play (#254): a script inline, by name a demo, the row's devices
        "script" if method == "scene_play" => Doc,
        "demo" => Str,
        "dry_run" | "stop" | "status" if method == "scene_play" => Bool,
        // farm_ceiling (#207)
        "ceiling" => Int,
        // every iOS method's device set (#409)
        "set" => Str,
        // connections (#651): add the DNS lookups the device's NAT saw as rows of their own.
        "dns" if method == "connections" => Bool,
        // park, unpark and boot_many's spares (#653)
        "ready" => Bool,
        "ready_timeout_s" | "park_spare" => Int,
        // golden_ensure and boot_many's clones of a golden (#1100)
        "clone_from" => Str,
        "rebuild" if method == "golden_ensure" => Bool,
        // Android's logs filters (#158)
        "tag" | "min_level" => Str,
        // Android's kill and exec (#414)
        "force" => Bool,
        "max_bytes" => Int,
        // record_* and recordings (#1040): `video` is {fps?, max_size?, bitrate?}, `lease_s` seconds.
        "video" => Obj,
        "lease_s" => Int,
        "lease_token" | "label" => Str,
        // record_ring and record_save (#1049): the window in seconds, the ring's byte budget.
        "seconds" if matches!(method, "record_ring" | "record_save") => Int,
        // profile_vm (#186): the window in seconds and the sampling rate in Hz, both whole.
        "seconds" | "rate" if method == "profile_vm" => Int,
        "bytes" if method == "record_ring" => Int,
        "logs" if matches!(method, "record_ring" | "record_start") => Bool,
        // recording_events and recording_frame (#1050): a time is nanoseconds on the recording clock.
        "from_ns" | "to_ns" | "t_ns" => Int,
        "q" | "track" => Str,
        "reverse" => Bool,
        "keep" => Bool,
        // recording_attach (#1045): a perf record to take in, and the range it covers on the recording clock.
        "record_id" => Str,
        "t0_ns" | "t1_ns" => Int,
        // recording_export (#1069): `range` is {from_ns?, to_ns?}.
        "range" => Obj,
        "redact" => Bool,
        // recording_export: false refuses a file already at `path`.
        "replace" => Bool,
        // stream_* (#266)
        "whip_url" | "token" | "stream_id" => Str,
        "fps" | "max_size" | "bitrate" => Int,
        // screenshot's format (#200): png, jpeg; and JPEG's quality.
        "format" => Str,
        "quality" => Int,
        // screenshot and contrast_check (#675): a color-vision simulation and its strength.
        "simulate" => Str,
        "severity" => Num,
        "input" if method == "car_start" => Str,
        "input" | "own_encoder" => Bool,
        // car_start (#437)
        "resolution" => Str,
        "dpi" => Int,
        // accessibility (#674): a size name or index, a filter name, and the on/off fields.
        "text_size" => Doc,
        "color_filter" => Str,
        "bold_text" | "increase_contrast" | "reduce_motion" | "reduce_transparency" | "invert" | "magnification" | "extra_dim" => Bool,
        "headless" => Bool,
        "delete" | "window" | "device" | "platform" | "form_factor" | "name" | "device_type" | "runtime" | "system_image" | "path"
        | "url" | "bundle_id" | "text" | "base64" | "domain" | "key" | "language" | "uid" | "capture_id" | "program" | "command"
        | "predicate" | "last" | "preset" | "direction" | "gesture" | "button" | "phase" | "action" | "service" | "scope" | "display"
        | "orientation" | "posture" | "mode" | "profile" | "type" | "time" | "data_network" | "wifi_mode" | "cellular_mode"
        | "operator" | "battery_state" | "environment" | "press" | "property" | "pattern" | "appearance" | "restore" | "to" | "from" => Str,
        // keyboard_layout (#1244): a layout name, a Mac input source, `host` or `restore`; the
        // state a read answered, for a restore to put back exactly.
        "layout" => Str,
        "restore_to" => Obj,
        // location_route (#191): the route, its pace and the updates' interval.
        "gpx" | "kml" => Str,
        "points" => Doc,
        "speed" | "rate" => Num,
        "timestamps" | "loop" | "wait" => Bool,
        "interval_ms" => Int,
        // motion_trace (#191): the sensors to record, and the trace to replay.
        "sensors" => Strings,
        // app_export (#174): the parts to export (binary, data, prefs, external).
        "include" => Strings,
        "trace" => Doc,
        "csv" => Str,
        "hold_last" => Bool,
        "scale" | "x" | "y" | "z" | "x1" | "y1" | "x2" | "y2" | "to_x" | "to_y" | "latitude" | "longitude" | "delta" | "angle"
        | "passthrough" | "settle_cpu_pct" | "settle_window_s" | "cpu_pct" | "window_s" | "latency_ms" | "down_kbps" | "up_kbps"
        | "loss_pct" | "refresh_hz" => Num,
        "hold_ms"
        | "duration_ms"
        | "timeout_s"
        | "threshold_ms"
        | "settle_timeout_s"
        | "concurrency"
        | "first_port"
        | "usage"
        | "pid"
        | "signal"
        | "ticks"
        | "pressure"
        | "level"
        | "wifi_bars"
        | "cellular_bars"
        | "battery_level"
        | "state"
        | "port_base"
        | "port_count"
        | "settle_ms"
        | "lines"
        | "clipboard_settle_ms" => Int,
        // a11y_tree (#671)
        "flat" | "interactive_only" => Bool,
        "max_nodes" => Int,
        // wait_idle (#114)
        "quiet_ms" | "timeout_ms" => Int,
        // startup_time (#166): starts to time (iOS also takes settle_ms and timeout_ms).
        "runs" => Int,
        // HTTPS inspection (#182): network_inspect's body limit, network_flows' cursor and one flow.
        "body_limit" | "since" | "seq" => Int,
        // network_replay (#648): the seq of the flow to send again.
        "flow" => Int,
        "bodies" | "reveal" => Bool,
        // network_mock (#708): a rules file the proxy follows.
        "file" => Str,
        // network_release (#709): what to change when it lets a held request or response go.
        "edit" => Obj,
        // network_inspect on Android without root: "manual" (#873).
        "trust" => Str,
        // Trusted CAs (#685): cert_install's certificate and cert_remove's fingerprint.
        "pem" | "fingerprint" => Str,
        "screenshot" => Bool,
        // fold on an iPhone Duo (#883): how the hinge moves.
        "motion" | "band" => Str,
        "duration" => Num,
        "booted" | "companions" | "on" | "suppressed" | "undo" | "shaped" | "settle" | "settle_foreground" | "audio" | "mute" | "sizes"
        | "offline" | "proxy" | "face" | "foreground" | "eraser" | "folded" | "continuous" | "restart" | "stream" | "stop_stream"
        | "all" | "allow_mismatch" | "fresh" | "bytes" => Bool,
        // iOS points in the framebuffer's pixels as stored, not upright (#943).
        "panel" => Bool,
        // The Android file methods' opt-ins: `adb root` and `pm clear`.
        "root" | "pm_clear" => Bool,
        "env" => StrMap,
        "payload" | "region" => Obj,
        // Android notify and biometric (#419)
        "extras" => Obj,
        "finger_id" => Int,
        // The console's hardware controls (#160)
        "charging" | "ac" | "present" => Bool,
        "status" | "health" | "voice" | "data" | "number" => Str,
        "rssi" => Int,
        // port_reverse (#168): TCP ports.
        "device_port" | "host_port" => Int,
        // fault (#165): an app standby bucket, `am send-trim-memory`'s level, the space storage_fill leaves.
        "bucket" | "trim_level" => Str,
        // locale (#164): which of language, locale, app_language, time_zone and rtl.
        "setting" => Str,
        // add_media (#163): the host files, and Android's album under /sdcard/DCIM.
        "paths" => Strings,
        "album" => Str,
        "free_mib" => Int,
        // emu's memory report (#776): the balloon's target.
        "target_mib" => Int,
        "intensity" => Num,
        // environment (#1378)
        "time_of_day" | "brightness" | "heading" | "cloud_cover" | "tilt" | "roll" => Num,
        "weather" | "coating" | "render_quality" => Str,
        // environment's jogging (#1383)
        "cadence" | "motion_time" => Num,
        "hold" => Str,
        "paused" => Bool,
        // device_finish (#1471)
        "finish" | "body" => Str,
        "polarized" => Bool,
        "values" => Numbers,
        // network_mock's compare-and-set (#1209): the rules the new list was built from.
        "rules" | "expect" => Objects,
        // tooling_policy and tooling_pin (#863)
        "download" | "apply" | "lock" | "item" => Str,
        "snapshot_lock" | "unpin" => Bool,
        // tooling_xcode (#866)
        "developer_dir" => Str,
        // tooling_check (#860)
        "refresh" => Bool,
        "channel" => Str,
        // tooling_stage, tooling_apply and tooling_rollback (#862)
        "items" => Strings,
        "when" => Str,
        "wait_secs" => Int,
        "confirm" => Bool,
        // tooling_apply {platform: ios} (#867)
        "prewarm" => Bool,
        // tooling_cleanup (#864)
        "dry_run" | "compact" | "include_devices" | "all_devices" | "confirm_all_devices" => Bool,
        "older_than_days" => Int,
        "plan_token" => Str,
        "only" => Strings,
        // storage, reclaim and storage_mark (#1495)
        "kinds" => Strings,
        "unused_days" => Int,
        "orphaned" | "broken" => Bool,
        "created_by" => Str,
        // tooling_setup_plan and tooling_setup (#1357)
        "xcode" => Str,
        "runtimes" => Strings,
        "select" if method.starts_with("tooling_setup") => Bool,
        // vision (#1134): head turns in degrees, moves in meters.
        "yaw" | "pitch" | "dx" | "dy" | "dz" => Num,
        _ => return None,
    })
}

/// One parameter read from a method's grammar.
struct Param {
    name: String,
    optional: bool,
    /// The choices in `name(a|b)`, as JSON values.
    choices: Vec<Value>,
    /// `name(0-100)`.
    range: Option<(i64, i64)>,
    /// `name?(true)`: the one value in parentheses.
    default: Option<Value>,
    /// Other text in the parentheses, as a note.
    note: Option<String>,
    /// `iOS` or `Android`, from the section it was written in.
    only: Option<&'static str>,
}

/// Splits `s` at every `sep` that isn't inside brackets, braces, parentheses or quotes.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let (mut parts, mut depth, mut quoted, mut start) = (Vec::new(), 0i32, false, 0);
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' | '[' | '{' if !quoted => depth += 1,
            ')' | ']' | '}' if !quoted => depth -= 1,
            c if c == sep && depth == 0 && !quoted => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// A choice or default written in the grammar: `true`, a number, `"quoted"` or a bare word.
fn literal(s: &str) -> Value {
    let s = s.trim();
    match s {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match s.parse::<i64>() {
            Ok(n) => Value::from(n),
            Err(_) => Value::String(s.trim_matches('"').to_owned()),
        },
    }
}

/// Whether `s` is a plain choice: a word, a number or a quoted word (`landscape-right`, `"boot"`).
fn is_choice(s: &str) -> bool {
    let s = s.trim().trim_matches('"');
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// One alternative of an item: `name`, `name?`, `name(a|b)`, `name?(x)`. Literals such as
/// `"default"` and anything that isn't a name are skipped.
fn parse_atom(atom: &str, only: Option<&'static str>) -> Option<Param> {
    let atom = atom.trim();
    let name_end = atom.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).unwrap_or(atom.len());
    let name = &atom[..name_end];
    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return None;
    }
    let mut rest = atom[name_end..].trim_start();
    let optional = rest.starts_with('?');
    rest = rest.trim_start_matches('?').trim_start();
    let mut param = Param { name: name.to_owned(), optional, choices: Vec::new(), range: None, default: None, note: None, only };
    if let Some(inner) = rest.strip_prefix('(').and_then(|r| r.rfind(')').map(|end| &r[..end])) {
        // `(a|b|c; iOS)`: the choices, then a note on where they apply.
        let (body, tail) = inner.split_once(';').map_or((inner, None), |(b, t)| (b, Some(t.trim())));
        let alts: Vec<&str> = body.split('|').collect();
        let range = body.split_once('-').and_then(|(a, b)| Some((a.trim().parse::<i64>().ok()?, b.trim().parse::<i64>().ok()?)));
        if let Some(range) = range {
            param.range = Some(range);
        } else if alts.len() > 1 && alts.iter().all(|a| is_choice(a)) {
            param.choices = alts.iter().map(|a| literal(a)).collect();
        } else if alts.len() == 1 && is_choice(body) && !body.trim().starts_with('.') {
            // `timeout_s?(600)` is a default; `name(slim)`, with no `?`, is the one choice there is,
            // and so is `kind?("x")`, quoted: optional, with nothing applied when left out.
            if optional && !body.trim().starts_with('"') {
                param.default = Some(literal(body));
            } else {
                param.choices = vec![literal(body)];
            }
        } else if !body.trim().is_empty() && !body.trim_start().starts_with(['[', '{']) {
            param.note = Some(inner.trim().to_owned());
        }
        if let Some(tail) = tail.filter(|_| param.note.is_none() && !param.choices.is_empty()) {
            param.note = Some(tail.to_owned());
        }
    }
    Some(param)
}

/// Every parameter of a method's grammar, with whether it is required, and the groups of
/// alternatives of which the method wants one (`ticks | delta`; JSON Schema can't say so without
/// `anyOf` at the top, which tool clients refuse, so a group's members are each optional in the
/// schema and say which others they go with).
fn parse(spec: &str) -> (Vec<(Param, bool)>, Vec<Vec<String>>) {
    let mut out: Vec<(Param, bool)> = Vec::new();
    let mut groups: Vec<Vec<String>> = Vec::new();
    for (i, section) in split_top(spec, ';').into_iter().enumerate() {
        let section = section.trim();
        let (only, section) = if let Some(rest) = section.strip_prefix("iOS:") {
            (Some("iOS"), rest)
        } else if let Some(rest) = section.strip_prefix("Android:") {
            (Some("Android"), rest)
        } else {
            (None, section)
        };
        for item in split_top(section, ',') {
            let alts = split_top(item, '|');
            let parsed: Vec<Param> = alts.iter().filter_map(|atom| parse_atom(atom, only)).collect();
            // Alternatives are names to choose between; a quoted word beside one name is a value it may take.
            let one_of = parsed.len() > 1;
            if one_of && i == 0 && only.is_none() && parsed.iter().all(|p| !p.optional) {
                groups.push(parsed.iter().map(|p| p.name.clone()).collect());
            }
            for param in parsed {
                // Required: written without `?` or a default, alone, in the section every device reads.
                let required = !param.optional && param.default.is_none() && !one_of && i == 0 && only.is_none();
                match out.iter_mut().find(|(p, _)| p.name == param.name) {
                    Some((_, was_required)) => *was_required &= required,
                    None => out.push((param, required)),
                }
            }
        }
    }
    (out, groups)
}

/// The groups of alternatives of which `method` wants one of each (`console`'s `command | commands`).
#[cfg(test)]
pub(crate) fn one_of(method: &str) -> Vec<Vec<String>> {
    METHODS.iter().find(|(name, ..)| *name == method).map(|(_, spec, _)| parse(spec).1).unwrap_or_default()
}

/// Parameters a method takes that its grammar can't write as a list of names (`xr`'s actions each
/// read different ones).
const IRREGULAR: &[(&str, &[&str])] = &[
    ("xr", &["x", "y", "z", "environment", "passthrough", "mode", "phase", "press", "gesture"]),
    ("vision", &["x", "y", "phase", "yaw", "pitch", "dx", "dy", "dz"]),
];

/// Methods whose grammar writes alternative forms with shared names (`touchpad`: a touch is `x, y`,
/// a swipe adds `to_x, to_y`), which a per-name reading can't tell apart: the parameters every
/// form needs.
const REQUIRED: &[(&str, &[&str])] =
    &[("touchpad", &["device", "x", "y"]), ("stylus", &["device", "x", "y"]), ("pointer", &["device", "x", "y"])];

/// What `bundle_id` and its alias `package` say on a method Android devices take (#802): the
/// Android dispatcher reads `package` as `bundle_id` and refuses both at once.
const PACKAGE_ALIAS: &str = "Android: or `package`";

/// The JSON Schema (an object schema) of `method`'s parameters, or `None` for a name that isn't in
/// [`METHODS`]. Choices, ranges and defaults become `enum`, `minimum`/`maximum` and `default`;
/// parameters only one platform reads say so in their `description`.
pub fn input_schema(method: &str) -> Option<Value> {
    let (_, spec, _) = METHODS.iter().find(|(name, ..)| *name == method)?;
    let mut properties = Map::new();
    let mut required = Vec::new();
    let (mut params, groups) = parse(spec);
    for name in IRREGULAR.iter().filter(|(m, _)| *m == method).flat_map(|(_, names)| names.iter()) {
        if !params.iter().any(|(p, _)| p.name == *name) {
            let param =
                Param { name: (*name).to_owned(), optional: true, choices: vec![], range: None, default: None, note: None, only: None };
            params.push((param, false));
        }
    }
    let fixed = REQUIRED.iter().find(|(m, _)| *m == method).map(|(_, names)| *names);
    for (param, mut is_required) in params {
        if let Some(names) = fixed {
            is_required = names.contains(&param.name.as_str());
        }
        if is_required {
            required.push(Value::String(param.name.clone()));
        }
        let mut prop = property(method, &param);
        if let Some(group) = groups.iter().find(|g| g.contains(&param.name)) {
            let names: Vec<String> = group.iter().map(|n| format!("`{n}`")).collect();
            let note = format!("give one of {}", names.join(", "));
            prop["description"] = match prop["description"].as_str() {
                Some(text) => format!("{text}; {note}").into(),
                None => note.into(),
            };
        }
        properties.insert(param.name.clone(), prop);
    }
    if properties.contains_key("bundle_id") && crate::methods::platforms(method).contains(&sim_core::platform::Platform::Android) {
        if let Some(Value::Object(prop)) = properties.get_mut("bundle_id") {
            let text = match prop.get("description").and_then(Value::as_str) {
                Some(text) => format!("{text}; {}", PACKAGE_ALIAS),
                None => PACKAGE_ALIAS.to_owned(),
            };
            prop.insert("description".into(), text.into());
        }
        properties.insert("package".into(), json!({"type": "string"}));
    }
    // `device` is looked up across both platforms; `platform` picks one when a name is both an iOS
    // device and an AVD (docs/api.md). `create`'s `device` is a hardware profile, not a lookup.
    if method != "create" && properties.contains_key("device") && !properties.contains_key("platform") {
        // No description: it is on every device tool, and every agent reads the list each turn.
        properties.insert("platform".into(), json!({"type": "string", "enum": ["ios", "android"]}));
    }
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = Value::Array(required);
    }
    Some(schema)
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Methods whose `x`/`y` (and `x1`…`to_y`) are the device's pixels, the space `screen` reports.
/// (`touchpad` takes touchpad units; `xr` turns and moves in radians and meters.)
const IN_PIXELS: &[&str] = &["tap", "swipe", "scroll", "pinch", "multi_touch", "touch", "stylus", "pointer", "vision"];

/// The unit of a parameter, from its name: `_ms`, `_s`, `_pct`, `_kbps`, and pixel coordinates.
fn unit(method: &str, name: &str) -> Option<&'static str> {
    if IN_PIXELS.contains(&method) && matches!(name, "x" | "y" | "x1" | "y1" | "x2" | "y2" | "to_x" | "to_y") {
        return Some("device pixels");
    }
    if method == "scroll" && matches!(name, "dx" | "dy") {
        return Some("device pixels");
    }
    if matches!(method, "pinch" | "multi_touch") && matches!(name, "distance_start" | "distance_end" | "distance" | "finger_spacing") {
        return Some("device pixels");
    }
    if matches!(method, "scene_locate" | "scene_tap") && matches!(name, "x" | "y") {
        return Some("pixels of the scene's slot (scene_render's picture), from its top-left");
    }
    Some(match name {
        _ if name.ends_with("_ms") => "milliseconds",
        _ if name.ends_with("_s") => "seconds",
        "cpu_pct" | "settle_cpu_pct" => "percent of one core",
        _ if name.ends_with("_pct") => "percent",
        _ if name.ends_with("_kbps") => "kilobits per second",
        _ => return None,
    })
}

/// The schema of one parameter.
fn property(method: &str, param: &Param) -> Value {
    let ty = param_type(method, &param.name);
    let mut prop = object(match ty {
        Some(Ty::Str) => json!({"type": "string"}),
        Some(Ty::Num) => json!({"type": "number"}),
        Some(Ty::Int) => json!({"type": "integer"}),
        Some(Ty::Bool) => json!({"type": "boolean"}),
        Some(Ty::StrMap) => json!({"type": "object", "additionalProperties": {"type": "string"}}),
        Some(Ty::Obj) => json!({"type": "object"}),
        Some(Ty::Objects) => json!({"type": "array", "items": {"type": "object"}}),
        Some(Ty::Strings) => json!({"type": "array", "items": {"type": "string"}}),
        Some(Ty::Numbers) => json!({"type": "array", "items": {"type": "number"}}),
        // An example a client can copy: a budget as a list of rule lines.
        Some(Ty::Doc) => json!({"type": ["string", "object", "array"], "examples": [["frames.fps p50 >= 55 error", "cpu.pct mean <= 80"]]}),
        None => json!({}),
    });
    if !param.choices.is_empty() {
        // Choices that mix types (`false`, `"boot"`) say so by leaving the type out.
        let uniform = |f: fn(&Value) -> bool| param.choices.iter().all(f);
        if !(uniform(Value::is_string) || uniform(Value::is_boolean) || uniform(Value::is_number)) {
            prop.remove("type");
        }
        prop.insert("enum".into(), Value::Array(param.choices.clone()));
    }
    if let Some((min, max)) = param.range {
        prop.insert("minimum".into(), min.into());
        prop.insert("maximum".into(), max.into());
    }
    if let Some(default) = &param.default {
        // A default of the parameter's own type; `profile?(slim)` is a string, `first_port?(5554)` a number.
        let fits = match ty {
            Some(Ty::Bool) => default.is_boolean(),
            Some(Ty::Num | Ty::Int) => default.is_number(),
            Some(Ty::Str) => default.is_string(),
            _ => true,
        };
        if fits {
            prop.insert("default".into(), default.clone());
        }
    }
    let mut notes = Vec::new();
    if method == "type" && param.name == "text" {
        // A longer text is refused (#1420); a number in the schema lets a client check first.
        prop.insert("maxLength".into(), sim_core::paste::MAX_TYPE_CHARS.into());
        notes.push(format!("at most {} characters per call", sim_core::paste::MAX_TYPE_CHARS));
    }
    if param.name == "device" {
        notes.push("UDID, name or `booted`".to_owned());
    }
    if let Some(only) = param.only {
        notes.push(format!("{only} only"));
    }
    if let Some(unit) = unit(method, &param.name) {
        notes.push(unit.to_owned());
    }
    if let Some(note) = &param.note {
        notes.push(note.clone());
    }
    if !notes.is_empty() {
        prop.insert("description".into(), notes.join("; ").into());
    }
    Value::Object(prop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::platform::Platform;

    fn schema(method: &str) -> Value {
        input_schema(method).unwrap_or_else(|| panic!("{method} is a method"))
    }

    #[test]
    fn type_text_says_its_cap() {
        let text = &schema("type")["properties"]["text"];
        assert_eq!(text["maxLength"], 5000);
        assert!(text["description"].as_str().expect("description").contains("5000 characters"));
    }

    #[test]
    fn a_method_that_looks_a_device_up_takes_the_platform_to_look_it_up_in() {
        for method in ["boot", "shutdown", "tap", "info", "launch"] {
            assert_eq!(schema(method)["properties"]["platform"]["enum"], json!(["ios", "android"]), "{method}");
        }
        // `create`'s `device` is a hardware profile, and a method that names no device has no use for it.
        assert!(schema("create")["properties"]["platform"]["enum"].is_array(), "create's own `platform` stays");
        assert!(schema("create")["properties"]["device"].is_object());
        assert!(schema("boot_many")["properties"].get("device").is_none());
        // Where a method lists `platform` itself, its own description and choices are kept.
        assert_eq!(schema("devices")["properties"]["platform"]["enum"], json!(["android", "ios"]));
        // So one that looks a device up and lists `platform` too must give it the choices, or
        // agents lose them (#1573's `device_finish`).
        let unchoiced: Vec<_> = METHODS
            .iter()
            .map(|(method, ..)| *method)
            .filter(|&method| method != "create" && schema(method)["properties"].get("device").is_some())
            .filter(|&method| !schema(method)["properties"]["platform"]["enum"].is_array())
            .collect();
        assert!(unchoiced.is_empty(), "give `platform` its choices, `platform?(ios|android)`: {unchoiced:?}");
    }

    #[test]
    fn android_app_methods_advertise_package_as_bundle_ids_alias() {
        for method in ["launch", "terminate", "uninstall", "mem_meminfo", "kill", "memory_warning", "privacy"] {
            let s = schema(method);
            assert_eq!(s["properties"]["package"]["type"], "string", "{method}");
            let bundle = s["properties"]["bundle_id"]["description"].as_str().unwrap_or_default();
            assert!(bundle.contains("or `package`"), "{method}: {bundle}");
            assert!(!s["required"].as_array().is_some_and(|r| r.contains(&json!("package"))), "{method}");
        }
        // iOS-only methods keep `bundle_id` alone.
        assert!(schema("mem_history")["properties"].get("package").is_none());
        assert_eq!(schema("launch")["required"], json!(["device", "bundle_id"]));
    }

    #[test]
    fn required_optional_and_typed() {
        let tap = schema("tap");
        assert_eq!(tap["required"], json!(["device", "x", "y"]));
        assert_eq!(tap["properties"]["x"]["type"], "number");
        assert_eq!(tap["properties"]["hold_ms"]["type"], "integer");
        assert_eq!(tap["properties"]["display"]["enum"], json!(["main", "outer", "inner", "carplay", "car"]));
        assert_eq!(tap["properties"]["device"]["description"], "UDID, name or `booted`");
        assert_eq!(schema("devices").get("required"), None, "every parameter is optional");
        assert_eq!(schema("help"), json!({"type": "object", "properties": {}}));
    }

    #[test]
    fn platform_sections_are_optional_and_say_where_they_apply() {
        let create = schema("create");
        assert_eq!(create["required"], json!(["name"]));
        assert_eq!(create["properties"]["device_type"]["description"], "iOS only");
        assert_eq!(create["properties"]["system_image"]["description"], "Android only");
        // #421: bundles on both platforms; `allow_mismatch` is Android's, a device set iOS's.
        let (export, import) = (schema("export"), schema("import"));
        assert_eq!((&export["required"], &export["properties"]["to"]["type"]), (&json!(["device", "to"]), &json!("string")));
        assert_eq!((&import["required"], &import["properties"]["from"]["type"]), (&json!(["from", "name"]), &json!("string")));
        assert_eq!(import["properties"]["allow_mismatch"]["description"], "Android only");
        assert_eq!((&export["properties"]["set"]["type"], &import["properties"]["set"]["type"]), (&json!("string"), &json!("string")));
        let boot = schema("boot");
        assert_eq!(boot["required"], json!(["device"]));
        assert_eq!(boot["properties"]["env"]["type"], "object");
        assert_eq!(boot["properties"]["settle_foreground"]["default"], true);
        // #223: leaving `profile` out applies none, so the schema names the profiles without defaulting to one.
        let profiles = json!(["slim", "automobile"]);
        assert_eq!((boot["properties"]["profile"].get("default"), &boot["properties"]["profile"]["enum"]), (None, &profiles));
        assert_eq!(schema("boot_many")["properties"]["profile"]["enum"], profiles);
        // #871: `create` writes one before the first boot, as AutoMobile does; no default either.
        let create = schema("create");
        assert_eq!((create["properties"]["profile"].get("default"), &create["properties"]["profile"]["enum"]), (None, &profiles));
        assert_eq!(create["properties"]["profile"]["description"], "iOS only");
        // `profile`'s `name(slim|automobile)` has no `?`: the dispatcher requires it.
        // A quoted single value on an optional parameter is its one choice, not a default.
        let quoted = parse_atom("kind?(\"x\")", None).expect("a parameter");
        assert_eq!((quoted.optional, quoted.choices, quoted.default), (true, vec![json!("x")], None));
        let profile = schema("profile");
        assert_eq!(profile["required"], json!(["device", "name"]));
        assert_eq!((profile["properties"]["name"]["enum"].clone(), profile["properties"]["name"].get("default")), (profiles, None));
        assert_eq!(boot["properties"]["audio"]["default"], false);
        assert_eq!(schema("boot_many")["properties"]["first_port"]["default"], 5554);
        assert_eq!(schema("boot_many")["properties"]["devices"], json!({"type": "array", "items": {"type": "string"}}));
    }

    #[test]
    fn admission_is_a_choice_on_every_lifecycle_call() {
        // #275: boot and boot_many may wait; create and clone report or refuse.
        for (method, modes) in [
            ("boot", json!(["ignore", "refuse", "wait"])),
            ("boot_many", json!(["ignore", "refuse", "wait"])),
            ("create", json!(["ignore", "refuse"])),
            ("clone", json!(["ignore", "refuse"])),
        ] {
            let s = schema(method);
            assert_eq!((&s["properties"]["admission"]["enum"], s["properties"]["admission"].get("default")), (&modes, None), "{method}");
            assert!(!s["required"].as_array().is_some_and(|r| r.contains(&json!("admission"))), "{method}");
        }
        let boot = schema("boot_many");
        assert_eq!(boot["properties"]["admission_timeout_s"], json!({"type": "integer", "description": "seconds"}));
        let check = schema("admission_check");
        assert_eq!(check["required"], json!(["platform"]));
        assert_eq!(check["properties"]["platform"]["enum"], json!(["ios", "android"]));
        assert_eq!(
            (&check["properties"]["form_factor"]["default"], &check["properties"]["count"]["default"]),
            (&json!("phone"), &json!(1))
        );
    }

    #[test]
    fn alternatives_are_all_optional() {
        let write = schema("write");
        assert_eq!(write["required"], json!(["device", "path"]));
        assert!(write["properties"]["text"].is_object() && write["properties"]["base64"].is_object());
        assert_eq!(schema("console")["required"], json!(["device"]));
        assert!(schema("console")["properties"]["commands"].is_object());
        // `audio_route`'s `uid | "default"` is the uid alone, and required: the quoted word is a value, not a name
        // (beside `device`, `platform`, `scope` and the device set).
        assert_eq!(schema("audio_route")["properties"].as_object().map(|p| p.len()), Some(5));
        assert_eq!(schema("audio_route")["required"], json!(["device", "scope", "uid"]));
        let rotary = schema("rotary");
        assert_eq!(rotary["required"], json!(["device"]));
        assert_eq!(rotary["properties"]["delta"]["description"], "Digital Crown units; iOS; give one of `ticks`, `delta`");
        assert_eq!(one_of("fold"), [["folded", "angle", "posture"]]);
        assert_eq!(one_of("console"), [["command", "commands"]]);
        assert_eq!(one_of("write"), [["text", "base64"]]);
        // `text? | base64?` are both optional, and a lone name or a quoted word is no group.
        assert!(parse("device, text? | base64?").1.is_empty() && one_of("audio_route").is_empty() && one_of("tap").is_empty());
    }

    #[test]
    fn choices_ranges_and_defaults() {
        let button = schema("button");
        let choices = button["properties"]["button"]["enum"].as_array().expect("choices");
        assert!(choices.contains(&json!("home")) && choices.contains(&json!("play-pause")) && choices.contains(&json!("back")));
        assert_eq!(schema("audio_volume")["properties"]["level"], json!({"type": "integer", "minimum": 0, "maximum": 100}));
        assert_eq!(schema("fold")["properties"]["angle"]["maximum"], 180);
        let rotate = schema("rotate");
        assert_eq!(rotate["properties"]["orientation"]["enum"].as_array().map(Vec::len), Some(4));
        assert_eq!(rotate["properties"]["orientation"]["description"], "iOS");
        // Choices of mixed types carry no `type`.
        let inject = &schema("network_shape")["properties"]["inject"];
        assert_eq!(inject["enum"], json!([false, true, "launchd", "boot"]));
        assert_eq!(inject.get("type"), None);
        assert_eq!(schema("network_shape")["properties"]["rules"]["type"], "array");
    }

    #[test]
    fn irregular_grammars_still_list_their_names() {
        let xr = schema("xr");
        assert_eq!(xr["required"], json!(["device", "action"]));
        for name in ["x", "z", "environment", "passthrough", "mode", "phase", "press", "gesture"] {
            assert!(xr["properties"][name].is_object(), "{name}");
        }
        assert_eq!(schema("touchpad")["properties"]["to_x"]["type"], "number");
        // A touch is `x, y`; only a swipe adds `to_x, to_y`.
        assert_eq!(schema("touchpad")["required"], json!(["device", "x", "y"]));
        // `ticks | delta`: an Apple Watch takes either, an Android watch only `ticks`, so neither is
        // required alone; each says it goes with the other.
        assert_eq!(schema("pointer")["required"], json!(["device", "x", "y"]));
        assert_eq!(schema("rotary")["required"], json!(["device"]));
        assert_eq!(one_of("rotary"), [["ticks", "delta"]]);
        assert_eq!(schema("rotary")["properties"]["ticks"]["description"], "give one of `ticks`, `delta`");
        let stylus = schema("stylus");
        assert_eq!(stylus["required"], json!(["device", "x", "y"]));
        assert_eq!(
            (stylus["properties"]["button"]["type"].clone(), stylus["properties"]["pressure"]["type"].clone()),
            (json!("boolean"), json!("integer"))
        );
        assert_eq!(schema("button")["properties"]["button"]["type"], "string");
    }

    /// What a dispatcher makes of `p` for the parameters that have defaults: the options it parses
    /// them into, as text. `None`: no reader is known for that method on that platform.
    fn parsed(method: &str, platform: Platform, p: &Value) -> Option<Result<String, String>> {
        fn text<T: std::fmt::Debug>(r: Result<T, String>) -> Option<Result<String, String>> {
            Some(r.map(|v| format!("{v:?}")))
        }
        match (platform, method) {
            (Platform::Android, "boot") => text(crate::android::boot_options(p)),
            (Platform::Android, "boot_many") => text(crate::android::boot_many_options_in(p, &emu_avd::STOCK_PORTS)),
            (Platform::Android, "import") => text(crate::android::import_allows_mismatch(p)),
            (Platform::Android, "logs") => text(crate::android_logs::options(p)),
            (Platform::Android, "car_start") => text(crate::android_car::start_options(p)),
            (Platform::Android, "shake") => text(crate::android_controls::shake_options(p)),
            (Platform::Android, m) if crate::android_mem::METHODS.contains(&m) => text(crate::android_mem::options(m, p)),
            (Platform::Android, "ui_updates") => text(crate::android_ui_updates::options(p)),
            (Platform::Android, "method_trace") => text(crate::android_method_trace::options(p)),
            (Platform::Android, "profile_vm") => text(crate::android_vm_profile::options(p)),
            (Platform::Ios, "ui_updates") => text(crate::ui_trace::window(p).and_then(|w| {
                Ok((w, crate::ui_trace::top(p)?, crate::perf::keep_trace(p)?, crate::ui_trace::level(p)?, crate::ui_trace::relaunch(p)?))
            })),
            (Platform::Ios, "hang_watch") => text(crate::ios_hang::action(p)),
            // Android's `settle` reads what iOS's does.
            (Platform::Android, "settle") => text(crate::settle::options(p)),
            // It needs a platform to read the rest.
            (_, "admission_check") => text(crate::methods::check_params(&{
                let mut p = p.clone();
                p["platform"] = json!("android");
                p
            })),
            (_, "a11y_tree") => text(crate::a11y::options(p)),
            (_, "a11y_element") => text(crate::a11y::check_display(p)),
            (_, "contrast_check") => text(crate::contrast::sweep_options(p)),
            (_, "thumbnail") => text(crate::thumbnail::options(p)),
            (_, "stream_start") => text(crate::stream::settings(p)),
            (_, "record_start") => text(crate::record::options(p)),
            (_, "frames") => text(crate::frames::window(p)),
            (_, m) if crate::scene_view::METHODS.contains(&m) => text(crate::scene_view::options(p)),
            (_, "perf_baseline") => text(crate::perf::baseline_options(p)),
            (_, "tooling_inventory") => text(crate::tooling::options(p)),
            (_, "tooling_check") => text(crate::tooling::check::options(p)),
            (_, "tooling_stage") => text(crate::tooling::change::stage_options(p)),
            (_, "tooling_apply") => text(crate::tooling::change::apply_options(p)),
            (_, "tooling_cleanup") => text(crate::tooling::cleanup::options(p)),
            (_, "storage") => text(crate::storage::storage_options(p)),
            // It needs a rule to read the rest, and refuses the base's `device` and `settle`, which it doesn't take.
            (_, "reclaim") => text(crate::storage::reclaim_options(&{
                let mut p = p.clone();
                p["broken"] = json!(true);
                if let Some(o) = p.as_object_mut() {
                    o.remove("device");
                    o.remove("settle");
                }
                p
            })),
            (_, "tooling_setup_plan") => text(crate::tooling::setup::options(p)),
            (_, "tooling_setup") => text(crate::tooling::setup::options(p)),
            // It needs the package to read the rest.
            (_, "tooling_rollback") => text(crate::tooling::change::rollback_options(&{
                let mut p = p.clone();
                p["item"] = json!("platform-tools");
                p
            })),
            (_, "network_replay") => text(crate::inspect::replay_options(p)),
            (_, "perf_check") => text(crate::perf::check_options(p)),
            // It needs the app to read the rest, and refuses nothing else the base carries.
            #[cfg(target_os = "macos")]
            (Platform::Ios, "startup_time") => {
                text(crate::startup::options(&with_app(p)).and_then(|(_, kind, runs)| {
                    crate::ios::startup_options(p).map(|(settle, timeout)| (kind.name(), runs, settle, timeout))
                }))
            }
            (_, "startup_time") => text(crate::startup::options(&with_app(p)).map(|(_, kind, runs)| (kind.name(), runs))),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "boot") => text(crate::ios::boot_plan_text(p, false)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "boot_many") => text(crate::ios::boot_plan_text(p, true)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "golden_ensure") => text(crate::ios::golden_options_text(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "settle") => text(crate::ios::settle_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "park") => text(crate::ios::park_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "unpark") => text(crate::ios::unpark_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "logs") => text(crate::ios::log_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "wait_idle") => text(crate::ios::wait_idle_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "mem_leaks" | "mem_heap" | "mem_vmmap" | "mem_history") => text(Ok(crate::ios::mem_deadline(p))),
            _ => None,
        }
    }

    /// `p` with the app `startup_time` needs before it reads anything else.
    fn with_app(p: &Value) -> Value {
        let mut p = p.clone();
        p["bundle_id"] = json!("com.example.app");
        p
    }

    /// Every `default` a schema advertises is what the server does when the key is left out (#223:
    /// `boot`'s `profile` said "slim" while the server applied none; #221: `contrast_check`'s
    /// `appearance` said "both"). Driven by the table: each method's schema defaults, on each
    /// platform that reads the parameter, through the options its dispatcher parses them into.
    #[test]
    fn every_advertised_default_is_what_the_server_does_without_the_key() {
        let (mut checked, mut unread) = (Vec::new(), Vec::new());
        for (method, ..) in METHODS {
            let s = schema(method);
            for (name, prop) in s["properties"].as_object().expect("properties") {
                let Some(default) = prop.get("default") else { continue };
                // The other parameters a reader needs to reach this one (settle's rule only with settle).
                let mut base = json!({"device": "d", "settle": true});
                let only = prop["description"].as_str().unwrap_or("");
                for &platform in crate::platforms(method) {
                    let reads = match platform {
                        Platform::Ios => !only.contains("Android only"),
                        Platform::Android => !only.contains("iOS only"),
                    };
                    if !reads || (platform == Platform::Ios && !cfg!(target_os = "macos")) {
                        continue;
                    }
                    let Some(omitted) = parsed(method, platform, &base) else {
                        unread.push(format!("{method}.{name} ({platform:?})"));
                        continue;
                    };
                    base[name] = default.clone();
                    let given = parsed(method, platform, &base).expect("the same reader");
                    base.as_object_mut().expect("object").remove(name);
                    assert_eq!(omitted, given, "{method}.{name} on {platform:?}: the schema says {default}, the server does otherwise");
                    assert!(omitted.is_ok(), "{method} on {platform:?}: {omitted:?}");
                    checked.push(format!("{method}.{name}"));
                }
            }
        }
        assert!(unread.is_empty(), "add a reader to `parsed` for these defaults: {unread:?}");
        // Off macOS the iOS readers are skipped, so fewer defaults are reachable.
        assert!(checked.len() >= if cfg!(target_os = "macos") { 8 } else { 4 }, "{checked:?}");
        // The check can fail: a value that isn't the default parses differently.
        let other = |method: &str, p: Value| {
            let base = parsed(method, Platform::Android, &json!({})).expect("reader");
            assert_ne!(base, parsed(method, Platform::Android, &p).expect("reader"), "{method} {p}");
        };
        other("boot", json!({"audio": true}));
        other("contrast_check", json!({"settle_ms": 10}));
        // `profile` has no default: leaving it out applies none.
        let boot = schema("boot");
        assert_eq!(
            (boot["properties"]["profile"].get("default"), &boot["properties"]["profile"]["enum"]),
            (None, &json!(["slim", "automobile"]))
        );
        #[cfg(target_os = "macos")]
        assert_ne!(
            parsed("boot", Platform::Ios, &json!({})),
            parsed("boot", Platform::Ios, &json!({"profile": "slim"})),
            "boot without a profile applies none"
        );
    }

    #[test]
    fn every_method_has_a_schema_and_every_parameter_a_type() {
        let mut untyped = Vec::new();
        for (method, ..) in METHODS {
            let s = schema(method);
            assert_eq!(s["type"], "object", "{method}");
            for (name, prop) in s["properties"].as_object().expect("properties") {
                // Choices and ranges type themselves; a parameter with neither needs a line in
                // `param_type` so agents see what to send.
                if prop.get("type").is_none()
                    && prop.get("enum").is_none()
                    && !matches!(name.as_str(), "value" | "size" | "option" | "area_id")
                {
                    untyped.push(format!("{method}.{name}"));
                }
            }
        }
        assert!(untyped.is_empty(), "add these parameters to `param_type` in schema.rs: {untyped:?}");
        assert_eq!(input_schema("nope"), None);
    }
}
