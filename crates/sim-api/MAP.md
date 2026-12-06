# crates/sim-api: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the JSON-lines unix socket API:

- `app_export` and `app_import` (`app_bundle.rs`: both platforms' API halves; iOS's host side in `ios.rs`)
- `METHODS` table and dispatcher (`methods.rs`)
- parameter parsing (`params.rs`)
- `observe.rs` (`observe` and `watch`, #2121: the device's UI reader, Android's UiAutomation server through `sim_android::ui`, iOS `unsupported` until #2118; one cursor feed per device in the serving process, as `prefs_watch` keeps one; the wire format's error codes; `observe/tests.rs` drives it with a fake reader)
- `record/` (`record_*`, `recordings`, `recording`, `recording_events`, `recording_frame` and `recording_delete`, #1040, #1050: `mod.rs` the process's take registry, leases and the methods, and the routing of the owner's methods
  - `owner.rs` the device's recorder owner, #1064 (`owner.lock`, `owner.json`, `owner.sock`, who owns a device, the owner cache);
  - `feed.rs` `record_feed`'s sending queue;
  - `events.rs` the events track's source (the dispatcher hook: input, device and app calls on a recorded device become `events.jsonl` rows, `note_input` for direct input, #1041);
  - `worker.rs` who starts the transcode worker (startup scan, the detached child);
  - `read.rs` `recording_events` (pages of a track, `q`, redaction, `reveal`);
  - `export.rs` `recording_export` (a registry of formats; `har` first, #1069);
  - `attach.rs` `recording_attach` and the automatic attach of a perf record committed during a recording (#1045);
  - `perf_window.rs` `perf/samples.jsonl`: the 1 Hz frame samples of a take, and the perf store's gaps filled at stop;
  - `frame.rs` `recording_frame` (the segments' GOP decode or the WebM through ffmpeg, the 8-frame cache);
  - `decoder.rs` `RecordingDecoder`, the desktop player's persistent decoder (#1054: one frame at a time into a `Codec` kept open, the host's ffmpeg reading IVF or OpenH264; tests in `decoder_tests.rs`, ffmpeg's SKIP unless `SIMEE_REQUIRE_FFMPEG`);
  - `take.rs` one take's worker on a subscription to the device's shared encoder (`sim_encode::hub`);
  - `segments.rs` the 2 s fMP4 segments (`Cutter` in memory, shared with the ring), `init.mp4` and `index.jsonl`;
  - `ring.rs` `record_ring` and `record_save` (#1049: the ring's worker in the owner, saves rebased through `tfdt_base_ns`, admission's reservation);
  - `status.rs`;
  - tests on fake media everywhere unix and, with `--features openh264`, on the real encoder and `simee-whep-tests`' synthetic display),
- server and client (`lib.rs`)
- the performance store's `perf_*` (`perf.rs`)
- the iOS backend's methods (`ios.rs`; `ios/golden.rs`: `golden_ensure`, `golden_list` and `boot_many {clone_from}`'s clones, #1100; on non-macOS hosts `ios_unavailable.rs`; `ios_logs.rs`: `logs {stream: true}`'s kept streams, a lock per device, stopped by a signal outside every lock and at shutdown, #139)
- the Android backend's methods (`android.rs`; the memory tools and their perf-store records in `android_mem.rs`; `android_ui_updates.rs`: `ui_updates` from the Compose inspector, or with `source: "trace"` from a Compose app's own trace sections; `android_vm_profile.rs`: `profile_vm`, emu's hypervisor samples symbolized with the guest's kallsyms into folded stacks and a Perfetto trace, #186)
- the `tooling_*` methods (`tooling.rs`, `tooling/`; Apple's half in `apple.rs`)
- `tooling_apply` and `tooling_rollback` (`tooling/change.rs`: stage and switch packages through the policy and the in-use check, `when: idle` waiting inside the call; the files are `emu-sdk`'s `stage.rs`)
- `tooling_check` (`tooling/check.rs`: installed against the SDK manifests per install channel, `last-check.json` and the daily background check; the comparison is `emu-sdk`'s `update.rs`, and its install marker `local.rs`' `.simee-install.json`)
- `tooling_cleanup` (`tooling/cleanup.rs`: the dry-run plan and its `plan_token`, then only that plan's candidates, each re-checked before it goes; compaction punches holes through `emu-sparse`; the plan's data and token are `sim_core::tooling_cleanup`; iOS is #864's follow-up)
- `tooling_inventory` (`tooling.rs`: the SDK's packages, simee's renderer, every known AVD home's AVDs, orphans and goldens; `tooling/registry.rs`: the AVD homes and device sets simee has used, #834)
- `tooling_policy` and `tooling_pin` (`tooling/policy.rs`: `<state dir>/tooling.json`, the lock file)
- `tooling_stage`
- `transport.rs` (the `Stream` and `Listener` the server and client use: a Unix socket, or a named pipe only its owner can open on Windows, whose server a client checks; docs/api.md "Transport").
  The CLI, the socket and the desktop panel all go through it; add a capability here once and every surface gets it.
- `ui_symbols.rs` (`ui_updates` on iOS, #734: each view's body file and line from the build's dSYM, found by parameter, beside the bundle or by Spotlight; `nm`, `swift-demangle` and `atos` with a timeout, cached by UUID)
- `ui_trace.rs` (`ui_updates` on iOS: the files it shares with `native/uitrace.c`, the library `launch {ui_trace}` inserts so SwiftUI traces its own updates)
- `video.rs` (a device's live H.264 for a viewer in this process, #1175: a short-queued subscription to the device's shared encoder, an IDR first)
- `xctrace.rs` (running xctrace with a deadline)
