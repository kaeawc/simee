# crates/emu-sdk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Java-free provisioning: repository manifests, verified downloads, the on-demand gfxstream renderer

- `adb.rs` (`adb` and `fastboot` for arm64 Linux, built by simee from AOSP sources where Google ships none: pinned in `adb-pin.txt` by size and SHA-256, installed as `platform-tools` through the usual stage and rollback, #2238)
- `fork.rs` (the gfxstream renderer from simee's fork, auto-mobile-oss/gfxstream: `renderer-pin.txt` pins one release tag with a size and SHA-256 per host; installed through the verified download as an overlay of Google's `lib64` under `simee/renderer-fork/<tag>`; `Preference` picks it or Google's prebuilt, Google's by default and the fork on arm64 Linux, #3098)
- `license.rs` (the one check every SDK package download goes through, #3029 and #3622: names the license (title and URL), then accepts it by an acceptance recorded in `<sdk>/licenses/<id>` the way `sdkmanager --licenses` records it (the SHA-1 of the license text after sdkmanager's whitespace normalization, so either tool's acceptance counts for the other), a flag, `SIMEE_ACCEPT_ANDROID_SDK_LICENSE`, or a yes at a terminal, and otherwise refuses naming the next action; a preview package names its own license)
- `local.rs` (an installed package's revision and who installed it)
- `pinned.rs` (one file pinned by size and SHA-256 fetched with the resumable download and moved into place only once verified (`Sdk::fetch_pinned`), and the size-then-hash check `tracing.rs` shares; a speech model's files for `audio_transcribe`, #2952)
- `stage.rs` (stage, then apply: `staged/` with `staged.json`, one rollback copy per package in `simee/previous/` kept until the next apply or 7 days, `rollback`, `prune` (also of interrupted runs' leftovers), `history.jsonl`, a per-package `File::lock` held across stage and apply). No hypervisor crate: `sim-api` can link it.
- `tracing.rs` (`libtracing_perfetto.so` from Google's Maven on `emu -provision-tracing`: pinned size and SHA-256 per version, #730)
