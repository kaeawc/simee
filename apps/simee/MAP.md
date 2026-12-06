# apps/simee: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

CLI: argument parsing and output formatting over `sim-api`'s methods (`record_cli.rs`: `record`, `recordings` and `recording`, the foreground `record start` being the owner of its take); `tests/e2e.rs` runs against a booted iOS device when `SIMEE_E2E_UDID` is set, `tests/e2e_android.rs` against a running AVD when `SIMEE_E2E_AVD` is; `tests/mcp.rs` runs `simee mcp` as a subprocess against a fake emulator.

- `desktop_cli.rs` (`simee ui`, `desktop` a hidden alias, #2082: runs the desktop beside simee, in its package's prefix, in Applications on macOS (noting another version) or fetched into the state directory, else downloads the release's build with the host's curl through the tooling policy's download class, checks its SHA-256, unpacks it with tar in a temporary folder and renames it into place, a concurrent fetch's copy winning; launches it detached)
- `observe_cli.rs` (`simee observe` and `simee watch`, #2121: the UI reader's observe frame as one JSON line, and the `watch` cursor long poll as JSON lines, the whole frame then each diff, until the feed ends or `--count`)
