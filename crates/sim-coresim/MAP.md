# crates/sim-coresim: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the service boundary: `Context` (service + device set), `Device` (lifecycle, apps, settings, orientation, CarPlay), `Display` (framebuffer surface, capture; main or external), `Hid` (touch, buttons, keyboard, the Digital Crown, watch gestures, the Siri Remote's touch surface, CarPlay touches)

- `axserver.rs` (the iOS observe client, #2118: runs `native/axserver.m`, the in-device accessibility helper, on a Unix socket and asks it for every on-screen window's tree; parsing is `sim_core::a11y::ios_ax`)
- `axwatch.rs` (the iOS watch loop, #2119: the helper's trigger stream and simee's pokes in, `sim_core::a11y::watch`'s debounce, settle and read, a `Change` with its causes out)
- `carplay.rs` (attaching the CarPlay display)
- `nstat.rs` (NetworkStatistics, what `nettop` reads: when each TCP flow was opened). `rt.rs` holds the Objective-C runtime helpers.
