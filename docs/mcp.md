# MCP server

`simee mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server on stdin and
stdout (or, with `--http`, on MCP's Streamable HTTP transport), so an agent can do everything simee can do: create, boot and drive iOS and Android devices,
look at their screens, read their logs, and watch them change.

| MCP feature | What simee gives it |
| --- | --- |
| Tools | One per method in `sim-api`'s table, generated from it, and `device_view`, with output schemas and annotations, in toolsets a client picks (`core` by default) |
| Resources | Devices, runtimes, form factors, camera sources, each device's info, screen, screenshot, apps, logs and processes, and an app's preferences by template |
| Subscriptions | Change notifications for those resources and for the resource list, throttled by kind, by re-reading them only while subscribed |
| Prompts | Common workflows (boot and install, reproduce a bug, audit contrast, find slowness, test across form factors) that name the tools to call and their toolsets |
| Tasks | The tools listed under [Tasks](#tasks), as pollable, cancellable tasks |
| App | `device_view`: a device's screen with tap, swipe, type and button controls, in the conversation |
| Safety | Confirmations for destructive tools, a per-client device and toolset policy, a read-only mode, host admission for boots and an audit log ([mcp-safety.md](mcp-safety.md)) |

The default transport is stdio: nothing on the network can reach it. `simee mcp --http` serves the
same server over HTTP for agents in other processes, containers or machines ([Over HTTP](#over-http)).
The server runs in its user account, with the same reach as `simee` itself.

## Set it up

One command per client writes simee into the client's own config file, keeping everything else in
it ([mcp-clients.md](mcp-clients.md) has each client's file, the options and the snippets):

```bash
simee mcp install claude-code       # Claude Code starts `simee mcp` (stdio)
simee mcp install claude-desktop    # Claude Desktop, the same
simee mcp install cursor            # also: vscode, windsurf, codex, gemini
simee mcp install claude-code --http   # or connect to a running `simee mcp --http`, with its bearer token
```

Restart the client afterwards. The entry names this binary by its absolute path, since GUI clients
don't start with your shell's `PATH`. The SDK and AVD home come from the environment
(`ANDROID_HOME`, `ANDROID_AVD_HOME`), as for the CLI; pin them with `--env KEY=VALUE`.

Which transport: stdio, the default, needs nothing running and nothing on the network can reach
it; each client starts its own server. HTTP is for a client in another process, container or
machine, or several clients sharing one server; it needs the server running and a bearer token
([Over HTTP](#over-http)). Which tools: `--toolsets` ([Toolsets](#toolsets)). What to restrict:
[mcp-safety.md](mcp-safety.md).

What the server keeps on disk (its audit log, the HTTP token and a development certificate) lives
in simee's state directory: `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on macOS
and `$XDG_STATE_HOME/simee` or `~/.local/state/simee` elsewhere. `SIMEE_MCP_AUDIT_DIR` moves only
the audit log; `--audit-log PATH` comes before both ([mcp-safety.md](mcp-safety.md#the-audit-log)).
A test or smoke run sets `SIMEE_STATE_DIR` (or `SIMEE_MCP_AUDIT_DIR`, or passes `--no-audit-log`) so
its calls stay out of the user's own log.

To look at the protocol by hand, one line per message:

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}' | simee mcp
```

## Protocol

The server speaks the current revision, [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28):
stateless, with no handshake. Every request names its version and carries its client's capabilities
in `_meta` (`io.modelcontextprotocol/protocolVersion`, `io.modelcontextprotocol/clientCapabilities`);
`server/discover` returns what the server offers; results say `resultType`, and the list and read
results say how long they may be cached (`ttlMs`, `cacheScope`).

A client of an earlier revision (2025-11-25, 2025-06-18, 2025-03-26) opens with `initialize` and is
served in that shape: no `_meta`, results without `resultType` or cache hints, `structuredContent`
as an object, `resources/subscribe` for change notifications, and a long method blocks (with
`notifications/progress` if the request has a progress token) instead of becoming a task. The older
revisions' own experimental tasks (`tasks/result`, `tasks/list`) are not implemented.

A request that names a version the server doesn't speak gets -32022 with the `supported` list; a
current-revision request without `io.modelcontextprotocol/clientCapabilities` (an object, `{}` for
none) gets -32602. `initialize` answers with the version the client asked for when it is one of the
three, and otherwise with 2025-11-25, the newest of them.

Extensions: `io.modelcontextprotocol/tasks` is advertised by the server and used for a client that
declares it; `io.modelcontextprotocol/ui` (MCP Apps) is how the view reaches a host that renders
apps, and costs a host that doesn't nothing, since the view tool also answers with text.

Stdout carries protocol messages and nothing else; diagnostics go to stderr. The server exits when
stdin closes, after answering the requests it has in flight (waiting at most 10 s).

### Conformance

`crates/sim-mcp/tests/conformance.rs` pins the four revisions above and checks negotiation on both
transports: stdio served from a real OS pipe, Streamable HTTP from a loopback socket, against a stub
backend (no device). It covers `server/discover`'s version list, -32022 with the list for an
unknown version, -32602 for missing `_meta` fields, `initialize` agreeing on each older revision and
offering the newest for one it lacks (2024-11-05), output schemas only from 2025-06-18, the HTTP
headers below, and older revisions' sessions. CI runs it on its own in the `MCP conformance`
workflow (`.github/workflows/mcp-conformance.yml`) as well as in the test jobs:
`cargo test -p simee-mcp --test conformance`.

It is a Rust test, not a CI job driving an outside tool, because of what each tool checks
(researched 2026-11-29):

- The [MCP Inspector](https://github.com/modelcontextprotocol/inspector)'s CLI calls methods and
  prints results. Its own documentation calls it "deliberately not a conformance suite": it shows that
  one client can connect, not that negotiation follows the rules. It would also add Node and an npm
  dependency tree to CI, and its 2.x line needs Node 22.23.4 or later.
- The [official conformance suite](https://github.com/modelcontextprotocol/conformance) drives
  servers over HTTP only (it has no stdio mode). Most of its server scenarios expect fixture tools
  (`test_simple_text`, `test_prompt`, …) that a real server doesn't have. Its 2026-07-28 scenarios
  exist only in an untagged alpha (0.2.0-alpha.12; the stable 0.1.16 stops at 2025-11-25).
- The Rust test runs both transports and both eras with no new dependency, in a fraction of a
  second, on every host CI builds (Linux, macOS, Windows). It can assert exact codes and statuses,
  which the specification fixes. Its weakness is that it is written by the same people as the server.
  The Inspector checks below are the outside view for that.

Checked by hand with the official SDK's client, Inspector CLI 2.17.0 (2026-11-29, Linux):
`initialize`, `tools/call` and `resources/read` against `simee mcp` and `simee mcp --http` with a
bearer token, in both its `legacy` and `modern` protocol eras. Every call succeeded, and a wrong token
was refused. Running the official suite's fixture-free scenarios (`server-initialize`,
`server-stateless`, `http-header-validation`) in CI is worth revisiting once its 2026-07-28 support is
released.

### Why the protocol layer is hand-written

The official Rust SDK (`rmcp`, 3.11) implements this revision and its Tasks extension, and was
considered first. It is not used because of what it costs this workspace and what it gives back:

- It is async on `tokio`; everything here, from `sim-api`'s sessions to the display clients, is
  blocking and thread-per-connection, and an iOS session's service connection must stay on the
  thread that made it. Each call would cross `spawn_blocking` for nothing.
- Its dependency tree is 75 crates (`cargo tree -e normal`, with `default-features = false` and
  only `server` and `transport-io`) and an empty program that depends on it builds in 41 s on two jobs;
  the whole workspace's `Cargo.lock` has 140 packages. The hand-written layer adds none: `sim-mcp`
  uses `serde_json` and `sim-api` ([benchmarks](benchmarks.md#mcp-server)).
- The revision is small now that it is stateless: a request, a result, ten methods. The parts
  that need care (`_meta` handling, the task table, `subscriptions/listen` ordering) are
  specified closely, and the tests here check the shapes the specification gives. The SDK is
  moving fast (3.6 to 3.11 were released between 2026-10-20 and 2026-11-17), so depending on it
  means a dependency to keep bumping.

If the protocol surface grows past what is easy to keep right by hand (sampling, elicitation,
completions), moving this layer onto the SDK is the thing to revisit; the tools, resources and tasks
are written against a `Backend` trait and `serve` function, not against the transport.

## Tools

Every method in `sim-api`'s table is a tool of the same name with the same parameters; `simee call
help` lists them. A method added to the table is a tool in the next build, without touching this
crate:

- The description is written for an agent, from the same text `help` and [the API reference](api.md)
  show, so the two can't drift: the method's description from the table, then what it does to the
  device (read-only, sets a value, acts, caution, destructive: from the annotations below), that
  coordinates are device pixels where it takes them, whether it is slow (a task), whether it
  pages, `Platforms: Android, iOS.` (where it works), its parameter list as written there and its
  toolset.
- The input schema is generated from the parameter list (`sim_api::input_schema`): names, which are
  required, choices (`display?(main|carplay)`), ranges (`level(0-100)`), defaults
  (`settle_foreground?(true)`), which platform reads a parameter (`iOS: device_type`), and its unit
  from its name (`_ms` milliseconds, `_s` seconds, `_pct` percent; `x`/`y` device pixels on `tap`,
  `swipe`, `scroll` (and its `dx`/`dy`), `pinch` and `multi_touch` (and their distances and spacing), `touch`, `stylus`, `pointer` and `vision`). Choices on an optional parameter have no default unless
  one is written: leaving `profile?(slim|automobile)` out applies none (a quoted single value,
  `kind?("x")`, is the one value an optional parameter takes, likewise with no default). A test
  checks every advertised `default` against what the dispatchers do without the key (the options
  each parses the parameters into, with the key and without), so a default the server doesn't apply
  can't be advertised. A parameter's type comes from its name, in `crates/sim-api/src/schema.rs`; a
  test lists any name that doesn't have one yet. A tool that takes `bundle_id` on Android devices also
  advertises `package`, its Android alias (the package name; give one, not both), and `bundle_id`
  stays the required name.
  JSON Schema can't say "one of `ticks` or `delta`" without `anyOf` at the top, which tool
  clients refuse, so such a group's members are each optional and their descriptions say which they
  go with; `required` holds what every platform needs. A test checks the lists against the
  dispatchers: the Android dispatcher is driven on running fake devices (a method it refuses before
  reading parameters doesn't count as probed, and fails the test), and the iOS arms' own required
  reads are scanned from their source, since that backend only builds on macOS.
- The output schema says what the result is (`sim_api::output_schema`, from a line per method in
  `crates/sim-api/src/outputs.rs`, which a test checks against the results of fake Android devices
  and the listings), and every result carries it as `structuredContent` beside the JSON text. A
  method with nothing to report answers `ok` and `{}`. For the current revision `structuredContent`
  is the result as it is (an array for `devices`); for 2025-11-25 and 2025-06-18 it is an object,
  with anything else under `result`, and the output schema says the same. 2025-03-26 has no output
  schemas, so its clients get none.
- Annotations follow what the method does, from one table in `crates/sim-api/src/catalog.rs` that
  classifies every method (a test fails for one that isn't listed). Read-only means it changes
  nothing on the device or the host: listings, reads, screenshots. Settings are idempotent;
  `exec`, `launch`, `startup_time`, `push`, `notify`, `network_shape`, `network_mock`, `network_breakpoints`, `network_release`, `network_inspect`, `network_replay`, `cert_install`, `console`, `kill`, `fault`, `locale` (an Android language change restarts the framework), `export`, `app_export` and `app_import` (an app's files, signed-in state included, written to a host file or over what is on the device),
  `audio_capture_start`, `stream_start`, `stream_stop` and `network_har` (it replaces the file it writes) are marked destructive (they run code, reboot or restart
  things, change what the device trusts, write a file, or send the screen elsewhere), and so are
  `delete`, `erase`, `shutdown`, `rm`, `uninstall`, `terminate`, `clear_container`,
  `reset_keychain`, `cert_remove`, `write`, `defaults_write`, `prefs_write`, `prefs_delete`, `prefs_batch`, `db_exec`,
  `unlink`, `perf_baseline`, `perf_record_delete`, `mem_artifact_delete`, `perf_retention`, `recording_export`, `recording_delete`, `tooling_apply`, `tooling_rollback`, `tooling_cleanup`, `tooling_setup`, `reclaim` (`perf_retention`: a shorter retention deletes history). (A test checks both ways: this list names every tool whose `destructiveHint` is true, and every tool it names has the hint.) A call's arguments can raise it: `network_flows` is read-only, but with
  `reveal: true` (decrypted bodies and credential headers as sent) it isn't, so a read-only client
  is refused it and any other confirms it, as `network_har` does with `bodies: true` or `reveal: true` ([mcp-safety.md](mcp-safety.md)). `openWorldHint` is true for `open_url` (the device may fetch the URL
  from anywhere) and `stream_start` (it publishes to a WHIP server you name), `tooling_check` (it fetches Google's SDK manifests), `tooling_stage` (it downloads Google's archives) and `tooling_apply` (it fetches the renderer's archive when named). A method nobody has classified gets the specification's defaults (writes, may
  destroy), not a claim of safety.
- `processes`, `logs`, `connections`, `devices_usage` (its `devices`) and `recordings` (its `recordings`) page: with `limit` (1 to
  1000) the result is a page, `{items, next_cursor, total}` (a `logs` call with `stop_stream: true` pages `{stream_stopped, lines, next_cursor, total}` instead; `devices_usage` and `recordings` keep their shape, with
  their list cut to the page and `next_cursor` and `total` beside it); pass `next_cursor` back as
  `cursor` for the next page, until it is `null`. The pages after the first come from a snapshot
  of the first call's list, kept 10 minutes (4 at most, and 32 MiB of JSON in all: the oldest go first, and a first page that holds the whole list keeps none), so a process list or a log window doesn't
  shift between pages. Without `limit` or `cursor` the result is the whole list, as before.
- A failing method is a tool result with `isError: true` and its message, so the agent can correct
  itself; protocol errors are for unknown tools and malformed requests.
- `screenshot` returns an image block (and the size): a full-size PNG by default. Its description
  recommends `max_size: 1024` and `format: "jpeg"` for reading the screen, a small fraction of the
  PNG's bytes; the block's `mimeType` follows the format, and a resized image's structure adds
  `image_width` and `image_height` beside the screen's `width` and `height` (coordinates stay in
  the screen's units; docs/api.md "screenshot"). It doesn't take the API's `path`: writing a
  file anywhere on the host isn't something a read-only tool may do, so the schema leaves it out
  and a call that passes it gets a tool error. Other results are JSON as text and as
  `structuredContent`.
- `screenshot` and `contrast_check` take `simulate` (a color-vision deficiency or `blur`) and `severity`: the image, and for `contrast_check` the judgment, are of the screen as that viewer sees it, computed on the host (docs/api.md "screenshot").
- `contrast_check` is held to the same rule: no `path`, and each annotated PNG (one per appearance
  with `appearance: both`) is an image block, so the findings, a few lines of JSON, are the only
  text (each result's `image` is its place among the image blocks). It is marked as an action, not a read: with `appearance: both` it switches an iOS
  device's appearance and puts it back.

`device_view` is the one tool that is not an API method (see [the app](#the-device-view-app)).

### Toolsets

A hundred tools are more than most agents should choose from, so the server serves toolsets, named
in `SIMEE_MCP_TOOLSETS` (commas between names; `all` for every tool). Unset, it serves `core`. The lists
below are generated from the method table and `sim_api::catalog` (`cargo xtask docs`), one tool per line:

<!-- generated:toolsets -->
- `core` (the default)
  - `devices`
  - `boot`
  - `shutdown`
  - `info`
  - `screen`
  - `screenshot`
  - `tap`
  - `swipe`
  - `type`
  - `key`
  - `button`
  - `rotate`
  - `open_url`
  - `install`
  - `uninstall`
  - `launch`
  - `terminate`
  - `apps`
  - `logs`
  - `appearance`
  - `location`
  - `device_view`
- `lifecycle`
  - `form_factors`
  - `devices`
  - `runtimes`
  - `device_types`
  - `create`
  - `delete`
  - `boot`
  - `boot_many`
  - `park`
  - `unpark`
  - `admission_check`
  - `settle`
  - `profile`
  - `clone`
  - `golden_ensure`
  - `golden_list`
  - `rename`
  - `export`
  - `import`
  - `shutdown`
  - `erase`
  - `link`
  - `unlink`
  - `links`
  - `link_status`
  - `info`
- `apps`
  - `open_url`
  - `install`
  - `uninstall`
  - `launch`
  - `terminate`
  - `startup_time`
  - `apps`
  - `privacy`
  - `push`
- `input`
  - `tap`
  - `swipe`
  - `scroll`
  - `pinch`
  - `multi_touch`
  - `drag_path`
  - `drag_and_drop`
  - `touch`
  - `button`
  - `type`
  - `key`
  - `repair_input`
  - `clipboard_get`
  - `clipboard_set`
  - `biometric`
  - `sensor`
  - `shake`
  - `motion_trace`
  - `rotate`
  - `fold`
  - `xr`
  - `select`
  - `touchpad`
  - `stylus`
  - `rotary`
  - `watch_gesture`
  - `remote_swipe`
  - `pointer`
  - `vision`
- `observe`
  - `screen`
  - `safe_area`
  - `screenshot`
  - `thumbnail`
  - `wait_idle`
  - `frames`
  - `frame_stats`
  - `contrast_check`
  - `a11y_tree`
  - `a11y_element`
  - `logs`
  - `ui_updates`
  - `method_trace`
  - `profile_vm`
  - `observe`
  - `watch`
  - `device_view`
- `settings`
  - `appearance`
  - `location`
  - `location_route`
  - `status_bar`
  - `clear_status_bar`
  - `content_size`
  - `display_density`
  - `locale`
  - `add_media`
  - `increase_contrast`
  - `accessibility`
  - `accessibility_reset`
  - `dynamic_island`
  - `backlight`
  - `keyboard_language`
  - `hardware_keyboard`
  - `keyboard_layout`
  - `memory_warning`
  - `notify`
  - `fault`
  - `fault_state`
  - `environment`
  - `device_finish`
  - `battery`
  - `phone_call`
  - `sms`
  - `car_start`
  - `car_stop`
  - `vehicle`
  - `carplay`
- `debug`
  - `ca_debug`
  - `ca_debug_state`
  - `exec`
  - `processes`
  - `kill`
  - `connections`
  - `traffic`
  - `mem_leaks`
  - `mem_heap`
  - `mem_vmmap`
  - `mem_history`
  - `hang_watch`
  - `mem_meminfo`
  - `mem_alloc_sites`
  - `crash_reports`
  - `console`
  - `memory`
- `files`
  - `app_export`
  - `app_import`
  - `reset_keychain`
  - `containers`
  - `ls`
  - `read`
  - `write`
  - `rm`
  - `du`
  - `clear_container`
  - `defaults_read` (deprecated)
  - `defaults_write` (deprecated)
  - `db_list`
  - `db_tables`
  - `db_query`
  - `db_exec`
- `prefs`
  - `prefs_stores`
  - `prefs_read`
  - `prefs_write`
  - `prefs_delete`
  - `prefs_batch`
  - `prefs_watch`
- `network`
  - `network_shape`
  - `network_state`
  - `network_flows`
  - `network_mock`
  - `network_mocks`
  - `network_breakpoints`
  - `network_paused`
  - `network_release`
  - `network_har`
  - `network_replay`
  - `network_inspect`
  - `network_clear`
  - `port_reverse`
  - `inspect_ca`
  - `certs`
  - `cert_install`
  - `cert_remove`
  - `network_env`
  - `cellular`
- `audio`
  - `audio_state`
  - `audio_volume`
  - `audio_route`
  - `audio_capture_start`
  - `audio_capture_stop`
  - `audio_mute`
- `stream`
  - `stream_start`
  - `stream_status`
  - `stream_stop`
  - `streams`
- `camera`
  - `camera_sources`
  - `camera_link`
  - `camera_unlink`
  - `camera_links`
- `host`
  - `help`
  - `identity`
  - `host`
  - `devices_usage`
  - `tooling_inventory`
  - `tooling_check`
  - `tooling_stage`
  - `tooling_apply`
  - `tooling_rollback`
  - `tooling_cleanup`
  - `storage`
  - `reclaim`
  - `storage_mark`
  - `tooling_setup_plan`
  - `tooling_xcode`
  - `tooling_setup`
  - `tooling_policy`
  - `tooling_pin`
  - `scene_get`
  - `scene_set`
  - `scene_play`
  - `scene_describe`
  - `scene_render`
  - `scene_locate`
  - `scene_tap`
  - `farm_status`
  - `farm_ceiling`
- `perf`
  - `perf_series`
  - `perf_metrics`
  - `perf_records`
  - `perf_record`
  - `perf_record_open`
  - `perf_record_delete`
  - `mem_artifacts`
  - `mem_artifact`
  - `mem_artifact_delete`
  - `perf_retention`
  - `perf_check`
  - `perf_baseline`
  - `perf_baselines`
- `record`
  - `record_start`
  - `record_stop`
  - `record_status`
  - `record_mark`
  - `record_ring`
  - `record_save`
  - `recordings`
  - `recording`
  - `recording_events`
  - `recording_frame`
  - `recording_attach`
  - `recording_export`
  - `recording_delete`
- `all`: every tool
<!-- /generated -->

```json
{"mcpServers": {"simee": {"command": "simee", "args": ["mcp"], "env": {"SIMEE_MCP_TOOLSETS": "core,debug,prefs"}}}}
```

`type` pastes text the US keyboard lacks through the device's clipboard (emu's clipboard pipe and
KEYCODE_PASTE over adb on Android, the pasteboard and Cmd+V on iOS), which then holds that text unless
`restore_clipboard` is set (see `docs/api.md`). A `type` call takes at most 5,000 characters (Android
presses a key every 5 ms, so a call can run for tens of seconds) and is a task for a client with the tasks
extension. A `tools/call` with `sync: true` is answered inline instead (the device view's calls, which treat any result as done).

Every method is in one group (`sim_api::catalog::group`, a test fails for one that isn't), and
`core` is a list there too. `tools/list` holds what was picked; a call to a tool that isn't served
is refused (`-32602`) with the toolset that has it and the setting to add it, and never reaches the
API. An unknown toolset name stops `simee mcp` with the names there are. The default list is
pinned in `crates/sim-mcp/src/snapshots/tools-list-core.json` (`SIMEE_MCP_UPDATE_SNAPSHOT=1` rewrites
it), so a change to what most agents see shows up in review.

Not every method works on every device: the description of each says which platforms, and a call on
the wrong one fails with the platforms it works on. On a Linux host there are no iOS devices (and no
way to boot an Android one), so listings are empty or Android only.

The tools, with the platforms each works on (iOS-only methods fail on Android devices and the
reverse):

| Tools | Platforms |
| --- | --- |
| `help`, `identity`, `host`, `devices_usage`, `farm_status`, `farm_ceiling`, `scene_get`, `scene_set`, `scene_describe`, `scene_render`, `scene_locate`, `scene_tap`, `scene_play`, `form_factors`, `devices`, `runtimes`, `create`, `delete`, `boot`, `boot_many`, `admission_check`, `clone`, `shutdown`, `screen`, `safe_area`, `screenshot`, `thumbnail`, `contrast_check`, `a11y_tree`, `a11y_element`, `tap`, `swipe`, `scroll`, `pinch`, `multi_touch`, `drag_path`, `drag_and_drop`, `touch`, `button`, `type`, `key`, `open_url`, `install`, `uninstall`, `launch`, `startup_time`, `terminate`, `apps`, `location`, `info`, `rotate`, `rotary`, `stylus`, `processes`, `kill`, `exec`, `logs`, `crash_reports`, `settle`, `profile`, `device_types`, `device_view` | Android, iOS |
| `location_route` | Android, iOS (a GPX or KML route, or points, played as timed location updates at a speed or by the route's own timestamps: iOS through `location`, Android through the console's `geo fix` with altitude and speed; the route plays in the server after `start` returns, and `pause`, `resume`, `stop` and `status` reach it by device; `wait: true` plays it in the call) |
| `motion_trace` | Android (the console's motion sensors recorded over time, or a recorded trace or CSV replayed at its times over one console session, at most 60 s, and the sensors put back; iOS has no motion-sensor injection) |
| `console`, `xr`, `vehicle`, `touchpad`, `select` | Android |
| `fold` | Android, iOS (iOS: the iPhone Duo, through SpringBoard's display tool: a sweep with the real device's hand-fold timing and continuous profile by default, or `motion: "hand"` to replay SpringBoard's hand recording; or `continuous: true` with `angle`, through the runtime's hinge relay as Xcode's slider, returning at once) |
| `battery`, `cellular`, `phone_call`, `sms`, `sensor`, `shake` | Android (the emulator console's `power`, `gsm`, `sms send` and `sensor`, typed and read back; a shake swings the accelerometer and restores it) |
| `memory` | Android (emu's console `memory`: the emulator's host RSS, how much of it is guest RAM and, with `-balloon`, the balloon's size and target and the guest's free memory; a target sizes the balloon) |
| `export`, `import` | Android, iOS (Android: an AVD's simee disks; iOS: a simulator's data directory, without its caches; `import` follows the bundle's platform) |
| `app_export`, `app_import` | Android, iOS (one app as a bundle: Android: its APKs and its data directory as tar with owner and mode, over `run-as` or root; iOS: its bundle, data and group containers; `app_import` takes a bundle of the device's own platform) |
| `car_start`, `car_stop` | Android (Android Auto: Google's Desktop Head Unit against the phone, then `display: "car"` on `screenshot`, `tap` and `swipe`, and `vehicle` for speed, gear, night and parking-brake; see [research/car-pairing.md](research/car-pairing.md)) |
| `stream_start`, `stream_status`, `stream_stop`, `streams` | Android, iOS (macOS: VideoToolbox, both platforms; Linux: Android only, in a build with `--features openh264`) |
| `record_start`, `record_stop`, `record_status`, `record_mark`, `record_ring`, `record_save`, `recordings`, `recording`, `recording_events`, `recording_frame`, `recording_attach`, `recording_export`, `recording_delete` | Android, iOS (a recording of the screen: H.264 in 2 s fMP4 segments with a manifest, in a directory per recording under the performance store's; macOS: VideoToolbox, both platforms; Linux: Android only, in a build with `--features openh264`. It shares the device's one encode with a stream. `record_start` returns once the first segment's init is written and answers a `lease_token`: only `record_status` with it renews the lease, and a status by device or without the token never does. A recording lives in its device's recorder owner (the first process to record the device: the MCP server when no other does, so it then ends with the server or its lease); `recording_delete` always confirms. `record_ring` keeps a device's last seconds in memory in the MCP server (a task while it waits for the first frame; nothing arms one implicitly; it ends with the server) and `record_save` writes them as a new recording. `recording_events` pages a track's rows, redacted unless `reveal: true`, which confirms and a read-only client is refused; `recording_frame` returns the screen at a time as an image, as `screenshot` does (no `path`: a client can't make it write a file). `recording_export` writes a recording as a HAR file, a Perfetto trace, an AutoMobile plan, its video trimmed as a WebM or a redacted bundle of the whole recording (a tar archive; its video unredacted) (`replace: false` refuses a file already at `path` instead of replacing it; a task; `reveal: true` confirms and a read-only client is refused it). Not in `core`: add the `record` toolset. See [api.md](api.md#recordings-record_-recordings-recording-recording_delete)) |
| `frames`, `frame_stats` | Android, iOS (`frames`: the host-side frame monitor, emu's on Android, the frame callback on iOS; `frame_stats`: Android's `dumpsys gfxinfo`, iOS's Core Animation commit signposts from the device's log, docs/research/ios-app-frames.md) |
| `network_inspect`, `network_flows`, `network_har`, `network_replay` | Android, iOS (HTTPS inspection, in a default build (the `inspect` feature): the device trusts the host's simee CA while it is on; iOS through its keychain, Android through its system, APEX and user CA stores on a google_apis image (Chrome reads only the user store), or with `trust: "manual"` a CA the person installs on a Play Store image (refused without it, except on an AVD simee's emu runs, which takes the CA through emu's system image at each boot, no root, `trust: "image"`; `trust: "manual"` is refused on an image with root), with the guest's HTTP proxy at the host. Android lists flows only while inspecting. `network_flows` redacts credential headers and leaves bodies out unless `reveal: true`, which a read-only client is refused and any other confirms; `network_inspect` and `network_replay` (it sends a captured request again through the device's proxy) always confirm; `network_har` writes a HAR 1.2 file, without bodies or credentials unless `bodies: true` or `reveal: true`, either of which confirms) |
| `network_mock`, `network_mocks` | Android, iOS (mock rules in the inspecting proxy (#708): answer, delay or rewrite requests that match by method, host, path, query and headers, over HTTP/1.1 and HTTP/2; each flow a rule decided carries `mocked`. They act on what `network_inspect` decrypts or watches; `network_mock` is destructive, like `network_shape` (it changes what apps receive, and `body_file`s and a rules `file` are read from the host: regular files only, at most 16 MiB), and `network_mocks` reads ([api.md](api.md) "Mock rules")) |
| `network_breakpoints`, `network_paused`, `network_release` | Android, iOS (breakpoints in the inspecting proxy (#709): a request, or its response, a rule matches is held until `network_release` lets it go, edited or as it was, or its `timeout_ms` (30 s by default, 120 s at most) runs out; over HTTP/1.1 and HTTP/2, on what `network_inspect` decrypts or watches. `network_breakpoints` and `network_release` are destructive, like `network_mock` (they pause traffic and change what the app receives); `network_paused` reads, with credential headers redacted; a flow a breakpoint held carries `breakpoint` ([api.md](api.md) "Breakpoints")) |
| `certs`, `cert_install`, `cert_remove` | Android, iOS (the device's trusted CAs, system and user, and whether it trusts the host's simee inspection CA. Android: the system store apps read and, with root (a google_apis image), the user store; `cert_install` puts a CA in the system store until reboot or in the user store. iOS: the trust store's added roots and the runtime's own; `cert_install` through `simctl keychain add-root-cert` on a booted device. `cert_remove` takes away only what was added; both always confirm, and a read-only client is refused them) |
| `environment` | Android, iOS (the environment the desktop's 3D view lights the device with, saved per device in simee's state directory, which the desktop reads; it changes how the device is drawn and never its frames; see [desktop.md](desktop.md#environment-effects)) |
| `device_finish` | Android, iOS (the case color the desktop's 3D view draws the device in, saved per device in simee's state directory, which the desktop reads; it changes how the device is drawn and never its frames; see [desktop.md](desktop.md#case-color-and-environment-picker-1471)) |
| `camera_sources` | Android, iOS (the host's cameras and the synthetic sources; needs no device) |
| `inspect_ca` | Android, iOS (the host's simee inspection CA and the devices given it, read from simee's state directory; needs no device) |
| `camera_link`, `camera_unlink`, `camera_links` | Android, iOS (iOS: device-wide shim injection, needs `simee serve`; see [camera.md](camera.md)) |
| `audio_state`, `audio_volume`, `audio_mute` | Android, iOS (Android: the guest's media stream, over adb; a mute before API 35 sets the volume to 0 and the unmute restores it; API 34's volume is set as root, so a Play Store API 34 image can't change it) |
| `audio_capture_start`, `audio_capture_stop` | Android, iOS (Android: emu's playback tap writes the PCM the guest plays to a WAV, one capture per device, simee's emu only; its id names the AVD, so the stop needs no device; the stop adds `peak_hz`, the strongest tone, and `mute` is iOS's) |
| `prefs_stores`, `prefs_read`, `prefs_write`, `prefs_delete`, `prefs_batch`, `prefs_watch` | Android, iOS (Android: an app's SharedPreferences and DataStore files over adb, `run-as` for a debuggable app or root, a write stops the running app (every process of it) first; iOS: its domain and app-group suites; see [api.md](api.md#app-preferences-prefs_)) |
| `observe`, `watch` | Android, iOS (the whole UI, every window with its accessibility tree, in wire format v1 ([observe.md](observe.md)). Android: simee's UiAutomation server, run with `app_process` and no APK, started by the first `observe` or `watch` and left running, holding the device's one UiAutomation connection, until `sim_android::ui`'s `ui_stop` or a reboot ends it (no tool stops it yet); `watch` is a cursor long poll that runs as a task. Both are read-only, except `watch` with `stop: true`, a set (it ends the feed every caller shares). iOS: not yet, both answer `unsupported` until its reader (#2118) lands) |
| `db_list`, `db_tables`, `db_query`, `db_exec` | Android, iOS (an app's SQLite databases through the platform's own `sqlite3 -json`: the host's on iOS, in the app's data and app-group containers; the guest's on Android, as the app through `run-as`, so a debuggable build on an API 34 or later image. `db_query` and `db_tables` are read-only, live through SQLite's own locking or with `snapshot: true` from a consistent copy of the database and its WAL, at most `limit` rows; `db_exec` writes beside the running app (Android: `stop_app: true` stops it first) and is marked destructive, so a read-only client is refused it; see [api.md](api.md#app-databases-db_)) |
| `connections`, `traffic`, `network_shape`, `network_state`, `network_clear` | Android, iOS (Android: the emulator console's `network speed` and `network delay`, simee's `network loss` (not on the stock emulator; `loss_pct` is the percent of packets dropped in each direction, where on iOS it is the percent of new connections that time out), airplane mode for offline, and the guest's socket tables and per-uid counters over adb; rules, proxy and inject are iOS's) |
| `port_reverse` | Android (`adb reverse` mappings from a device port to a host port, kept per AVD in its `simee/` directory so a boot through simee makes them again; iOS has none: a simulator shares the Mac's network) |
| `fault`, `fault_state` | Android (fault injection over adb's shell: Doze, an app's standby bucket or inactive flag, battery saver, data saver, a thermal status, always-finish, a filled `/data`, `am send-trim-memory` and `am kill`, and a reset that clears every condition; what simee set per app is kept in the AVD's `simee/fault.json`; iOS has none) |
| `erase`, `status_bar`, `clear_status_bar`, `increase_contrast`, `hardware_keyboard`, `memory_warning` | Android, iOS (Android: SystemUI's demo mode, settings and `am send-trim-memory` over adb; `erase` on the AVD's disks) |
| `containers`, `ls`, `read`, `write`, `rm`, `du`, `clear_container` | Android, iOS (Android: in an app's container, through `run-as` for a debuggable app, root otherwise; `adb root` only with `root: true`, `pm clear` only with `pm_clear: true`) |
| `push`, `notify`, `biometric` | Android, iOS (Android: an FCM message to the app's Firebase receiver, sent as root; an `am broadcast`; the fingerprint sensor through the console's `finger touch`. `reset_keychain` has no Android counterpart; see [android-notify-biometric.md](research/android-notify-biometric.md)) |
| `wait_idle`, `dynamic_island`, `backlight`, `keyboard_language`, `keyboard_layout`, `ca_debug`, `ca_debug_state`, `reset_keychain`, `defaults_read`, `defaults_write`, `network_env`, `audio_route`, `watch_gesture`, `remote_swipe`, `pointer`, `vision`, `carplay` | iOS |
| `appearance`, `privacy`, `content_size` | Android, iOS (Android over adb, each reading back what it set: `cmd uimode night` (`mode` light or dark, and `auto` on Android); `pm grant|revoke` of the permissions an iOS service maps to, or for an app that targets an API before 23 their app-ops; `settings put system font_scale`, with `size: "reset"` on Android only; see [api.md](api.md#android-settings)) |
| `accessibility`, `accessibility_reset` | Android, iOS (the display and text accommodations by one set of field names, each change read back; every field answers `supported`, `needs_relaunch` and `rendered_in_captures`: on Android `settings put` over adb, where invert, color filter and extra dim are applied by the system but not drawn in the emulator's captures; on iOS only `invert` (`InvertColorsEnabled`), the rest unavailable with a reason; see [api.md](api.md#accessibility)) |
| `display_density` | Android (`wm density` and `wm size`: override, read, or `reset: true` to put both back; iOS has none: a simulator's screen is its device type's) |
| `clipboard_get`, `clipboard_set` | Android, iOS (the clipboard's plain text, exact: iOS through `simctl pbpaste` and `pbcopy`, a set read back; Android through emu's clipboard pipe on its console, no adb, a set waiting for the guest to take it; a device the stock emulator runs is refused) |
| `locale` | Android, iOS (the device's languages, region format, one app's languages, time zone and forced right-to-left, each set, read back and reset: iOS through the device's own `defaults` and `launchctl`, apps relaunching to pick each up; Android over adb, the device's locales applied by a framework restart only when they aren't already in force, its cost in `restart_ms`; see [api.md](api.md)) |
| `add_media` | Android, iOS (photos and videos from absolute host paths into the device's library, each checked on the host first: iOS through `simctl addmedia`; Android through `adb push` to `/sdcard/DCIM/<album>` under names that replace nothing, a media scan, and the media store read until it lists each file; a task; see [api.md](api.md)) |
| `link`, `unlink`, `links`, `link_status` | Android, iOS (watch-phone: CoreSimulator's device pairs, iOS; headset-phone: on the host network on iOS, `net-forward` on Android; Wear OS watch-phone: `adb-forward`, saved in both AVDs and rebuilt on boot, see [design/device-links.md](design/device-links.md)) |
| `boot` with `companions` | Android, iOS (also boots the devices it is linked to, the phone first, each as `boot`, the group admitted as one with refuse or wait (all or none); the result's `companions` lists each with `booted` or its `error`, and a client limited to some devices is refused unless every linked device is allowed; and a companion that fails doesn't fail the call; it is the same task as `boot`) |
| `perf_series`, `perf_metrics`, `perf_records`, `perf_record`, `perf_record_open`, `perf_record_delete`, `perf_retention`, `mem_artifacts`, `mem_artifact`, `mem_artifact_delete` | Android, iOS (`mem_artifact*` are the memory tools' kept heap dumps and reports: `mem_artifact_delete` always confirms; the performance store in `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows), by device id: history outlives a device; `perf_record_open` opens the artifact on the host running the server; `perf_record_delete` and `perf_retention` always confirm, as `perf_retention` deletes what a shorter retention drops; see [research/perf-store.md](research/perf-store.md)) |
| `perf_check`, `perf_baseline`, `perf_baselines` | Android, iOS (budgets and baselines over the same store, the same rules and verdicts on both platforms; a metric a platform doesn't record is `not_evaluated` with the reason; a failed check is kept as a `budget_breach` record; `perf_baseline` folds a window into an unexpired baseline of the same name at `weight`, and refuses one otherwise unless `replace: true` starts it over; see [api.md](api.md#budgets-and-regression-checks-perf_check) and [research/perf-budgets.md](research/perf-budgets.md)) |
| `mem_leaks`, `mem_heap`, `mem_vmmap` | Android, iOS (iOS: the host's memory tools on one app. Android: libmemunreachable's scan, the class histogram of an `am dumpheap` hprof, and `/proc/<pid>/smaps` by kind of mapping, as root; see [api.md](api.md#memory-tools-mem_)) |
| `mem_meminfo` | Android (`dumpsys meminfo`: categories and object counts, any app, no root) |
| `mem_alloc_sites` | Android (malloc_debug's `backtrace` heap dump, `am dumpheap -n`: live native allocations by stack, for an app launched with `malloc_stack_logging`; Android's counterpart to the iOS-only `mem_history`, by site rather than by address) |
| `ui_updates` | Android, iOS (which views or composables re-ran over a window. iOS, SwiftUI: source `trace`, the app's own graph trace when launched with `ui_trace`, or `instruments`, xctrace's SwiftUI template. Android, Compose: source `inspector`, simee's agent in a debuggable app, or `trace`, the runtime's own trace sections in a Perfetto capture of any app; see [api.md](api.md#ui-updates-ui_updates)) |
| `method_trace` | Android (ART method tracing of a debuggable or shell-profileable app for up to 8 s: exact call counts and wall time per method and per composable; see [api.md](api.md#method-trace-method_trace)) |
| `tooling_inventory` | Android, iOS (the host's SDK packages, simee's renderer, AVD homes, orphan `.avd` directories and goldens; on macOS the Xcodes, simulator runtimes with their devices, every known device set, and SDKs paired with a runtime build that isn't installed; with sizes, references and in-use state; read-only; [#865](https://github.com/kaeawc/simee/issues/865), design in [#834](https://github.com/kaeawc/simee/issues/834)) |
| `tooling_check` | Android, iOS (newer revisions of the installed system images, platform-tools and renderer against Google's SDK manifests, per install channel, never a downgrade; on macOS each Xcode and runtime against what `xcodes` lists, and each SDK's runtime pairing; read-only, `openWorldHint` since it fetches manifests and xcodes' lists; see [api.md](api.md))|
| `tooling_policy`, `tooling_pin` | Android (the approval policy for tooling updates and cleanup, `ask`, `auto` or `never` per class, with the lock file that makes `auto` possible, and the pins that hold a package back; a call with no parameters only reads; anything that may loosen it (a class set to `auto` or `ask`, a window, a lock file, an unpin) asks for confirmation, and a read-only client can set nothing; [#863](https://github.com/kaeawc/simee/issues/863), design in [#834](https://github.com/kaeawc/simee/issues/834)) |
| `tooling_stage`, `tooling_apply`, `tooling_rollback` | Android, and iOS for `tooling_stage` and `tooling_apply` (download and unpack a package update beside the SDK; switch a stage in, keeping the replaced copy as the one rollback copy; restore it. On macOS they also download a simulator runtime build with `xcodebuild -downloadPlatform` and add it with `simctl runtime add --move`, never beside a booted device's runtime of the same OS and version, [#867](https://github.com/kaeawc/simee/issues/867). Each goes through the tooling policy and confirms every time; a switch is refused while a running device uses the package, or waits with `when: idle`; never a downgrade except a rollback; tasks, so they report progress and can be canceled; [#862](https://github.com/kaeawc/simee/issues/862), design in [#834](https://github.com/kaeawc/simee/issues/834)) |
| `tooling_cleanup` | Android, iOS (a dry-run-first cleanup of the SDK, or with `platform: ios` of simulator disk: caches of devices that aren't running and runtimes no device or Xcode needs: the plan with a `plan_token` reads and changes nothing; `dry_run: false` with that token deletes only what the reviewed plan named, after a fresh plan agrees, each item checked again right before it is touched. Unused system images, old renderer revisions, rollback copies past 7 days, partial downloads, goldens of a missing image; `compact` punches holes in idle images and loses nothing. AVDs only by name in `devices`, or `all_devices` with `confirm_all_devices`; a task; [#864](https://github.com/kaeawc/simee/issues/864), design in [#834](https://github.com/kaeawc/simee/issues/834)) |
| `storage` | Android, iOS (what devices, system images, simulator runtimes, goldens, recordings and caches take on disk, largest first, with last use, what uses each, whether it is kept, linked or a broken AVD stub, totals by kind and one-click `reclaim` suggestions; reads only; a task; [#1495](https://github.com/kaeawc/simee/issues/1495), [docs/storage.md](storage.md)) |
| `reclaim` | Android, iOS (frees disk by a rule (`unused_days`, `orphaned`, `broken`, `created_by`) or named `items`: the default dry run is the plan with a `plan_token` and reads only; `dry_run: false` with the token deletes what the reviewed plan selected, never a running, kept or linked device or anything in use, and confirms first, naming how many items, their size and the first few; a task; [#1495](https://github.com/kaeawc/simee/issues/1495)) |
| `storage_mark` | Android, iOS (marks items kept, out of every `reclaim`, or tags who created them (`created_by: test`); an id `storage` doesn't list is refused; [#1495](https://github.com/kaeawc/simee/issues/1495)) |
| `tooling_setup_plan`, `tooling_setup` | iOS (guided Apple setup on macOS with the user's own tools, nothing bundled: the plan reads what is there (Homebrew, xcodes, aria2, each Xcode's license and first-launch state, paired runtimes, `xcode-select`) and lists the exact commands and every license they accept; `tooling_setup` runs that plan only with its `plan_token`, the one consent for all of it, and always asks the user first. A sudo password or an Apple ID sign-in stops the run and names the command for the user's terminal; a task; [#1357](https://github.com/kaeawc/simee/issues/1357)) |
| `tooling_xcode` | iOS (which Xcode simee uses and simee's own pin for it, saved in the state directory and exported as `DEVELOPER_DIR` to simee's children: no `sudo`, no `xcode-select` change; a call with no parameters only reads; a pin or unpin is a setting, so a read-only client can't make it; [#866](https://github.com/kaeawc/simee/issues/866), design in [#834](https://github.com/kaeawc/simee/issues/834)) |
| `hang_watch` | iOS (Android's ANRs are in `crash_reports`, with the blocking stack) |
| `mem_history` | iOS (Android records allocation stacks or addresses, never both: see [research/android-memory-tools.md](research/android-memory-tools.md)) |
| `repair_input` | iOS (brings back the HID path simee's input uses after Xcode 27 switched the device's input to `dtuhidd`: clears and posts `com.apple.coredevice.dtuhidd.active`, restarts `backboardd` and waits for SpringBoard, about 10 s, as a task; while the flag is set iOS input tools but `button` fail with an error naming `dtuhidd`, and `repair: true` on one repairs first (that call then takes 10 to 45 s inline: only `type` runs as a task), refusing anyway if the flag is set again at once; see [ios-versions.md](ios-versions.md#dtuhidd-input-switch-xcode-27)) |
| `park`, `unpark` | iOS (a settled spare's processes stopped with SIGSTOP, never its `launchd_sim`, and continued; a device tool that needs the device running unparks it first and says `unparked: true`, `info`, `screen` and `screenshot` answer with `parked: true` (`processes` answers as usual), and resources, subscriptions and the server's own lookups never unpark; see docs/api.md "Parking") |

A test keeps this page honest: it fails if a tool isn't named here.

## Resources

| URI | Contents |
| --- | --- |
| `simee://devices` | Every device on both platforms, with its state (JSON) |
| `simee://runtimes` | iOS runtimes and Android system images |
| `simee://device-types` | iOS device types |
| `simee://form-factors` | The form-factor matrix, with inputs or why one is unsupported |
| `simee://camera/sources` | Every source a device camera can link to, and the host's camera permission (`camera_sources`) |
| `simee://links` | Every device link with its kind, members and state, derived when read (`links`) |
| `simee://devices/{device}/links` | The links the device is in (`links` with `device`); a subscription says when one goes `active`, `pending` or `broken` |
| `simee://devices/{device}` | The device's info (`info`): identity, form factor, sub-platform, profile, paths |
| `simee://devices/{device}/screen` | The screen now, a PNG shrunk so its longest side is at most 1024 px (a 1206×2622 iPhone is 402×874): what an agent reads (a booted device) |
| `simee://devices/{device}/screenshot` | The screen now, a PNG at the device's own size (a booted device) |
| `simee://devices/{device}/logs` | The newest 200 lines of the last 5 seconds of the unified log (`text/plain`; iOS) |
| `simee://devices/{device}/network` | The requests the device's proxy has logged, as `network_flows` lists them by default: no bodies, credential headers redacted (a booted device; iOS and Android; needs the `network_flows` tool's toolset) |
| `simee://devices/{device}/apps` | Installed bundle ids (iOS) |
| `simee://devices/{device}/processes` | The device's processes with CPU and memory (`processes`; iOS) |
| `simee://devices/{device}/prefs/{bundle_id}` | Every key of an app's preference stores, typed (`prefs_read`, read fresh); a subscription follows the app's change feed (`prefs_watch`) |
| `simee://devices/{device}/prefs/{bundle_id}/{store}` | One preference store of an app (a `store` id from `prefs_stores`); a subscription follows its change feed. Write and delete keys with the `prefs_write`, `prefs_delete` and `prefs_batch` tools |
| `simee://devices/{device}/db/{bundle_id}/{path}{?sql,limit}` | One read-only query of an app's SQLite database (`db_query`, its answer as JSON with its change `token`): `{path}` as `db_list` lists it, `sql` the query (the database's tables and views when left out), `limit` its rows; a subscription polls the database's change token and re-runs the query only after the app commits (iOS and Android; needs the `files` toolset) |
| `ui://simee/device` | The device view's page (`text/html;profile=mcp-app`) |

A resource read never unparks a parked simulator (#653): nobody asked for it, and a subscription
reads every second or two. Info, screen, screenshot and processes are read from the host as it
is; logs, apps and preferences fail saying the device is parked (call the tool, or `unpark`).

`{device}` is a UDID or an AVD name; `{bundle_id}` and `{store}` are as the `prefs_*` tools take
them. Each is percent-encoded as one path segment. A database's `{path}` is too
(`data%2Fuser%2F0%2Fcom.example%2Fdatabases%2Fnotes.db`; its own `/` segments are read as the
same resource), and its `sql` is percent-encoded in the query string, where `+` is a plus sign,
not a space. `simee://device/{device}…` is read as
`simee://devices/{device}…`, and a subscription is announced under the spelling the client gave.
A resource is served only when the server serves the tool it reads through (`processes` is the
`debug` toolset's, `prefs_read` the `prefs` toolset's, `runtimes`, `device_types` and
`form_factors` the `lifecycle` toolset's, `links` (both link resources) the `lifecycle`
toolset's, `camera_sources` the `camera` toolset's, `db_query` the `files` toolset's): a client of the
default `core` server can't read, list, template or subscribe to them, and a read says which
toolset has it. `resources/list` includes each device's resources that apply to it (screens for a booted device,
logs and processes for a booted iOS one, apps for an iOS one), and `resources/templates/list` all
eleven templates. Preferences and database queries are templates only, since every app has some. Android has no log or
process resource (its console is the `console` tool) and no preferences yet (they answer as
not found, like the tools' "not yet available"). A device that doesn't exist is the
specification's "resource not found" (`-32602` for the current revision, `-32002` for the earlier
ones); one that isn't running is an internal error that says so.

`screen` is the one to subscribe to. A client that wants the device's own pixels reads
`screenshot`, the `screenshot` tool's answer unchanged. Neither takes a size.

**Subscriptions.** The API has nothing to subscribe to, so a subscription re-reads: while a client
is subscribed (`subscriptions/listen` with `resourceSubscriptions`, or `resources/subscribe` for an
older client), a watcher re-reads each subscribed resource at that kind's pace and sends
`notifications/resources/updated` when it differs from the last read. The pace is also the most
often it can be announced, so a burst of changes is one notification, and the client reads the
state at that moment:

| Resource | Re-read every | Counts as a change |
| --- | --- | --- |
| `screen`, `screenshot` | 1 s (`SIMEE_MCP_SCREEN_FPS`, above 0 and up to 30 frames a second) | The device's frame differs; an unchanged frame isn't shrunk or sent |
| `logs` | 1 s, through the device's log stream (the first read starts it; later reads spawn no `log show`) | A new newest line: lines aging out of the window say nothing, and a burst is one notification |
| `network` | 1 s | A request was logged (the newest `seq` moves, or a request's `proxy_id` is not the one you last saw: a proxy restart, which asks you to read from 0); the log aging out says nothing, and a burst is one notification. Read `network_flows` with `since` (the last `seq` seen) for what is new, `seq` for one request |
| `processes` | 2 s | A process starts or exits (its pid and path); CPU and memory moving don't count |
| `devices` and the resource list (`resourcesListChanged`, a server that serves `devices`) | 1 s | A device appears, disappears, or starts or stops running (`notifications/resources/list_changed`) |
| `prefs` (an app's stores, or one) | 1 s, a poll of the app's change feed (`prefs_watch`, which reads nothing on the device); 2 s re-reads when there is no feed | A key changed (the feed lists a change, or dropped some, or restarted); with no feed, the bytes differ |
| `db` (a query of an app's database) | 1 s, `db_query` with `if_changed` (a few `stat`s on the device, no `sqlite3`, while the database's files are unchanged) | The query's columns and rows differ once a commit moved the token; a commit that leaves them alone (another table) says nothing |
| Everything else (`info`, `apps`, the catalogues) | 2 s | The bytes differ |

**Proxy restarts.** `network` is read by request number, and the numbers begin again when the
proxy restarts. Each flow `network_flows` lists carries a `proxy_id`, one value per proxy start,
and the feed's cursor keeps the `seq` and `proxy_id` of the newest request it saw. A restart that
logged anything (a flow from another `proxy_id`, however many it logged and however much of the
log it rolled) sends `notifications/resources/updated` with
`"_meta": {"simee/reset": true}` in its params (`_meta` is where every revision this server speaks
allows a notification to carry metadata, and its keys are prefixed): the client drops what it
holds of the feed and reads it again from the start. An ordinary new request has no `_meta`. A
cursor whose request merely aged out of the proxy's bounded log, or a long request that ended
after a later one began, is not a restart (the `proxy_id` is the same): it is an ordinary update.
A proxy that predates `proxy_id` is judged by the numbers alone.

**Preference feeds.** A subscribed `prefs` resource doesn't re-read the store: its first read
starts the app's change feed (`prefs_watch`, the feed the tool of that name polls, shared by every
reader in the server's process) and reads the store once, as the baseline, and after that each
second asks the feed, without waiting, whether a key changed since. A feed that dropped changes
before they were read, or started again (its cursor is gone), sends the update with
`"_meta": {"simee/reset": true}`: re-read the store. A feed that ended (the device stopped) is
started again at the next read, which re-reads the store and announces it if it differs. A store
whose feed can't be had (its platform has no feed yet, or the server runs its most feeds) is
re-read every 2 s instead. When a feed is lost after it told of a change (it ended, or a poll
failed), the store's re-read is a fresh baseline: it is announced with `simee/reset` whatever it
finds, since the client's copy may differ from the last read even when the store is back to it.
The last subscription to a store (counted across every connection to the server) stops its feed
when it unsubscribes or its connection ends (`prefs_watch` with `stop`), so a client that cycles
through many stores doesn't fill the server's 64 feeds. Subscriptions are counted by the feed,
so `booted` and the device's UDID naming one store are two holds on one feed. A `prefs_watch` tool
caller following the same feed then gets `"reset": true` and a new cursor at its next poll (a new
feed: re-read the store); only a caller waiting at the moment of the stop sees `"ended": true`.

**Database queries.** A subscribed `db` resource is polled through `db_query`'s change token
([api.md](api.md#app-databases-db_), "Changes"): its first read runs the query and keeps the
`token` it answers; after that each second asks `db_query` with `if_changed: <token>`, which reads
only the database's and its WAL's size, inode and modification time and the WAL's and the WAL
index's headers and answers `unchanged` while they are the same. When the app commits (a WAL append, a checkpoint, a WAL
restart) the poll runs the query and keeps the new token, and the update is sent only if the
query's columns and rows differ from the last read. The server keeps nothing but that token and a
hash of the rows per subscription; the API keeps nothing at all. A read that fails (the device
stopped, the database is gone) drops the token and counts as a state, so its return is announced.
On Android each poll is one `run-as` shell through adb, so the app must be a debuggable build.
A connection's database subscriptions are polled one after another (on Android one adb exec
each), so many on one connection stretch the round past a second.

What is already there when a subscription starts is its baseline: nothing is sent for it. A
subscription added to a connection that has others keeps their baselines. A resource that can't
be read (a device that isn't running) counts as a state, so booting a device announces its screen.

**Cost.** A connection with no subscriptions has no thread and makes no read: reading, listing
and listing templates are the calls they ask for and no more. A `subscriptions/listen` is one thread (and an older client's
subscriptions together another, per connection or HTTP session), reading what it watches one
resource after another, and sleeping until the next read is due: 1 wake-up a second for a screen,
the list, or both, and no CPU a test can see
([benchmarks.md](benchmarks.md#mcp-idle-subscription)). The reads themselves are what costs:
a subscribed screen is one `screenshot` a second (more at a higher `SIMEE_MCP_SCREEN_FPS`), and
a subscribed iOS `logs` keeps the device's log stream running for as long as someone reads it (it
stops after 5 idle minutes) and reads its last 5 seconds from it, so only the first 5 seconds of
a subscription (while the stream is younger than its window) run `log show` on the device. Each
read is one period after the last finished, so a slow screenshot lowers the rate instead of
piling up. The thread stops when the client cancels the listen (`notifications/cancelled`),
unsubscribes its last resource, or its connection ends (stdin closes; the HTTP session is deleted
or expires), and no notification follows.

Subscribing to `simee://device/{device}/…` and `simee://devices/{device}/…` is one read, announced
under each spelling. An older client (`initialize`) has no way to ask for `list_changed`, so it is
not offered it and the device list isn't read for it; `subscriptions/listen` is where
`resourcesListChanged` is. The server never changes its tool list, so it doesn't offer
`toolsListChanged`.

Over HTTP every stream of notifications queues at most 256 of them for a client that reads
slowly: a session's `GET` stream, and the response stream of a `POST` (a `subscriptions/listen`'s
notifications, a long call's progress). A queue keeps only the latest update for each resource
(and for the list, for the request's progress, and for each task's state), so a screen announced
30 times a second never pushes out a logs or prefs update queued behind it. Past 256 different
things the oldest notification is dropped (each is only "something changed"; the client reads the
state when it next looks), so a stalled client never holds up the watcher. Two messages are never
dropped or merged: a `subscriptions/listen`'s acknowledgement, which comes first, and a request's
response, which comes after the notifications queued before it.

## Prompts

`prompts/list` and `prompts/get` serve workflows an agent (or its user, from a prompt menu) can
start with a few arguments. Each prompt's text is one user message that names the tools to call, in
order, with their arguments, and the end state to reach, then a line saying which toolset has each
tool, whether this server serves them, and if not, the `SIMEE_MCP_TOOLSETS` value to restart it
with (the agent can't change it itself). The texts are kept short, since they land in the agent's
context.

| Prompt | Arguments | Tools, in order | End state |
| --- | --- | --- | --- |
| `boot-and-install` | `platform` (`ios` or `android`), `form_factor`, `app_path` | `devices`; if none, `form_factors`, `runtimes`, `device_types` (iOS), `create`; `boot` with `admission: "wait"`; `install`, `apps`, `launch`; `screenshot` | A booted device of that form factor running the app in front |
| `reproduce-bug` | `device?`, `steps`, `capture` (`logs`, `recording` or `both`) | `devices` (no `device`); `screen`, `screenshot`; `logs` with `stream` (logs); `tap`, `swipe`, `type`, `key`, `button`, a `screenshot` after each step (recording); `logs`, `crash_reports` | Whether it reproduced, the steps as run, the screenshots and log lines |
| `capture-bug` | `device?`, `steps` | `devices` (no `device`); `record_start`, `screenshot`, then `tap`, `swipe`, `type`, `key`, `button` with a `record_mark` on each step, `record_status` with the lease token to keep the recording alive, `record_stop`, `recording` | The recording's id and directory, whether it reproduced, the markers with their times, and the manifest's warnings (needs the `record` toolset, which the text says) |
| `audit-contrast` | `device?`, `screen_description?` | `devices` (no `device`); `screenshot`, then `tap`, `swipe`, `button` to reach the screen (at the screenshot's upright pixels); `contrast_check` with `appearance: "both"` | Each finding with its element, box (upright pixels, as the screenshot), colors and ratio, worst first |
| `find-slowness` | `device` | `host`, `devices_usage`, `processes`, then `mem_vmmap`, `mem_heap`, `mem_leaks` on the app's process | The cause with its numbers: the host, the device's share, or a process |
| `across-form-factors` | `app_path`, `form_factors` (separated by commas) | `form_factors`, `devices`, `create`; `boot_many` with `admission: "wait"`; per device `install`, `apps`, `launch`, `screenshot`; `shutdown` when done | A screenshot per form factor with its layout problems |

- Arguments are strings, as MCP has them. `prompts/get` refuses (`-32602`) an unknown prompt,
  an argument the prompt doesn't take, a value that isn't a string or isn't one of its choices,
  and missing or blank required arguments (all of them, in `data.missing`).
- Every revision the server speaks has prompts; 2025-03-26 has no `title` on a prompt or its
  arguments, so its clients get none. The capability is `prompts: {listChanged: false}`: the
  prompts are fixed for a build.
- `prompts/list` pages by `cursor` and `nextCursor`, 50 to a page (so one page today); a cursor
  that isn't a previous page's `nextCursor` is `-32602`. Its result carries the same cache hints
  as `tools/list`.
- There is no screen recording over MCP (recording isn't an API method), so `reproduce-bug`'s
  `recording` is a screenshot after each step. There are no stream tools, so there is no prompt to
  stream a device.
- The prompts are a table in `crates/sim-mcp/src/prompts.rs`, each with the tools its text may
  name. Tests check that each is a tool (a renamed tool fails them), that the text names nothing
  else in backticks and every one of them in some set of arguments, and that each named tool is
  either served or named with the toolset and setting that serve it. The eval suite
  ([mcp-evals.md](mcp-evals.md)) plays each prompt's reference plan against the server and checks
  its end state.

## Tasks

A client that declares `io.modelcontextprotocol/tasks` gets a task, instead of a blocked call, for
these tools (generated from `LONG_RUNNING` in `crates/sim-mcp/src/tools.rs`; `cargo xtask docs`):

<!-- generated:tasks -->
- `type`
- `mem_alloc_sites`
- `profile_vm`
- `boot`
- `boot_many`
- `park`
- `unpark`
- `repair_input`
- `keyboard_layout`
- `create`
- `clone`
- `golden_ensure`
- `install`
- `add_media`
- `settle`
- `wait_idle`
- `watch`
- `observe`
- `startup_time`
- `erase`
- `link`
- `shutdown`
- `carplay`
- `export`
- `import`
- `app_export`
- `app_import`
- `mem_leaks`
- `mem_heap`
- `db_tables`
- `db_query`
- `db_exec`
- `ui_updates`
- `method_trace`
- `stream_start`
- `scene_play`
- `record_start`
- `record_ring`
- `rotate`
- `tooling_check`
- `tooling_stage`
- `tooling_apply`
- `tooling_rollback`
- `tooling_cleanup`
- `tooling_setup`
- `storage`
- `reclaim`
- `recording_export`
- `network_replay`
- `motion_trace`
- `location_route`
<!-- /generated -->

A call can run for seconds (`db_exec`'s one `sqlite3` run for up to 60 s; see `ui_updates` and
`method_trace` in docs/api.md): the result
has `resultType: "task"`, a `taskId`, `pollIntervalMs` (1 s) and `ttlMs` (an hour). The methods are
a list in `crates/sim-mcp/src/tools.rs`; every other tool answers inline.

- `tasks/get` returns the task: `working` (with `statusMessage` saying how long it has run and
  the call's last step, below), then `completed` with the tool's result in `result`, or `failed`
  with a JSON-RPC `error`. `failed` is for the server's own failures; a tool that returns
  `isError: true` completes, as the extension specifies.
- `notifications/tasks` carries the whole task when it ends, and at each step while it works, to a
  client that listened for its id (`subscriptions/listen` with `taskIds`).
- `tasks/cancel` (and `notifications/cancelled`, for a blocked call) is cooperative, as the
  extension allows: the task is `cancelled` at once, and the call stops at its next safe point,
  undoing what it had half done:
  - `boot_many` starts no more devices and shuts down, within a second, those it was booting that
    it had started: the ones it found off when their turn came and booted itself. A device that was
    running or booting when its turn came (another caller's, even one started after this call was
    admitted) is left as it was. Its result has the devices that finished, a reason for every
    other one and `canceled: true`, and the canceled task keeps it as its `result`: listeners
    hear the task again (`notifications/tasks`, still `cancelled`) once that result is in.
  - `boot` shuts down the device it was booting, if it started it (by the same rule).
  - `create`, `clone` and `import` delete the device they made, if the cancel came while they ran.
  - A call waiting for the host to admit its devices (`admission: "wait"`) stops waiting and starts
    nothing.
  - `install`, `erase`, `settle`, `shutdown`, `export`, the memory tools and `ui_updates` stop only before they
    start (an install after measuring its bundle): once running they can't be interrupted, finish
    in the background, and their result is discarded.

  The status message says which applies.

### Progress

A long call reports its steps as `sim-api` reaches them: `boot_many` the devices done of all
(`3 of 8 done`, as each finishes), `boot`, `create`, `clone` and the other long methods their phases
(`install`: checking, then installing with the bundle's size, 0 to 2). A client that gave a
progress token on a blocked call gets each step as `notifications/progress` with `progress` and
`total` in those units (devices, phases), at once; between steps a heartbeat every 2 s keeps it
informed (and its timeout reset) with a value partway to the next unit, so the value only
increases. A call that counts nothing, or whose first progress was a heartbeat, reports seconds
instead (`progress` is the seconds it has run, no `total`). Nothing is sent after the response. A
task's steps are its `statusMessage`. The older revisions get the same notifications.

`boot_many` boots the same way whether or not anyone watches it: its backend's window keeps
`concurrency` devices booting and starts the next as soon as any finishes, with the same ports,
shaper builds and settle timeouts. A hook in the window tells the call as each device finishes
(the step a watcher hears) and is asked before each start (how a cancel starts no more). Phases
inside a device's boot (settled), bytes for `install`, `export` and `import`, and stopping a
`settle` or a memory tool mid-run need hooks in the backends (`ios.rs`, `sim-android`,
`memtools.rs`) and are not here yet.
- A `boot`, `boot_many`, `create` or `clone` result carries `admission` (and `pacing`) in
  `structuredContent` only; the text is one line, such as `ok (admit)`, so it doesn't repeat them.
- At most 8 task calls run at once; a ninth is refused with a tool error until one ends. A
  canceled task's call counts until it has stopped (an install until it ends), so cancelling
  makes room only as calls stop. Finished tasks are kept for an hour.
- `tasks/update` only acknowledges: nothing a simee task does needs the client's input.

`provision` (SDK downloads) and recording are not API methods, so they are not tools or tasks yet;
when they become methods they join the list above by a one-line change.

## The device view (app)

`device_view` (`device`, default `booted`) is an [MCP App](https://modelcontextprotocol.io/extensions/apps/overview):
its tool definition points at `ui://simee/device`, and a host that renders apps shows that page in a
sandboxed frame next to the conversation. The page:

- shows the device's screen, refreshed once a second while it is visible;
- sends a click as `tap`, a drag as `swipe` (in the device's pixels, mapped from where the pointer
  is on the picture), the text box as `type`, and the Home, Back, Recents and Lock buttons as
  `button`;
- does all of this by calling the same tools an agent calls, through the host, so it works on
  either platform and needs no connection of its own. A button the device's form factor lacks
  shows the tool's error in the status line.

The page is one file (`crates/sim-mcp/src/app.html`) with no external origins; it takes the host's
theme variables where it is given them. A host without app support sees the tool as an ordinary
one that returns the screen size.

Over HTTP the view is live: `device_view`'s result carries `stream.url`, the server's
`/stream.avcc` with a ticket for that device, and the App resource's CSP allows that origin
(`connectDomains`). The page decodes the device's H.264 there with WebCodecs onto a canvas, and
falls back to one screenshot a second when it can't (no stream over stdio, a refused or stalled
stream, no WebCodecs). The format, the tickets and the backpressure are in
[streaming.md](streaming.md#in-a-browser-without-a-media-server-1175).

## Over HTTP

```bash
simee mcp --http                       # http://127.0.0.1:8377/mcp, loopback; token from the state directory
simee mcp --http 127.0.0.1:9000 --token-file ~/.config/simee/mcp-token   # loopback, a token file of your choice
simee mcp --http 0.0.0.0:8377 --tls-cert cert.pem --tls-key key.pem   # every interface, HTTPS (see TLS)
simee mcp --http 0.0.0.0:8377 --tls-self-signed --tls-name box.lan      # HTTPS, a development certificate
simee mcp --http 0.0.0.0:8377 --insecure-remote   # every interface, plain HTTP (see Security)
simee mcp --http --no-auth             # loopback, no token: any local user or process can connect
```

Every request carries `Authorization: Bearer <token>`. On its first run the server writes a random
token to its default token file and prints the file's path (never the token); later runs reuse it.

This is the Streamable HTTP transport: one endpoint, `/mcp`.

- `POST` carries one JSON-RPC message. A notification or a response is accepted with 202. A request
  is answered with `application/json`, or with a `text/event-stream` when something about it comes
  before its response (`notifications/progress` for a long call with a progress token, a
  `subscriptions/listen`'s acknowledgement and notifications); that stream ends with the response.
  A client that accepts only JSON gets the response alone.
- A client of the current revision (2026-07-28) is stateless: it needs no session, and its requests
  share one server (tasks are found by their unguessable ids). It cancels a request by closing its
  response.
- A client of an earlier revision opens with `initialize`, whose response carries an
  `Mcp-Session-Id`. Every request after it must name that session (400 without one, 404 for one
  that ended or expired); each session is its own server, as each stdio connection is, with its
  own negotiated revision, requests and subscriptions. `GET` opens the session's stream for what
  belongs to no request (`notifications/resources/updated`); `DELETE` ends the session.
  `notifications/cancelled` names one of the session's own requests.
- A request of the current revision (one whose `_meta` names it) mirrors its body in headers, as
  2026-07-28 requires: `MCP-Protocol-Version` equal to the `_meta` version, `Mcp-Method` equal to
  the method (case-sensitive) and, for `tools/call`, `prompts/get` and `resources/read`, `Mcp-Name`
  equal to the `name` or `uri`. `Mcp-Name` may use the `=?base64?…?=` form, which is decoded before
  comparing. A missing or different one is 400 with -32020 (HeaderMismatch). A missing
  `clientCapabilities` is 400 with -32602, a method the server doesn't have is 404 with -32601, and
  an unsupported version is 400 with -32022.
- `MCP-Protocol-Version`, when sent, must be a revision the server speaks (400 otherwise). An older
  revision's client may leave it out (2025-03-26 had none).
- Request ids and progress tokens are replaced by ones unique to the process on the way in and put
  back on the way out, so clients that reuse ids don't see each other's answers. Every message goes
  through the same server code as stdio: the transport only carries it.
- Streams carry no event ids, so a dropped stream can't be resumed with `Last-Event-ID`; a long call
  is better made a task (Tasks extension) and polled.

### TLS

`simee mcp --http` serves HTTPS itself when asked, so a client on another machine can connect with
a token and nothing else in between. TLS is the `tls` cargo feature, on in the default build (#714). It is
[rustls](https://github.com/rustls/rustls) on the aws-lc-rs provider, the crypto HTTPS inspection
uses too, built with the host's C compiler (cmake or NASM on some targets), and nothing else on the
system. A build with `--no-default-features` refuses the flags below and says how to build it
(`--features tls`).

```bash
# A certificate you have: PEM files, the chain leaf first (Let's Encrypt's fullchain.pem works).
simee mcp --http 0.0.0.0:8377 --tls-cert fullchain.pem --tls-key privkey.pem

# A development certificate: made on first use, kept in the state directory, named for the
# addresses clients will use.
simee mcp --http 0.0.0.0:8377 --tls-self-signed --tls-name box.lan
```

- **What it speaks.** TLS 1.3 only (a TLS 1.2 client is refused), ALPN `http/1.1`, no client
  certificates, no 0-RTT. The key can be RSA, ECDSA (P-256 or P-384) or Ed25519; others are refused at start. The certificate and key are read
  once, at start: restart the server after renewing them.
- **Plaintext on a TLS port** is refused: the client gets a `400` in the clear that says this port
  serves HTTPS, and the connection closes. A bind that isn't loopback with neither TLS nor
  `--insecure-remote` (also spelled `--insecure`) is refused at start; with TLS it needs no
  acknowledgement. `--insecure-remote` is for plain HTTP, and TLS doesn't relax any other rule:
  the bearer token (below) is still required on every request, and `--no-auth` still only works on
  loopback.
- **The self-signed certificate** is ECDSA P-256, valid for two years, and names `localhost`,
  `127.0.0.1`, `::1`, the address the server binds when that is one address (not `0.0.0.0`) and
  each `--tls-name`. It lives in `mcp-tls.pem` in the state directory (with the token file's
  rules: a directory only you can write, a regular file you own, mode 0600, no symbolic link), and
  later runs reuse it, so the fingerprint stays the same. It is made again, and says so, when it
  was made for other names, has under 30 days left, or is damaged. A copy without the key,
  `mcp-tls-cert.pem`, is written beside it: that file is what to give a client. Never copy
  `mcp-tls.pem` off the machine: it holds the key.
- **Trusting it.** The server prints the certificate's SHA-256 fingerprint in the form
  `openssl x509 -fingerprint -sha256` prints, so a client can pin it or be checked against it:

  ```bash
  curl --cacert mcp-tls-cert.pem -H "Authorization: Bearer $(cat mcp-token)" https://box.lan:8377/mcp ...
  openssl s_client -connect box.lan:8377 </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256
  ```

  A client that connects to an address or name the certificate doesn't carry fails its name check
  (that is what `--tls-name` is for).
- **Limits.** The handshake runs on the connection's own thread, holds one of its slots and has
  the same deadline as a request head (`request_timeout` from the accept), so a client that stalls
  or trickles a handshake is cut off as one that trickles a request is, and TLS doesn't raise the
  connection caps. After it, a head or a body has one deadline however slowly its bytes arrive,
  even when they trickle inside one TLS record; bodies and heads are bounded and framing is as
  strict as over plain HTTP. A connection turned away for the limits can't be told so in TLS: it
  gets the `503` in the clear. A failed handshake is logged (at most once a second), with the
  client's alert when it sent one (`UnknownCA`: the client doesn't trust the certificate).
- **Cost.** On a kept-alive connection TLS adds nothing a test can see. A call on a new connection
  pays the handshake ([benchmarks](#tls-cost) below).

#### TLS cost

`https_call_overhead` (`cargo test --release -p simee-mcp --features tls https_call_overhead --
--ignored --nocapture`) times `identity` `tools/call`s against the server in the same process,
next to `http_call_overhead`'s plain rows. Medians of 5 rounds, two runs, a 4-vCPU Xeon @ 2.2 GHz
Linux VM (not an Apple silicon host), 2026-11-28:

| Call | Plain HTTP | HTTPS (TLS 1.3) |
| --- | --- | --- |
| Kept-alive connection, bearer token | 100 µs | 93-102 µs |
| New connection, one call (plain: no token) | 227 µs | 1.5-1.6 ms resuming the last session; 2.1 ms with a full handshake |

A client that keeps its connection pays the handshake once. Not measured: macOS, TLS under
concurrent load, a network between the two ends. These rows are not in
[benchmarks.md](benchmarks.md) yet.

### OAuth

A client that signs in through an authorization server (the MCP authorization spec's flow) can use
this server as its resource server. `--oauth-resource` turns it on (the `tls` cargo feature's
crypto does the signature checks, so it is in the default build and not in a `--no-default-features`
one):

```bash
simee mcp --http 0.0.0.0:8377 --tls-cert cert.pem --tls-key key.pem \
  --oauth-resource https://box.lan:8377/mcp --oauth-issuer https://auth.example.com \
  --oauth-jwks ~/.config/simee/jwks.json --oauth-scope mcp
```

- `GET /.well-known/oauth-protected-resource/mcp` (RFC 9728: the well-known segment goes between
  the resource's host and path) answers without a token with the resource, its authorization
  servers (`--oauth-authorization-server`, default the issuer), `bearer_methods_supported:
  ["header"]` and the scopes. A client that gets a 401 reads `WWW-Authenticate: Bearer
  resource_metadata="…"` (RFC 6750 §3), finds the authorization server there and runs the flow with
  it.
- The access token is a JWT (RFC 9068), checked on every request without any call to the
  authorization server: the signature (RS256 or ES256; `none`, the HMAC algorithms and `crit` are
  refused) against the key set in `--oauth-jwks` (a JWK Set file: RSA and P-256 keys, picked by
  `kid`), `typ` `at+jwt` or `application/at+jwt` (RFC 9068: an ID token signed with the same key is refused), `iss` equal to `--oauth-issuer`, `aud` naming `--oauth-resource` exactly (RFC 8707: a token
  minted for another server is refused), `exp` (30 s of clock skew forgiven), `nbf`, a `sub`, and
  each `--oauth-scope` in `scope` or `scp`. A bad token is 401 with `error="invalid_token"`; a
  good one lacking a scope is 403 with `error="insufficient_scope"`.
- The key file is re-read when it changes and replaces the whole key set, so a rotation is
  rewriting it and revoking a key is leaving it out. A file that is deleted, empty, unreadable or
  holds no usable key trusts no key (every token is refused, and the server logs why) until it is
  good again; a half-written file costs a few 401s, not a restart. A session belongs to its token's `iss` and `sub`, as it belongs to a
  static token.
- Without `--token-file`, OAuth tokens are the only credentials and no token file is made. With
  one, either works. `--no-auth` and `--oauth-resource` contradict each other. A non-loopback bind
  still needs TLS or `--insecure-remote`, and a non-loopback `--oauth-resource` must be `https`.

**Providers whose tokens say `typ: JWT`.** Many authorization servers sign access tokens with the
header `typ: JWT`, not RFC 9068's `at+jwt`, and this server refuses them (`invalid_token`: "the
token type `JWT` is not an access token"), because the check is what stops an ID token signed with
the same key from passing as an access token. Keycloak's tokens are such by default; its client
settings have an option to use `at+jwt` as the access token header type (Clients, the client,
Advanced, "Use 'at+jwt' as access token header type": turn it on), and an Audience mapper puts
`--oauth-resource` in `aud`. Microsoft Entra ID issues `typ: JWT` access tokens with an `aud` of
the application's ID, and has no setting for either, so its tokens are refused as they come: put
an RFC 9068 authorization server (Keycloak configured as above, say) in front of it, federating
sign-in to Entra. Check a provider's current documentation; the header names a token's own type,
so decode a sample token's header (`cut -d. -f1 | base64 -d`) to see what it sends.

Not built: the authorization server itself, token introspection (RFC 7662), dynamic client
registration, and fetching the key set by URL (the server makes no outbound request). Keep the
JWKS file in step with the issuer's by hand or with a cron job; fetching it is a follow-up.

### Security

- A `--no-default-features` build has no TLS and no OAuth. Over HTTPS the token is protected from the
  network. Without TLS, for access from another
  machine put the server behind a TLS-terminating reverse proxy (nginx, Caddy) on the same host,
  keep it bound to loopback, and keep the token on. A non-loopback bind without TLS serves plain
  HTTP, where the token crosses the network in the clear, so it is refused unless
  `--insecure-remote` acknowledges that (a trusted network only).
- Authentication is on by default, on every bind, loopback included: a request without a valid
  `Authorization: Bearer <token>` gets 401. Tokens come from `--token-file` (default: `mcp-token`
  in simee's state directory, `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on
  macOS and `$XDG_STATE_HOME/simee` or `~/.local/state/simee` elsewhere). A missing file is created
  with one random 256-bit token, mode 0600, in a directory created 0700. The file must be a regular
  file (a symbolic link is refused), owned by the user running the server and readable by them
  only, and its directory must not be writable by group or others (or owned by another user):
  these are checked on the open file, so it can't be swapped in between. One token per line (one
  per client, say); `#` lines are comments. Rotate by rewriting the file: it is re-read when it
  changes, and a removed token is refused on the next request.
- `--no-auth` turns the token off, and is refused on a non-loopback bind. Loopback is not private:
  without a token, every other user and process on the host can drive the devices (another account
  on a shared Mac, a CI job on a shared runner, a container on the host network), and so can anyone
  who reaches a reverse proxy on this host, since the proxy connects from loopback (nginx's default
  `proxy_pass` even sends a loopback `Host`). Use it only on a single-user machine with no proxy.
- A session belongs to the token that opened it: a request, `GET` stream or `DELETE` naming another
  token's session gets 404, as for a session that doesn't exist, and a full session table makes
  room only from the caller's own sessions. (Without a token every client is the same caller.)
- A request with an `Origin` header (a browser page) is refused with 403 unless the origin is a
  loopback one, and on a loopback bind a `Host` that isn't a loopback name is refused too: a page on
  another site can't reach the server through DNS rebinding.
- `/stream.avcc`, the device view's video, is the one path a page of another origin may read: it
  takes no bearer token but a ticket (`?t=`, 256 random bits) that a `device_view` call made
  through the client's policy, naming one device and holding that client's policy, kept 10 minutes
  past its last use and never past an hour in all. Where the server authenticates, the ticket is
  bound to the token that made the call: every claim checks that token again (a rotated token file
  or a revoked OAuth key ends it), and an open stream checks every second and ends with the reason.
  It shows video only. `Host` is checked as above. At most 8 streams run at once,
  and a viewer whose write blocks for 2 s is dropped.
- Framing is strict, so a proxy and this server can't read one request two ways: `Content-Length`
  is ASCII digits only, chunk sizes hex digits only, `Transfer-Encoding` at most once and exactly
  `chunked`, never both; a `GET`, `DELETE` or other non-`POST` with a body is refused. Any 4xx or 5xx
  answer closes the connection (`Connection: close`), so nothing after an error is read as a request.
- Bounds: a body is at most 8 MiB (413 past it, before it is read) and a request head 16 KiB (431).
  A connection's first request head must be in within 10 s of the connection opening, and a later
  one within 10 s of its first byte (at most 8 blank lines may come before a request line); the
  deadline is never extended by what arrives. A body then has 10 s of its own. An idle kept-alive
  connection closes after 15 s. At most 64 connections are served at once, and 8 from one address that
  have not yet authenticated (a connection gives its address slot back with its first request that
  carries a valid token, or at once with `--no-auth`); 503 past either, each on its own thread
  (no async runtime), and 32 sessions. A session with no request for an hour is closed, its `GET`
  stream with it (the stream's pings don't count as use).
- A waiting response checks every 15 s that its client is still there (an event stream sends a
  comment), and a client that has gone (a write to it fails, or the connection is reset) cancels its
  request. A client that only shut down its sending side is still served: if it accepts
  `text/event-stream` its response becomes a stream whose pings tell whether it is still reading;
  otherwise its call runs to the end.

Per-call overhead, a `tools/call` of `identity` (`sim-api`'s real method) in a loop: each run is the
median of 5 rounds, and the table gives the median of 3 runs, µs per call. Apple M3 Max,
2026-11-27, release build, with other builds running (load average 20 to 30):

| Path | µs per call |
| --- | --- |
| stdio (the server reading from one OS pipe and writing to another, as `simee mcp` does) | 19.5 |
| HTTP on loopback, one kept-alive connection | 44.9 |
| HTTP, kept-alive, with a bearer token | 45.6 |
| HTTP, a new connection per call | 106.4 |

So HTTP adds about 25 µs per call on a kept-alive connection (checking a token adds about 1 µs)
and about 85 µs with a connection per call: small next to a device method (a `tap` or `screenshot`
takes milliseconds). Reproduce: `cargo test --release -p simee-mcp http_call_overhead -- --ignored --nocapture`.

## Limits and what is not here

- Completions, logging and sampling are not offered; the specification deprecates three of them.
  Elicitation is used, and only to confirm a destructive call ([mcp-safety.md](mcp-safety.md)).
- Cancelling stops `boot`, `boot_many`, `create`, `clone` and `import` at their next safe point
  and undoes what they half did; it doesn't stop an install, erase, settle or memory tool already
  running (above).
- The change notifications are polled, at each resource's pace above, and only for what a client
  subscribed to; a change shows up at the next read, not when it happens. A subscribed screen
  costs a screenshot a read even when it doesn't change (no cheaper change probe exists in the
  API), and an input made through simee's own tools doesn't bring the next read forward.
  A change between a client's last read and its subscription's baseline read isn't announced.
- Over HTTP: OAuth checks JWT access tokens against a key file (no introspection, no key fetch by
  URL: [OAuth](#oauth)), TLS only in a build with the `tls` feature (on by default) and with certificates read at start,
  no resumable streams, and an `Origin` allowlist beyond loopback and the connection limits aren't
  configurable.
- Tool calls run in the server's process, on its own threads, with a session per thread; they don't
  go through a running `simee serve`, so a long-lived MCP server holds its own simulator connection.
- A tool is as powerful as the method: `exec` runs programs inside an iOS device, `write` and `rm`
  change its files (confined to the device's data directory), `delete` and `erase` destroy data.
  Review a client's approval prompts accordingly; the annotations say which tools only read.

## Sources

- [Specification 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) and its
  [changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog): stateless
  requests, `server/discover`, `subscriptions/listen`, error codes, the stdio transport.
- Transports: [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports)
  and [2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
  (Streamable HTTP: one endpoint, `Mcp-Session-Id`, `MCP-Protocol-Version`, `Origin` validation).
- [Versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) and
  [Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
  in 2026-07-28: per-request versions, -32022's `supported` list, the dual-era rules, the mirrored
  headers and -32020; [lifecycle 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)
  for `initialize`'s negotiation.
- Conformance tooling, for the comparison in [Conformance](#conformance): the
  [Inspector](https://github.com/modelcontextprotocol/inspector) (its README and
  `docs/cli-smoke-testing.md`) and the [conformance suite](https://github.com/modelcontextprotocol/conformance)
  (README, `--help`, `requirements/`).
- Authorization: the MCP [authorization spec](https://modelcontextprotocol.io/specification/2025-06-18/basic/authorization)
  (a server is an OAuth resource server; protected resource metadata; audience binding),
  [RFC 9728](https://www.rfc-editor.org/rfc/rfc9728) (protected resource metadata),
  [RFC 6750](https://www.rfc-editor.org/rfc/rfc6750) (bearer challenges),
  [RFC 8707](https://www.rfc-editor.org/rfc/rfc8707) (resource indicators),
  [RFC 9068](https://www.rfc-editor.org/rfc/rfc9068) (JWT access tokens) and
  [RFC 8725](https://www.rfc-editor.org/rfc/rfc8725) (JWT best practice: fixed algorithms, no `none`).
- [Tasks extension](https://github.com/modelcontextprotocol/ext-tasks) (`io.modelcontextprotocol/tasks`).
- [MCP Apps](https://github.com/modelcontextprotocol/ext-apps) (`io.modelcontextprotocol/ui`,
  specification 2026-01-26): `ui://` resources, `_meta.ui.resourceUri`, the postMessage protocol.
- [`rmcp`](https://crates.io/crates/rmcp), the official Rust SDK, for the comparison above.
