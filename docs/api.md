# simee API reference

Generated from `simee call help`. Transport: a unix socket (a named pipe on Windows, see [Transport](#transport)), one JSON request per line, one JSON response per line.

```text
→ {"id": 1, "method": "tap", "params": {"device": "booted", "x": 600, "y": 1300}}
← {"id": 1, "ok": true, "result": null}
```

A connection may send any number of requests, each answered before the next is read; keep one open
rather than connecting per call. Large results (a base64 `screenshot`) are written as one line
straight from the result, so read up to the newline before parsing.

## Transport

The JSON lines above, and the binary replies below, are the same on every host; what carries them
is not.

- **macOS and Linux:** a unix socket, `$SIMEE_SOCKET` or `$TMPDIR/simee.sock`. A socket file left by
  a server that died is replaced when nothing listens on it. A socket's path holds at most 103 bytes
  on macOS and 107 on Linux (`sockaddr_un`): a longer one is refused before anything starts, by
  `simee serve`, the desktop and every client alike, with its length, the limit and a shorter path
  to use (#725).
- **Windows** (#246): a named pipe, `\\.\pipe\simee-<sid>`, named for the account's SID (two
  accounts never share a name, whatever their user names). `SIMEE_SOCKET` and `--socket` take a
  pipe path (`\\.\pipe\work`) or a bare name (`work`); a file path is refused, with the forms that
  are accepted. A pipe has no file, so a server that exits leaves nothing behind, and a second
  `simee serve` on a name in use fails instead of replacing it. `simee mcp` over stdio runs the
  methods in its own process and uses no pipe.

**Who can connect on Windows.** The server creates its pipe with an access list of one entry: full
access for the account that started it, and none for anyone else, the administrators and the
system included. Another user of the machine is refused when they open the pipe, and the pipe
refuses clients from other machines. `cargo test -p simee --test transport` reads the list back
from a live pipe with `GetSecurityInfo` (CI's Windows job runs it).

**Whose server answers on Windows.** Pipe names are global, so another account could create
`\\.\pipe\simee-<your sid>` before your server starts. Every client (`simee call`, the CLI's
forwarding, `sim_api::Client`) therefore does two things when it connects, before it sends a byte:
it opens its end at `SECURITY_IDENTIFICATION`, so a server can see who connected but a token it
gets by impersonating the client can't open anything; and it checks that the process serving the
pipe runs as the same account as the client, and that the pipe's owner (`GetSecurityInfo`,
`OWNER_SECURITY_INFORMATION`, on the client handle) is that account too, and refuses it otherwise
(`PermissionDenied`, naming both SIDs). The server sets the owner in the pipe's security descriptor
when it creates it (an elevated token's default owner would be the Administrators group), so the
owner check holds even if Windows reports another process as the server (#644). A test has a server impersonate a client and fails to
open a file with the token, where a default-level client lets it. A test makes a pipe owned by the
Administrators group, the nearest to another account's pipe a runner allows (it needs an
elevated token, which CI's runner has, and skips otherwise), and the client refuses it. Not
tested: a server run by a second account, which needs a second account. What is left is a squatter running as the
same account, which can do anything the account can; and a squatter that holds the name makes
`simee serve` fail to bind (`AddrInUse`), the same as any name in use.

Why a pipe, not loopback TCP with a token file: the kernel checks a pipe's caller against its
access list, so the server keeps no secret and no port, and no other account can even open
the endpoint. A TCP port is open to every local user and rests on a token file's permissions
(and on a handshake line the protocol doesn't have). What a pipe does not give: a read or write
deadline (the CLI's handshake bounds its own wait with a thread, which a wedged server leaves
blocked until the process ends) or a half-close.

Not covered on Windows yet: the server cannot drain on Ctrl-C (#245's console events), so Ctrl-C
ends it at once, and `simee mcp --http` likewise has no drain.

**State directory.** `<state dir>` in this document is `$SIMEE_STATE_DIR` when set, else
`~/Library/Application Support/simee` on macOS, `$XDG_STATE_HOME/simee` (or `~/.local/state/simee`)
on Linux and `%LOCALAPPDATA%\simee` on Windows (#2014). Windows doesn't look at `HOME`, so Git Bash's
doesn't move it, and with neither `SIMEE_STATE_DIR` nor `LOCALAPPDATA` set there is no state
directory and the methods that need one say so. It is the local profile, not the roaming one:
recordings and the perf store are large and belong to the machine (the desktop's small settings
file stays under `%APPDATA%`). The MCP audit log follows it (`SIMEE_MCP_AUDIT_DIR` still comes
first), the perf store and its recordings default to `%LOCALAPPDATA%\simee\perf`, network segments
default to `%LOCALAPPDATA%\simee\run\seg`, and the recorder owner's
`owner.sock` has no Windows form yet: another process's call to it answers `unsupported`.

**Per-call overhead** (#202). Measured with `cargo run --release -p simee-api --example api_overhead --
before=<old simee> after=target/release/simee`: a private `simee serve` and `simee mcp` per binary,
rounds interleaved, the median of 5 (Apple M3 Max, 16 cores, 2026-11-27, host load 19 to 22):

| µs per call | kept connection | connection per call | MCP (stdio) |
|---|---|---|---|
| `identity` (no-op) | 7.2 | 22.2 (33.5 before) | 18.3 |
| `form_factors` (6 KB) | 49.4 | 66.5 (78.9 before) | 132.4 |
| `help` (25 KB) | 88.6 | 110.7 (123.2 before) | 211.8 |
| `devices` (no boot) | 75 560 | 73 930 | 75 210 |

- On a kept connection the server spends under 1 µs on a no-op (parse, dispatch, response line);
  the rest is the socket round trip. A larger result costs building it and writing it
  (`cargo test --release -p simee-api call_overhead -- --ignored --nocapture` splits it up).
- `help` and `form_factors` without parameters are static, so the server writes their stored bytes
  into the response line: the line is the one a call would serialize to, without rebuilding or
  cloning the 25 KB table (no published number yet: it is under [not yet measured](benchmarks-pending.md)).
- A new connection costs about 15 µs more: the connection thread is reused (a thread whose client
  disconnected waits 30 s for the next, at most 8 wait), and its session is still made new for it.
- MCP adds JSON-RPC framing, the tool result's text and `structuredContent`, and handing each call
  to a worker thread (`cargo test --release -p simee-mcp tool_call_overhead -- --ignored --nocapture`).
- `devices` on a host with Android AVDs is the Android listing, not the API: it reads each AVD's
  lock and asks the kernel about the process that holds one. An exact AVD name resolves with one
  `stat` and `device: "booted"` loads only the running AVDs (`docs/benchmarks.md` "Android device
  resolution").

**Binary replies.** A request may add `"binary": true` to take a result's bytes raw instead of as
base64 in the line (a local client that wants the PNG skips the base64 encode, the JSON escaping and
a third more bytes on the socket). When the result has a bytes field (today `screenshot`'s `png`, or
`jpeg` with `format: "jpeg"`, `raw` with `format: "raw"`, without `path`), the response line carries `"binary": <len>`, the field holds `{"binary": <len>}`,
and exactly `<len>` raw bytes follow the newline before the next response:

```text
→ {"id": 3, "method": "screenshot", "params": {"device": "booted"}, "binary": true}
← {"binary":4383251,"id":3,"ok":true,"result":{"height":2622,"png":{"binary":4383251},"width":1206}}\n
← <4383251 bytes of PNG>
```

- It is asked per request, so connections stay stateless, a client can mix both kinds, and every
  request without the field (every existing client, MCP) gets the same bytes as before.
- No bytes field (any other method, or `screenshot` with `path`), or an error: the normal response
  line, with no `binary` and nothing after it. A server from before binary replies ignores the
  field and answers with base64, so a client that asks should accept either.
- Read the line, then exactly `<len>` bytes: a stream that ends first is an error (the Rust client,
  `sim_api::Client::call_binary`, says `the reply ended after N of <len> bytes`).
- A reply carries at most one attachment. `read`'s `base64` is not a bytes field yet: it stays base64.
- `simee screenshot <device> -` writes the PNG to stdout this way (in its own process, the bytes are
  never base64 either). `simee screenshot <device> <path>` keeps sending `path`: whichever process
  runs the method writes the file, so the PNG doesn't cross the socket at all.
- The MCP server stays base64: its tool results are JSON text.

**The CLI and a server.** When a matching `simee serve` is listening on the default socket
(`$SIMEE_SOCKET`, else `$TMPDIR/simee.sock`), other `simee` commands run their method on that
server instead of in their own process: they skip connecting to the simulator service, reuse the
server's per-device HID and display connections, and drop the CLI's 100 ms post-input wait (the
server's HID client outlives the command). The output is byte for byte the same.

- **Handshake.** Before forwarding, the CLI calls `identity` with a 1 s deadline for connecting and
  answering. It forwards only when the answer equals its own: the same build (crate version and a
  hash of the method table), the same executable (on macOS its Mach-O `LC_UUID`, which the linker
  derives from the linked code: changed code never matches, a relink or copy of the same code
  does; elsewhere path, inode, size and mtime unchanged since the server started), and the same
  environment (a hash of every `ANDROID_*`, `EMU_*` and `SIMEE_*` variable, `DEVELOPER_DIR`,
  `HOME`, `TMPDIR`, and the `adb` that `PATH` finds, which the Android backend falls back to). `PATH`
  itself is not part of it (a pyenv shim or an extra directory changed it without changing any
  result), nor are the client's own switches (`SIMEE_SOCKET`, `SIMEE_IN_PROCESS`,
  `SIMEE_REQUIRE_SERVER`, `SIMEE_AUTOSTART`, `SIMEE_VERBOSE`, `SIMEE_E2E_*`), nor `SIMEE_CALL_TRACE`.
- **Call trace** (#2738, opt-in). With `SIMEE_CALL_TRACE=<file>` set where calls run (`simee serve`,
  or the CLI in process), each call appends one JSON line: `method`, `device`, `ms` (the call's time),
  `ok`, and for `wait_idle` its `waited_ms` and `frames`. No parameter, result or error text is
  written. It measures a harness that drives simee, such as how much of each step is the idle wait.
- **Fallback.** No server, a stale socket file, another build or environment, a server from before
  the handshake (it answers "unknown method"), or one that doesn't answer in time (suspended,
  wedged): the command runs in the CLI's own process. A forwarded command has no timeout after the
  handshake (a boot can take minutes). `--in-process` (or `SIMEE_IN_PROCESS=1`) skips the server
  altogether. Running here costs several times more per call (screenshot 150 ms instead of 30 ms,
  tap 316 ms instead of 78 ms, measured), so a farm can see or forbid it: `--verbose` (or
  `SIMEE_VERBOSE=1`) prints where each command ran and why the server wasn't used
  (`simee: `tap` runs in this process: no simee server at <path> (from SIMEE_SOCKET): …`, or `the
  server on … can't be used: the server is another build or environment: …`), and `SIMEE_REQUIRE_SERVER=1` makes such a command fail with that reason
  instead of running here (methods that never forward still run here). `simee call`, which always
  needs a server, answers a missing or dead socket with the path tried, whether it came from
  `--socket`, `SIMEE_SOCKET` or the default, and the `simee serve` command for that same path.
- **Auto-start** (#116, opt-in). With `--autostart` (or `SIMEE_AUTOSTART=1`), a command whose
  method may be forwarded and that finds nothing serving the socket (no file, or a stale one)
  starts `simee serve --socket <path>` itself: the same executable, detached (its own process
  group, so a Ctrl-C that ends the script doesn't end it; working directory `/`), with the
  command's environment, so it matches the handshake. The command waits up to 10 s in all (the
  lock, the start and every handshake, each cut short so the total stays within 10 s), then
  forwards as above. A script of repeated commands then connects to the simulator service once,
  in the server, instead of once per command (about 107 ms each). Starting is serialized by a
  lock, `<state dir>/serve/autostart.lock`, held only while starting and waiting, so commands
  started together start one server. The server's PID and socket are recorded in
  `<state dir>/serve/autostart.pid` and its stderr goes to `<state dir>/serve/serve.log`; the
  directory is kept 0700 and the files are made 0600. A record is trusted only while its PID's
  command line (`ps -o args=`) is still `simee serve --socket <path>`: a PID gone or reused by
  another program is stale and replaced at once. A recorded server that is still that program
  but doesn't answer (still starting, or its socket file deleted) gets half of what is left of
  the 10 s; then its record is dropped and a server is started with the rest. A server that
  answers but can't be used (another build or environment, a wedged one) is never replaced: the
  command runs here, as without auto-start, and says once on stderr how to stop it (`kill -INT
  <pid>` with the recorded PID when auto-start started it). A start that fails or doesn't answer
  in time fails the command with the reason and the log's path. `--in-process` overrules it, and
  methods that never forward never start one. The server has no idle timeout: it runs until
  stopped, like any `simee serve` (`kill -INT <pid>`; never by name). Windows has no auto-start
  yet (a detached server there can't be stopped in order, #245): asking for it fails the
  command, saying so.
- **Never forwarded** (`sim_api::IN_CALLER`): `boot` and `boot_many` (on Android both start `emu` as a child of the
  calling process; on a server it would be the server's child, in its process group, killed by
  Ctrl-C on `simee serve` and never reaped), `network_shape`, `network_state`, `network_flows`, `network_har`, `network_replay`,
  `network_mock`, `network_mocks`, `network_breakpoints`, `network_paused`, `network_release`,
  `network_inspect`, `network_clear` (the shaping proxy is a thread of the process that starts it),
  `audio_capture_start`, `audio_capture_stop`, `audio_mute` and `audio_state` (a capture or mute is
  a helper process its caller owns). These always run in the caller, and need no handshake.

**Stopping a server** (#388). On SIGINT (Ctrl-C) or SIGTERM, `simee serve` shuts down in order.
A call in flight stops at its next safe point and gets up to 10 s. Every call after the signal,
on a connection already open or one made during the shutdown, isn't run. Both answer
`canceled: server shutting down`. Then it stops every stream with its WHIP DELETE and every iOS device's kept log
stream (`logs` with `stream`; its in-device `log stream` is signaled, not left to die on its next write), removes its
socket and its camera feed sockets, and exits 130 (SIGINT) or 143 (SIGTERM). It keeps listening
until it has removed its socket, so another `simee serve` can't take the path meanwhile. A second
signal exits at once. From the signal on, `call_cancelled` is true for every call in the process.

A shutdown leaves alone the devices the server didn't start, but it can stop or delete ones it
did:
- Ctrl-C at a terminal goes to the whole process group, so every Android emulator the server
  started as its child gets the SIGINT too, powers off and exits 130. A SIGTERM sent to the
  server's PID alone doesn't reach them.
- A call canceled at a safe point undoes what it made: a `create` or `clone` that finishes
  during the drain is deleted, and a `boot` waiting for admission boots nothing.

`simee mcp` shuts down the same way, over stdio and over HTTP: see "Stopping the server" in
[mcp-safety.md](mcp-safety.md). A watched `boot` that launched its device for a call in flight may shut that
device down as it is canceled. `emu` stops its guest as the console's `kill` does and exits 130
or 143 too.

Relative `path` arguments (`screenshot`, `install`) are made absolute before they are sent.

`device` is a UDID (an Android device's UDID is its AVD name), an exact name, an Android adb serial (`emulator-5554`: the running AVD whose console port it names; an unknown serial's error lists the running ones), or `booted` (the default: the only running device). It is resolved across both platforms; pass `platform` (`ios` or `android`) to look at one. Parameters ending in `?` are optional.

`bundle_id` names an app on both platforms: on Android it is the package name (`com.android.settings`). Android devices also take it as `package`, the name adb, `dumpsys` and the `mem_*` replies use, on every method that reads `bundle_id`; giving both is refused. A call on an Android device that is missing `bundle_id` says so in its error (#802). iOS devices take `bundle_id` only.

`set` (iOS: every method that reaches a simulator or the simulator service, as each one's parameters say) is the CoreSimulator device set to work in: the directory of simulators `simctl --set` takes, absolute (#409). `create` makes the directory; every other method refuses one that doesn't exist. A set is named by its real directory (symlinks resolved, `.` and `..` applied), so its spellings are one set. Without it the set is `$SIMEE_IOS_DEVICE_SET`'s, else the default set (`~/Library/Developer/CoreSimulator/Devices`, Simulator.app's); `""` is the default set whatever the environment says. The CLI always sends its own: `--set`, else its `SIMEE_IOS_DEVICE_SET`, else `""`. Simulator.app opens a window for each device of the default set that boots and never for another set's, so a device created and booted in a set of its own runs headless. A device is found only in the set the call names. A device a camera source follows (`device:<name>`) is found in the environment's set, so `camera_link` (and `boot`'s `camera_back` / `camera_front`) refuses a `device:` source from a call on another set.

Android hardware options (#2515). `boot` takes `cold` (emu's `-no-snapshot`), `wipe_data` (`-wipe-data`: reset user data first), `gpu` (`-gpu`: auto, host, swiftshader_indirect, angle_indirect, guest, ...), `memory_mb` (`-memory`, 256 to 32768) and `cores` (`-cores`, 1 to 16) for that launch. They reach emu's command line, which the stock emulator reads the same way, so they have one path and `backend` doesn't apply. A running emulator keeps the flags it started with, so `boot` refuses them there (shut it down first), and `boot_many` refuses them. `create` takes `lcd` (`WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI`), `ram_mb`, `heap_mb` (`vm.heapSize`, 16 to 1024), `cores` and `disk_mb` (the data partition, 512 to 1048576) and writes them into the new AVD's `config.ini` with avdmanager's keys; a value out of range creates nothing. iOS refuses all of them.

An iPhone in `devices` also lists its `displays`: `main` and `carplay` (the phone's own external screen; `kind` `builtin` or `car`, pixel `width` and `height`, `scale`, `on`). CarPlay is `on` once `carplay` attached it and has the size `carplay on` would attach while off; `display: "car"` is another name for `carplay` on `screenshot`, `tap` and the other methods that take `display`.

**Platforms** says whose devices a method works on. Calling a method on a device of another platform fails with the platforms it does work on, e.g. `` `status_bar` isn't available on Android devices (it works on iOS) ``. Every device in a result carries `platform`, `form_factor` and `sub_platform`, and `runner`: which emulator runs a booted Android device, `"simee"` (simee's `emu`, from `emulator=simee` in its running-instance file) or `"stock"` (the SDK's emulator); `null` for a device that isn't running and for iOS.

**Physical** says whether a method works on a physical Android device (#3347): `yes`, or `no: <reason>` for what needs the emulator (its console, its virtual camera, audio and display socket, booting and managing images). Every method that reaches Android states it, and a test fails on one that doesn't. A call to an unsupported method on a physical device answers `unsupported: <reason>`; `help` lists the same under `physical` (`{supported, reason?}`). No backend lists a physical device yet (#2502), so nothing changes for emulators today.

### Backends

A device capability can have two paths (#2428): the **stock** one runs the platform's own tool
(`adb` on Android, `xcrun simctl` on iOS simulators, `devicectl` on physical iOS), and the
**native** one is simee's own route (emu's console and guest channels, CoreSimulator directly,
HID and the framebuffer, simee's on-device helpers). A method that has both takes
`backend?(auto|native|stock)`:

- `auto` (the default) runs native, and runs stock instead where native isn't implemented for the
  platform, isn't supported on the device's OS version, or failed. A method that changes the device
  (anything the catalog doesn't call read-only, as the MCP annotations say) falls back only when
  native's check refused before anything reached the device (the tool or channel missing, an option
  that path lacks), never after its work started, so it can't run twice.
- `native` and `stock` run only that path; one that can't run is an error saying why.
- Any other value, or `backend` on a method with one path, is refused before anything runs.

The result says which path ran: `backend_used` (`native` or `stock`), plus `fallback_reason` when
`auto` didn't run native (`"native failed: ..."`, or why native was passed over). These fields are
added to object results only: an object result gains the fields (every `screenshot` object result
carries `backend_used`, with or without `backend`), and a result that isn't an object is unchanged.
Every method with two backends answers an object. On a folded foldable an `auto` fallback to stock
captures the default display, while native captures the outer screen. `help` lists each such method's paths per platform under `backends`
(`{"android": {"native": "all", "stock": "all"}}`; `{"since": 17}` is an OS major version minimum,
`"missing"` a path that has an issue and no code yet). A route of a method that has one path
refuses `backend`: Android's `screenshot` with `display: car` is the head unit's.

| Method | Android native | Android stock | iOS native | iOS stock |
| --- | --- | --- | --- | --- |
| `screenshot` | the console's `screenshot` | `adb exec-out screencap -p` | the framebuffer | `xcrun simctl io screenshot` |
| `key` (`android_keycode`) | emu's console keyboard (API 34+) | `adb shell input keyevent` / `keycombination` | n/a | n/a |
| `tap` | emu's display socket (touch down and up) | `adb shell input touchscreen tap x y`; with `hold_ms`, a zero-length `swipe` of that duration | n/a | n/a |
| `swipe` | emu's display socket (a sampled drag; `settle` holds the end) | `adb shell input touchscreen swipe x1 y1 x2 y2 ms`; refuses `settle` | n/a | n/a |
| `button` | the console's `event send EV_KEY` | `adb shell input keyevent <KEYCODE>` (`--duration` with `hold_ms`) | n/a | n/a |
| `tasks` | simee's guest agent (API 30+): the activity service's own dump of `activities`, with no shell | `adb shell dumpsys activity activities` | n/a | n/a |
| `window_mode` | missing | `adb shell am start --windowingMode`, `am task resize`, the WM Shell's split commands, `input keyevent KEYCODE_HOME`, each read back from `dumpsys activity activities` | n/a | n/a |
| `wear` | missing (the guest agent) | `adb shell input keyevent KEYCODE_SLEEP`/`KEYCODE_WAKEUP` read back from `dumpsys power`; `am broadcast -a com.google.android.wearable.app.DEBUG_SURFACE` for tiles, complications and watch faces | n/a | n/a |
| `app_ops` | missing (AppOpsManager from an `app_process` server) | `adb shell appops get\|set`, read back; its zero-exit failures are read from the output | n/a | n/a |
| `notification_policy` | missing (NotificationManager from an `app_process` server) | `adb shell cmd notification allow_listener\|allow_dnd`, `pm grant\|revoke` POST_NOTIFICATIONS (API 33+; the POST_NOTIFICATION op below it, where `enabled: true` sets `default`), read back from `dumpsys package`, `settings get secure` and `dumpsys notification` | n/a | n/a |
| `privacy` | missing (the guest agent's PackageManager calls) | `adb shell pm grant\|revoke`, `pm set\|clear-permission-flags`, `dumpsys package` and `appops`, read back | CoreSimulator's `setPrivacyAccessForService:` and `resetPrivacyAccessForService:`, read back from TCC.db and locationd's `clients.plist` | `simctl privacy grant\|revoke\|reset` (deny is revoke; the services simctl takes; a change needs a booted device), read back the same way |
| `notifications` | simee's guest agent dumping the notification service through its binder (API 30+), no adb shell | `adb shell dumpsys notification --noredact`, the `Notification List:` read into one notification type | n/a | n/a |
| `notification_post` | the guest agent running the notification service's `post` shell command through its binder (API 30+), read back from the dump by tag | `adb shell cmd notification post [-t title] <tag> <text>`, read back from `dumpsys notification` (`cmd` exits 0 on failure) | n/a | n/a |
| `foreground` | one shell of `dumpsys activity activities`, `window policy`, `power` and `window displays`, over simee's own adb client | the same over `adb` | observe's helper and SpringBoard's notification states | `simctl spawn` `notifyutil -g` and `launchctl list`, and the host's `ps -o pri` for the focal app (a heuristic) |
| `app_state`, `wait_for_app_state` | one `adb shell` of `pidof`, the process's `cgroup.freeze` and `dumpsys activity activities`, over simee's own adb client | the same over `adb` | the process by its launchd label (libproc), its threads' run state, `foreground`'s native read | `simctl spawn` `launchctl list`, the host's `ps -o stat=`, `foreground`'s stock read |
| `background_app` | `input keyevent 3` and `am kill` over simee's own adb client, reads as `app_state` | the same over `adb` | the HID's Home, SIGKILL with kill(2) | missing (simctl has no Home) |
| `crash_app` | `kill` in the same `adb shell` as a `pidof` check that the pid is still the app's (`su 0` where the shell user may not), DropBox's report by pid, over simee's own adb client | the same over `adb` | kill(2) right after a check of the pid's launchd label, the host's `.ips` by bundle and pid | `simctl spawn` `launchctl kill`, the same `.ips` |
| `app_info` | the same reads over simee's own adb client (no `adb` binary; devices simee's emu runs) | `adb shell dumpsys package`, `pm path` and the base APK's signing block via `exec-out` | the bundle container found on the host, or a system app's bundle in the runtime root | `xcrun simctl get_app_container` (a booted device) |
| `jobs`, `alarms` | missing (the app_process server's JobScheduler and AlarmManager reads) | `adb shell dumpsys jobscheduler`, `dumpsys alarm`, `cmd jobscheduler run` | n/a | n/a |
| `settings` | simee's settings agent in the guest, a provider call over its socket (API 30+) | `adb shell settings` | n/a | n/a |
| `system` | missing | `adb shell settings`, `cmd notification set_dnd` | n/a | n/a |
| `clock` | missing (emu's console `clock` is guest timer rate, not wall time) | `adb shell date`, `cmd alarm set-time` | n/a | n/a |
| `content` | simee's guest agent calling the provider's IContentProvider as shell (API 30+); a provider's SecurityException makes auto run stock for that call | `adb shell content query\|insert\|update\|delete\|call` | n/a | n/a |
| `ime` | simee's guest agent: IInputMethodManager's lists and the input_method service's shell command (what `ime` is), as shell (API 30+); a SecurityException makes auto run stock for that call | `adb shell ime`, `settings get secure default_input_method` | n/a | n/a |
| `intent` | simee's guest agent (the settings agent): a typed intent through `am`'s binder calls (API 30+) | `adb shell am start\|broadcast\|startservice` | n/a | n/a |
| `launch` (Android, with `activity`, `extras`, `flags`, `user`, `wait_foreground` or `backend`) | simee's guest agent: `startActivityAndWait` (API 30+); the stop and the pid over adb; an agent that never starts makes auto run stock | `adb shell am start -W` | n/a | n/a |
| `app_links` | simee's guest agent: `DomainVerificationManager` for get and set to verified (API 31+); the rest falls back to stock | `adb shell pm get-app-links\|set-app-links\|set-app-links-user-selection\|verify-app-links\|reset-app-links` | n/a | n/a |
| `install` (Android) | files pushed over simee's own adb client, `pm install -r` with the flags (one file) or one `pm install-create`/`install-write`/`install-commit` session (splits) (simee's emu) | `adb install -r`, `install-multiple`, `shell pm install-existing` (the adb binary) | n/a | n/a |

On Android, `tap`, `swipe` and `button` answer `{"backend_used": ...}` (an object, with `fallback_reason` after a fallback) where they answered `null` before; iOS still answers `null`. The paths differ in two small ways: native holds a tap (10 ms) and a button (10 ms by default) down for that long, while stock `input tap` and `input keyevent` press at once unless `hold_ms` is given; stock `swipe` refuses `settle`. A TV (`hw.screen=no-touch`) refuses `tap` and `swipe` on both paths.

On iPhone and iPad, `button siri` is refused on the legacy input path (Unsupported, with the reason): that press crashed the device's backboardd on iOS 18.6, 26.5 and 27.2. It works once the device's input is on dtuhidd (Xcode 27's Device Hub sets `com.apple.coredevice.dtuhidd.active`). With `repair: true` it is refused before the repair, so nothing restarts. Apple TV, watchOS and visionOS Siri are not refused.

`key {usage}` is a single-path route (HID usage, as on iOS) and refuses `backend`; only `android_keycode` has two paths.

Android `install` options (#2441): `downgrade` (`-d`), `grant_all` (`-g`), `test` (`-t`, a testOnly build), `user` (an id,
`current` or `all`), `paths` (more APKs of one app: a base and its splits, `install-multiple`), and `existing` (a package name
instead of `path`: `pm install-existing`, the package another user has, for `user`). An `.aab` goes through bundletool alone,
without options. The answer is `{installed: [paths]}` or `{existing, user}` with `backend_used`. A refused downgrade, a testOnly
build and the other usual `pm` failures say what to pass; a stalled install says it timed out after 300 s. The native path needs
simee's own adb client (simee's emu); `auto` falls back to the adb binary otherwise and `fallback_reason` says why. Not run on a
device yet: the native session against a real guest's `pm` (the unit tests drive it against a fake device).

Coverage (counted from the method table below on 2026-12-12; recount with
`git grep -c 'backend?' docs/api.md`, which also counts prose lines): 63 of the 301 methods take
`backend?`. The rest have one path today, so "two backends per capability" is the rule for new
methods and a coverage that is still growing, not a statement about every method. `help`'s
`backends` lists, per method and platform, which path exists and which is `"missing"`.

The stock screenshot shows the main display only; `simctl` and `screencap` each get 30 s. A method's two paths are checked against each
other by `apps/simee/tests/parity_backend.rs`, which runs it both ways on one device and compares
the results, leaving out the fields that legitimately differ (`sim_api::backend::parity_ignored`).
The declarations are `sim_api::backend::DECLARED`; the rules are `sim_core::backend`.

<!-- generated:methods -->
| Method | Platforms | Physical | Parameters | Description |
| --- | --- | --- | --- | --- |
| `help` | Android, iOS | yes |  | List methods with the platforms each supports |
| `identity` | Android, iOS | yes |  | This process's build, executable and environment (hashed): the CLI forwards a command to a server only when they match its own |
| `host` | Android, iOS | yes |  | Host health, sampled without forking: load averages and CPU count, memory pressure (macOS: the kernel's level; Linux: available memory and PSI), swap, free disk on the data volume, thermal state (macOS: the system thermal state; Linux: thermal zones, frequency caps, throttle events), power (source, battery, Low Power Mode or platform profile), 1/5/15-minute averages from a 1 s ring (with time spent in each thermal state), the load trend, and an admit/hold/backoff verdict with every reason; `hogs` lists host processes outside the devices that spin (30% of a core for 30 s) or respawn (4+ a minute), known daemons with a `hint` for the host's OS (bluetoothd on Linux and macOS; WirelessRadioManagerd and mds/mdworker on macOS), and a known one holds the verdict as `host_daemon:<name>` (Linux; `hogs_unavailable` says why not on macOS yet) |
| `doctor` | Android, iOS | yes |  | This host against the support matrix and the setup both platforms need (#2382): read only, nothing changes and nothing touches the network. Returns os (mac_os, linux, windows), arch, chip, macos, xcode, hypervisor (hv_support on a Mac; on Linux kvm {present, accessible}; on Windows whpx; the `emu` and whether it is signed), health, features (each of the matrix's rows, on or off and why) and floors, then findings: rows `{area, id, status: ok\|info\|warn\|fail, finding, fix}` for each feature on this host (KVM on Linux, the Windows Hypervisor Platform, a Mac's chip, macOS and Xcode), Android's SDK root and what chose it, the AVD home, adb (path, version, whether its server answers), the renderer and its source (an SDK emulator/lib64 beside simee's is named), installed system images against this host's ABI, the one `emu` a launch runs, Xcode's license, first launch and CoreSimulator's version against Xcode's (when Xcode's can be read), free disk for AVDs and simee's state, and ports 5554 and 5555. Every warn and fail has a `fix`: `{kind: command, command}` for a person to run, `{kind: method, method, params}` for an API call (add `confirm` where it asks), or `{kind: doc, doc}`. summary counts the findings by status. `simee doctor` renders it |
| `devices_usage` | Android, iOS | yes | iOS: set? | Which running devices load the host, sampled without forking: per device (iOS simulator: its launchd_sim tree; Android: simee's emu or the stock emulator's qemu, with their children) id, name, platform, form factor, CPU % of a core over 1 s and 1 min, resident memory and footprint (an emu's with its guest RAM counted once), disk read/write bytes/s, energy (W) where the kernel reports it, and process count, costliest first, each with its device's link ids; simee's own processes; and host totals (busy CPU, the devices' and simee's share of it) |
| `memory_sample` | iOS |  | devices? | iOS simulators' memory now (#3085): one pass over the host's process table, without forking, and each process's phys_footprint in the launchd_sim tree of each simulator `devices` names (UDIDs; left out, every running one). Returns available (false off macOS, with reason), devices [{udid, footprint_bytes, processes}] (a named device that isn't running is left out) and host_bytes, their sum. Cheap enough to call every second: `simee memory-watch` does, keeping each device's peak |
| `form_factors` | Android, iOS | yes | platform?, form_factor? | Every form factor on every platform: sub-platform, inputs and reference profile, or why it's unsupported |
| `devices` | Android, iOS | yes | booted?, platform?(android\|ios), form_factor?; iOS: set? | List devices (platform, form factor, sub-platform, links); an Android AVD this host can't boot (another architecture, API 28 and older) also has `boot_blocker`: why, and an `emu -provision <api>` to try (EMU_ALLOW_OLD_IMAGES=1 boots API 28 and older and clears it) |
| `runtimes` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | platform?; iOS: explain?, set? | List installed runtimes (Android: system images). iOS: an unavailable runtime carries `availability_error` (CoreSimulator's reason) and, with `explain` or when none is usable, `availability_fix` (another installed Xcode that runs it, a service restart for a disk image that is not mounted, or a download; asks simctl under each installed Xcode, so a few seconds at most). Every iOS runtime carries `supported_device_types` (its device type identifiers) |
| `tooling_inventory` | Android, iOS | yes | platform?(android\|ios), kind?(system_image\|renderer\|ffmpeg\|sdk_emulator\|platform_tools\|downloads\|avd\|orphan_avd_dir\|golden\|xcode\|sim_runtime\|sim_device\|ios_golden), sizes?(true) | What the host's tools take, changing nothing. Android: system images, simee's renderer revisions, the SDK's own emulator package (never managed), platform-tools, .downloads, the host's ffmpeg (found or missing, its path, version and the encoders the recording transcode needs; simee never installs it), and in every known AVD home its AVDs, orphan .avd directories and goldens. iOS (macOS; `apple` unless platform is ios): Xcodes, simulator runtimes with their devices, every known device set (goldens `golden_ensure` recorded listed as `ios_golden`, in use while booted or cloned), and `mismatches`, SDKs paired with a runtime build that isn't installed. Each item has its revision, allocated bytes, last use, what references it, whether a running device uses it (null when not detected); sizes false skips the size walk |
| `tooling_check` | Android, iOS | yes | platform?(android\|ios), channel?(stable\|beta\|dev\|canary), refresh?, offline? | Which installed tools have a newer release, changing nothing but caches. Android: system images, platform-tools and simee's renderer against Google's SDK manifests, each in the channel it was installed from (`channel`, default stable, when unrecorded), never a downgrade (`ahead`); the SDK's own `emulator` is sdkmanager's. Reads the day's manifest cache, fetching older ones (never an archive); `refresh` fetches all, `offline` none; `unknown` is never up to date, `stale` says the manifests are old. iOS (macOS; `apple` unless platform is ios): each Xcode and each OS's newest runtime against what `xcodes` lists (when installed and not offline), and every SDK's runtime pairing (`missing` when its build isn't installed) |
| `tooling_install` | Android | yes | platform?(android), api?, tag?, abi?, items?, channel?(stable\|beta\|dev\|canary), dry_run?, confirm?, accept_android_sdk_license? | Install what the SDK lacks, from nothing (#2374, part of #2361): an Android system image (`api`, such as 36; `tag` default google_apis; `abi` default this host's: arm64-v8a, or x86_64 on x86_64 hosts), platform-tools and simee's renderer. `items` names `system-image` (needs `api`), `platform-tools` and `simee-renderer`; default: all three with `api`, the last two without. A package the SDK already has is `have` and never fetched again or replaced (`tooling_stage` and `tooling_apply` update). Goes through the policy's `download` class like `tooling_stage` (a pin or `never` refuses; `ask` needs `confirm: true`, which the CLI prompt and MCP confirmation supply after a person says yes; `auto` runs only for a revision the lock names) and refuses with the numbers when the SDK's volume lacks room. Creates the SDK root when there is none. Before the first download the package's license is named (its title and URL, in the `license` of a result; the Android Software Development Kit License, or the preview or vendor license a package is under): a call with no acceptance is refused as `needs_license` (top-level `needs_license`) and downloads nothing; repeat it with `accept_android_sdk_license: true` after a person has read the license, or set `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` where simee runs. An acceptance is recorded in the SDK's `licenses/` the way `sdkmanager --licenses` records it, so one made there needs no param. Per item `status`: `installed`, `have`, `needs_confirmation`, `needs_license`, `refused`, `skipped` (no archive for this host), `would_install` (`dry_run`), `failed`, `canceled`. A long call: progress per item, and a cancel stops the download (a partial file stays to resume). iOS runtimes are `tooling_stage` and `tooling_apply` with `platform: ios` |
| `tooling_stage` | Android, iOS | yes | platform?(android\|ios), items?, channel?(stable\|beta\|dev\|canary), confirm?, accept_android_sdk_license? | Download, verify and unpack the newest revision of installed Android packages that have an update (#862, part of #834), beside the SDK; the installed package isn't touched. `items` names packages (ids as `tooling_inventory` and `tooling_check` give them; default: every one with an update), `channel` as in `tooling_check`. Goes through the policy's `download` class (a pin or `never` refuses; `ask` needs `confirm: true`, which the CLI prompt and MCP confirmation supply after a person says yes; `auto` runs only for a revision the lock file names) and refuses with the numbers when the SDK's volume lacks room (the archive, its unpacked copy and a margin). Android downloads also need the package's license accepted, as `tooling_install` says (#3029): without `accept_android_sdk_license: true`, `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` or an acceptance remembered for the SDK root an item is `needs_license`, naming the license and its URL, and nothing is downloaded. A complete stage is reused and a partial download resumes. Per item `status`: `staged`, `needs_confirmation`, `needs_license`, `refused`, `skipped` (not an update, or the renderer, which `tooling_apply` fetches itself), `failed`, `canceled`. The SDK's own `emulator` package isn't managed and can't be named. iOS (macOS, #867): `items` names simulator runtime builds (`tvos:24K122`; default: every SDK pairing the inventory calls `missing` that needs a download), each downloaded with `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath` into `<state dir>/apple-staged/` (retried with `-architectureVariant arm64` on Apple silicon; xcodebuild's own error when both fail), through the same policy and a disk check; nothing is installed. Xcode itself isn't staged: it needs an Apple ID, which simee never handles |
| `tooling_apply` | Android, iOS | yes | platform?(android\|ios), items?, when?(now\|idle), wait_secs?, confirm?, prewarm?(true) | Switch staged Android packages in (#862): the installed copy becomes the package's one rollback copy (kept until the next good apply or 7 days), the stage moves into place, and the switch is recorded in `<state dir>/tooling/history.jsonl`. Never a downgrade: a stage not newer than the installed revision is skipped (`tooling_rollback` restores the rollback copy). Goes through the policy's `apply` class like `tooling_stage`'s `download` (`auto` only while no device uses the target or inside the maintenance window, and only for a revision the lock names). A target a running device uses is refused as `busy`, naming the devices; `when: idle` waits instead, up to `wait_secs` (default 3600, at most a day), for the last of them to stop. A target nothing can be said about (platform-tools) isn't `idle`. `items` defaults to every staged package; naming `simee-renderer` fetches and switches the renderer in one step (it has no staged form), through both the `download` and `apply` classes. Results carry what the switch means for AVDs and goldens. iOS (macOS, #867): adds staged runtimes with `simctl runtime add <dmg> --move` through the `apply` class, refused as `busy` (or waited for with `when: idle`) while a booted device uses a runtime of the same OS and version (any of that OS when the version isn't known); the runtimes installed stay, so there is no rollback copy (`tooling_cleanup` removes one). Then it builds the new runtime's dyld shared cache (`simctl runtime dyld_shared_cache update`; `prewarm: false` skips it), and reports the `simctl runtime match set` an SDK still paired elsewhere needs, without running it |
| `tooling_rollback` | Android | yes | platform?(android), item, when?(now\|idle), wait_secs?, confirm? | Restore an Android package's rollback copy (#862): the replaced revision comes back and the installed one becomes the rollback copy in turn, so a rollback can be undone. The same policy (`apply` class, pins) and in-use checks and the same `when: idle` wait as `tooling_apply`; `simee-renderer` repoints the renderer's `current`. `no_rollback_copy` when nothing was replaced or the copy aged out |
| `tooling_cleanup` | Android, iOS | yes | platform?(android\|ios), dry_run?(true), compact?, older_than_days?, include_devices?, plan_token?, only?, devices?, all_devices?, confirm?, confirm_all_devices? | Clean up the Android SDK in two steps (#864, part of #834). The default is a dry run: it deletes nothing and returns the plan: `candidates` (what, `path`, `bytes`, `reason`; least destructive first), `kept` (what it leaves and why: in use, referenced by an AVD or golden in any scanned home, pinned, named by the lock file, the current renderer), `reclaimable_bytes` and a `plan_token`. Offered: `partial_download`s and unapplied `staged` packages older than `older_than_days` (default 14), rollback copies (`previous`) past their 7 days, empty orphan AVD directories, goldens whose image is gone, `renderer` revisions retention lets go of, and `system_image`s nothing references. `compact: true` adds compactions: holes punched in the zero runs of idle images, nothing lost (`compactable_bytes`; reads every image once). `include_devices: true` lists AVDs (with size and last use) and orphan directories that aren't empty, which run only by name. Running it takes `dry_run: false` with the same options and the `plan_token`: it runs the candidates of that reviewed plan (kept under `<state dir>/tooling/plans/`), never one that appeared since (`new_since_plan` lists them); one an earlier call of the same run already did is `already_done`, so the repeat after a confirmation finishes what the first call left. A token that isn't known any more, or options that differ, run nothing and return a new plan as `status: replanned`. `only` limits a run to some candidates of the plan (ids or paths). Every candidate is checked again right before it is touched (in use, unknown, referenced, pinned, a stage or apply holding its package) and goes through the policy's `delete` class (`apply` for a compaction): `ask` needs `confirm: true`, `auto` runs only for what nothing references or uses and the lock doesn't name. Devices are never deleted by default: `devices` names the ones to delete, each its own confirmation; `all_devices` deletes every one the plan lists and also needs `confirm_all_devices`. Per item `status`: `deleted`, `compacted`, `needs_confirmation`, `refused`, `busy`, `unknown_use`, `skipped`, `gone`, `already_done`, `failed`, `canceled`. The SDK's `emulator` package and `platform-tools` are never offered. `platform: ios` cleans simulator disk instead, with the same two steps, token and policy: `sim_cache` (one per device that isn't running: `Library/Caches` and `tmp` in each of its app, plugin and app-group containers are emptied and kept, status `cleared`; documents and preferences stay) and `sim_runtime` (a runtime disk image no device uses and no installed Xcode's SDK is paired with, removed with `simctl runtime delete`; kept when the inventory can't settle it); `older_than_days` limits both by last use; `compact`, `include_devices`, `devices` and `all_devices` are Android's and refused; macOS only |
| `storage` | Android, iOS | yes | platform?(android\|ios), kinds?, sizes?(true) | What devices, Android system images, Apple simulator runtimes, goldens (`snapshot`), recordings and caches (renderer revisions, `.downloads`) take on disk, changing nothing (#1495). Each item: platform, kind, its inventory `source`, id, name, path, allocated `bytes`, `last_used_unix` (simctl's lastBootedAt or the AVD's files, a later `boot` or `boot_many` simee recorded, else the directory's mtime: `last_used_from` `inventory`, `simee` or `mtime`), `in_use`, what it depends on and whether that is installed, what uses it, its links, `kept`, `created_by` and, for a broken AVD stub (an .avd directory holding nothing but empty directories and empty lock files, a .ini that leads nowhere the way the emulator resolves it), `broken`; `reclaimable` or the `protected` reason. Largest first, with `totals` by kind (count, bytes, reclaimable bytes) and one-click `suggestions` (a `reclaim` rule each, with what it selects and frees). Sizes are per item: APFS clones share blocks, so totals are an upper bound of what deleting frees. On macOS it also lists CoreSimulator's per-device temp directories (`/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>`, source `coresim_tmp`) and log directories (`~/Library/Logs/CoreSimulator/<UDID>`, `coresim_log`) as `cache` items: `in_use` when the UDID is in any device set or a `launchd_sim` runs for it, unknown when a set or the process list couldn't be read (#2748). On macOS `runtime_advice` (read-only, #2752) lists runtimes no device uses, universal runtimes on an arm64 host with an estimate of their x86_64 bytes, mounted runtime images `simctl runtime list` omits (a bundle's own mount counts as `bytes`; a volume or cryptex mount is `mounted_bytes`, the expanded filesystem and more than the image on disk) and dyld caches of a macOS build no longer running. `universal` advice carries `overlaps: "no_devices"` when the same runtime is also there: those bytes are not additive. A device set that couldn't be listed drops `no_devices` and adds a note. `kinds` filters: device, image, runtime, snapshot, recording, cache. Sizes are walked in parallel, each directory once, only for what is listed (#1546), and the call reports each item measured as it goes; `sizes: false` lists without measuring (no `bytes`, totals count items only, `sizes: false` in the reply) |
| `reclaim` | Android, iOS | yes | items?, unused_days?, orphaned?, broken?, created_by?, kinds?, platform?(android\|ios), trim?, dedupe?, dry_run?(true), plan_token?, confirm? | Free disk by a rule or a list (#1495), in two steps. The default is a dry run: the plan (`selected` with each item's `action`, `kept` with why, `reclaimable_bytes`, a `plan_token`). Rules, all that are given must hold: `unused_days` (last used that long ago; an item with no last use never matches), `orphaned` (an image or runtime no device uses, or a device or golden whose image or runtime is known to be gone; unknown is never orphaned; and a CoreSimulator temp or log directory whose UDID is in no device set, with no `launchd_sim` running for it and a newest file older than a day, removed directly after the same checks again, action `remove_leftover`), `broken` (broken AVD stubs), `created_by` (an AVD's `simee.created_by` or a `storage_mark` tag); `kinds` and `platform` narrow; `items` names ids or paths. Never selected: a running device or one whose state is unknown, anything kept (`storage_mark`), a device in a link, an image or runtime something uses. `trim: true` (#2751) trims instead of deleting, and alone selects every shut-down iOS simulator: each keeps its apps and data and loses only what comes back by itself, its unified log store (`var/db/diagnostics`) and `Library/Caches`, and on a device whose simee launchd ledger has the `slim` profile applied also its rendered wallpapers (`PRBPosterExtensionDataStore`, which slim's PosterBoard doesn't render again); UAF model assets are left (they download again even on slim). Each selected device carries `trim` (`profile`, `bytes`, `pieces`), `reclaimable_bytes` counts what the trims free, a device with nothing to trim is kept, the pieces are in the `plan_token`, and the run checks again that the device is shut down (its `device.plist` and no `launchd_sim`), action `trim`, status `trimmed`. `dedupe: true` (#2750) shares instead of deleting, and alone selects every shut-down iOS simulator too: files of 64 KiB or more under a device's `data` that are byte-identical to another selected device's of the same runtime (matched by content, not path) are replaced by APFS clones of one copy, keeping each replaced file's owner, mode, access and modification times; hard links, SQLite databases and journals, symlinks (never followed) and files whose extended attributes or flags differ are left alone. Each selected device carries `dedupe` (`runtime`, `files`, `bytes`, `source_of`), `reclaimable_bytes` counts the replaced files' bytes (an upper bound: copies already sharing blocks free nothing, `dedupe_note`), a device with no identical file is kept, every replacement is in the `plan_token`, and the run checks again that the device and its sources are shut down, compares each pair byte for byte right before cloning, swaps the clone in and reads it back, action `dedupe`, status `deduped`, or `stopped` (with the bytes already replaced and why) when the device or a source starts booting partway, the `device.plist` being read before every file; a dead run's temporary files that hold the bytes of the file beside them are removed, by a dry run too (`temps_removed`), and any other is kept and named (`temps_kept`); an original whose swap back failed is kept as `.<name>.simee-dedupe-original-<pid>-<n>` and the device's `reason` names it; not with `trim`. Running it takes `dry_run: false`, `confirm: true` (a person's yes: the CLI asks, the MCP server confirms) and, for a rule, the plan's `plan_token` (a selection that changed since runs nothing: `status: replanned`). Devices go through `delete`, stubs are removed after a fresh check, recordings through `recording_delete`, images, runtimes, goldens and caches through `tooling_cleanup` limited to them (its pins, lock file, Xcode pairings and policy still apply). Per item `status`: `deleted`, `failed`, `kept`, `skipped`, or a `tooling_cleanup` status. A parameter it doesn't take is refused, never ignored (`kind` for `kinds` would widen the rule; so is a `set` other than the default set's, as it reads every set), and `storage`'s suggestions are rules in these keys, so one passed back selects what it counted |
| `storage_mark` | Android, iOS | yes | items, keep?, created_by?, platform?(android\|ios) | Mark items `storage` lists (#1495): `keep: true` keeps them out of every `reclaim` (any kind: devices, images, recordings, stubs), `created_by` tags who made them (`test`, `lane`: what `reclaim {created_by}` selects; empty clears it). An id `storage` doesn't list (among `platform`'s items when given) is refused and nothing is marked; a mark already there can still be cleared. Kept in `<state dir>/storage/marks.json` |
| `tooling_setup_plan` | iOS |  | platform?(ios), xcode?, runtimes?, select? | Plan a guided Apple setup (#1357; macOS only): reads what the host has (Homebrew, `xcodes` and `aria2c` with their versions and what each is for; every Xcode with its license and first-launch state and the runtimes its SDKs are paired with; the `xcode-select` path) and returns the exact commands that would run, in order, in `steps` (`id`, `what`, `command`, `sudo`, `installs`, `accepts`), every license they accept by name in `licenses` (the Xcode and Apple SDKs Agreement, with its version when known), `notes` and a `plan_token`. Installs, accepts and runs nothing; it saves the plan under its token in `<state dir>/tooling/setup/plans/` (0700; the newest 20, none older than a day), which a run checks its token against. `xcode` names a release to set up (`26.4`; installed with `xcodes install --experimental-unxip --no-superuser`, aria2 when present); without it, the Xcode simee uses, or the newest installed (`blocked` when there is none). Homebrew, xcodes and aria2 are planned only when an Xcode is to be installed: `brew install` of what is missing (homebrew/core only, into the detected brew's prefix), and when brew is missing Homebrew's official installer from the default branch of github.com/Homebrew/install, downloaded first with `curl -fsSL -o` to `<state dir>/tooling/setup/homebrew-install.sh` (a failed download stops the run) and then run with `NONINTERACTIVE=1`. Then `sudo xcodebuild -license accept` and `-runFirstLaunch` where needed, `sudo xcode-select -s` with `select: true`, and `xcodebuild -downloadPlatform` for each of `runtimes` (iOS, watchOS, tvOS, visionOS; default iOS) not paired with an installed runtime. Nothing is bundled: every command is the user's own tool |
| `tooling_xcode` | iOS |  | developer_dir?, unpin? | Which Xcode simee uses, and a pin for it (#866, part of #834; macOS only): with no parameters it reads `pin` (the saved developer directory and whether it still exists and has SimulatorKit, or null), `in_use` (the directory simee and its children use, `source` and `reason`) and `installed` (every `Xcode*.app` in `/Applications` and `~/Applications`). `developer_dir` (an Xcode app or its `Contents/Developer`, absolute, with SimulatorKit) saves it as simee's own pin in `<state dir>/xcode-pin`; `unpin` removes it. The order is `DEVELOPER_DIR` (an explicit environment always wins), the pin, the `xcode-select` selection, then the newest installed Xcode; a pin whose Xcode was removed is passed over and `reason` says so. simee exports the choice as `DEVELOPER_DIR` to every child (`xcrun`, `simctl`, compilers), so nothing system-wide changes: no `sudo`, no `xcode-select -s`. A pin applies to the next call of every process, a running device keeps the Xcode it booted with. Returns `changed` for a set or unpin |
| `tooling_setup` | iOS |  | platform?(ios), xcode?, runtimes?, select?, plan_token | Run a reviewed guided-setup plan (#1357; macOS only): the same options as `tooling_setup_plan` and its `plan_token`, which is the one consent for everything the plan lists, the Homebrew install and the licenses it accepts included. A token that isn't the plan's, or options that differ, run nothing and return the new plan as `status: replanned`; a plan that is a part of the reviewed one (steps done since) runs what is left, the rest `already_done`. Steps run in order without prompts (`HOMEBREW_NO_ASK=1` where `HOMEBREW_ASK` is set); one that needs root runs as `sudo -n`, and when sudo wants a password the run stops with `needs_terminal` and the command to type in your terminal, then repeat the call with the same token. simee never handles an Apple ID: when xcodes has no session the run stops with `needs_sign_in` (run `xcodes signin` in your terminal). One run at a time: a second while one runs is refused. Each step runs in its own process group; a cancelled call sends it SIGINT, then SIGTERM and SIGKILL 5 s apart. Per step `status`: `done`, `already_done`, `needs_terminal`, `needs_sign_in`, `failed`, `cancelled`, `not_run`; `licenses_accepted` (name, `license_id`, Xcode version and build, time) and every step (a failed one with its exit and reason) are logged to `<state dir>/tooling/setup/log.jsonl` (0600) |
| `tooling_policy` | Android | yes | download?(ask\|auto\|never), apply?(ask\|auto\|never), delete?(ask\|auto\|never), window?, lock?, snapshot_lock? | The approval policy for simee's tooling updates and cleanup (#863), per action class (download, apply, delete): `ask` (a person says yes: the CLI prompt or --yes, the MCP confirmation), `auto` (no prompt), `never`. Everything asks by default. `auto` takes effect only with a lock file naming the exact revisions (`snapshot_lock` writes one from what is installed, and never overwrites one; `lock` names another file): without one the class still asks, and `effective` says so. `apply` is auto only while no device uses the target, or inside `window` (HH:MM-HH:MM local; `none` clears), `delete` only for what nothing references or uses and the lock doesn't name; a pinned package is never changed. With no parameters it reads: the policy, what each class does now, the lock's drift from what is installed, and the pins |
| `tooling_pin` | Android, iOS | yes | item?, unpin? | Hold an installed package back from updates and cleanup (#863), like a package manager's pin: a system image's id, `platform-tools`, `simee-renderer`, or an iOS runtime build as `<os>:<build>` (`ios:23A343`, also held back from stage and cleanup). The SDK's own `emulator` package isn't managed, so isn't pinned. `unpin` releases it; with no `item` it lists the pins |
| `device_types` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | platform?; iOS: set? | List device types. Android: the hardware a new AVD follows (phone and tablet, the foldables pixel_fold and surface_duo, and the SDK definitions for Wear OS, TV, Automotive and Android XR's headset and glasses), each with its screen, the scale its dpi over 160; `create` takes its form factor, and a foldable's identifier as `device` |
| `create` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | name, platform?(ios\|android), form_factor?, boot?, admission?(ignore\|refuse), created_by?, companion?, kind?; iOS: device_type, runtime?(default: the newest installed runtime of the device type's OS; `26.5` and `iOS 26` match), profile?(slim\|automobile), set?; Android: lcd?(WxH[@DPI]), ram_mb?, heap_mb?, cores?, disk_mb?, system_image?(default: the newest installed image that fits the form factor, the host ABI first; an API level such as `36` takes the default tag and the host ABI; giving one implies platform android), install?, confirm?, accept_android_sdk_license?, device?(pixel_fold\|surface_duo) | Create a device. form_factor is checked against the device type (iOS) or the system image (Android) and shapes a new AVD. iOS: profile writes that set of daemons off before the first boot (`automobile`: wallpaper, widgets and Live Activities, as AutoMobile provisions a simulator; returned as `profile` with `applied` and `reason` on every runtime: `true` on iOS 18.6 and newer (measured to read the file), `false` when nothing was written (iOS 18.0, whose launchd doesn't read that file, or a failed write, also `preset_error`) and `null` on runtimes not measured (iOS 18.1 to 18.5, iOS 17 and older, tvOS, watchOS, xrOS), where the file is written but `boot` with the profile applies it for certain). Android hardware (#2515): lcd (`WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI`), ram_mb, cores, heap_mb (`vm.heapSize`) and disk_mb (the data partition) replace the form factor's defaults in the new AVD's `config.ini`, each checked against a range first. created_by tags the new device with who made it (`test`, `lane`: lowercase letters, digits, - and _), what `reclaim {created_by}` selects (#1495): an AVD's `config.ini` `simee.created_by`, a simulator's `storage_mark` tag; returned as `created_by`, and a tag that can't be written deletes the new device again. companion links the new device to that one as `link {devices, kind}` does (kind as there, inferred when left out), returned as `link`; the companion must exist first, and a link that fails deletes the new device again. Returns the device with `admission`, what booting it would do to the host (as `admission_check`); admission refuse fails fast, creating nothing, unless the verdict is admit. Android `install: true` (#2374) installs the system image first when it is missing, as `tooling_install` does (its download policy, free-space check and progress): the image needs a person's yes, so without `confirm: true` nothing is installed or created and the reply is `{needs_confirmation: true, install}` with what would be fetched; repeat the call with `confirm: true` after asking. The download also needs the package's license accepted (`accept_android_sdk_license: true`, or `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1`, or an acceptance remembered for the SDK root): without it nothing is installed or created and the reply is `{needs_license: true, install}` naming the license and its URL (as `tooling_install` does). `boot: true` boots the device once it is created, the way `boot` does (admission with the call's `admission` and `admission_timeout_s`, the boot recorded for `storage`, progress and cancel), and returns the boot's result as `boot`; a boot that fails leaves the device and says so |
| `delete` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device; iOS: set? | Delete a device. Every link it is in goes first (each peer's copy, CoreSimulator's pair), so none is left broken: returns null, or `unlinked` (the link ids) and `teardown` as `unlink` returns them when it had links; an unlink that fails leaves the device in place |
| `boot` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, companions?(false), timeout_s?, admission?(ignore\|refuse\|wait), admission_timeout_s?, ready?; iOS: env?, shaped?, settle?, settle_cpu_pct?, settle_window_s?, settle_foreground?(true), settle_timeout_s?, settle_trace?(false), profile?(slim\|automobile), set?; Android: audio?(false), camera_back?, camera_front?, balloon?, balloon_mib?, cold?, wipe_data?, gpu?, memory_mb?, cores? | Boot, wait for it. iOS: env (launchd's), shaped (net shaper), settle (CPU quiet), profile (daemons off), ready ui (+SpringBoard readable). Android: audio on host; camera_back/front link cameras; balloon frees guest memory, balloon_mib MiB held once settled; cold, wipe_data, gpu, memory_mb, cores: emu flags. companions: linked too, phone first. admission: refuse fails unless admitted, wait waits |
| `boot_many` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | devices?, concurrency?, timeout_s?, admission?(ignore\|refuse\|wait), admission_timeout_s?, park_spare?; iOS: clone_from?, count?, env?, shaped?, settle?(default true), settle_cpu_pct?, settle_window_s?, settle_foreground?(true), settle_timeout_s?, settle_trace?(false), profile?(slim\|automobile), set?; Android: first_port?(5554), balloon?, balloon_mib? | Boot several devices of one platform, at most `concurrency` at once (default: a quarter of the host's CPUs, at least 2), each as `boot` does (iOS: a slot is held until the device settles, unless settle is false); returns each device's timings or error, failed and unsettled counts, and the time until all were done. iOS: clone_from (a golden, see `golden_ensure`) and count instead of devices make count clones of the golden and boot those, each clone made in its boot slot just before its boot, so the first device doesn't wait for every clone (`cloned`: each clone made, its device, name and clone_s; a slot that never started makes none); a boot that fails as a whole deletes them again. A golden named in devices is refused. park_spare parks the last n devices of the list once they settle (each entry's `parked`, as `park` returns, or `park_error`; `parked` counts them; on Android each spare that booted is settled first, with `settled` and `settle_s` or `settle_error`). Android: each on its own console port from first_port up (within SIMEE_EMU_PORTS when set); balloon(_mib) as boot's. Returns `admission` for the devices not running yet (as `admission_check`): admission ignore, the default, only reports it; refuse fails fast unless the verdict is admit; wait paces the boots, starting as many as the host admits and asking again every 5 s, and returns `pacing` (each start and wait); devices not admitted within admission_timeout_s (600) are not started and fail with the reason. Linked devices listed together are one unit, phone first: admitted and paced whole |
| `park` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, force?(false); iOS: set?; Android: balloon_mib? | Park a booted, settled spare. iOS: SIGSTOP every process under its launchd_sim (never launchd_sim), pass after pass until none is new, recorded by pid and start time in simee's state, so it costs the host about no CPU (no memory: macOS compresses stopped processes only under memory pressure). Refused for a device that isn't booted, or doesn't settle within 30 s, unless force, and (busy) while a call on it runs in this process. While parked, a `simee serve` or `simee mcp` stops new processes every 5 s (elsewhere `note` says nothing does); a method that needs the device running unparks it first, info, screen and screenshot answer from the host with parked: true (processes answers as usual), and anything outside simee that talks to the device hangs. Pays off after about 5 minutes (docs/farm.md). Returns stopped, procs, passes, gone and stop_ms. Android (simee's emu, Hypervisor.framework): freezes the guest's clock (console `clock freeze`; settled means `settle` within 30 s), recorded in simee's state; info and thumbnail answer parked, anything else unparks first, and adb's shell hangs while parked. Returns frozen and stop_ms; balloon_mib inflates first, unpark lets it go |
| `unpark` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, ready?(true), ready_timeout_s?(30); iOS: set? | Unpark a device. iOS: SIGCONT each recorded process whose start time still matches, then any process under its launchd_sim still stopped, and drop the record. With ready, wait until none of its processes is stopped, it answers inside (its app list) and its resume burst is over. Returns parked (whether it was), continued, recovered, gone, cont_ms, parked_s, and ready_ms (null without ready) or ready false with ready_error. Android: `clock resume`, ready once adb's shell answers, then the guest's wall clock set to host time plus the skew recorded at the park (clock_stepped_ms, or clock_error); a record that can't be read is dropped and reported as record_error. A method that unparks first adds `warning` to its result when the readiness wait ran out or the clock wasn't stepped |
| `admission_check` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | platform(ios\|android), form_factor?(phone), count?(1) | Whether the host can take `count` more devices of a platform and form factor now: each one's predicted cost while booting and idle (CPU % of a core and memory: docs/benchmarks.md's numbers until this process has seen idle devices of the kind running, then this host's), what they would do to memory used and the 1-minute load, and an admit/hold/backoff verdict (the `host` verdict, which still applies, and the prediction: hold at 85% memory used or the host's load limit, back off at 95%) with every reason and how many of them are admissible now. `boot`, `boot_many`, `create` and `clone` return the same as `admission` |
| `scene_get` | Android, iOS | yes |  | The 3D device view's scene, which this process owns and the desktop draws (#156): `revision` (rises with every change), `camera` (`yaw` and `pitch` in degrees, `zoom` in stops, `pan_x` and `pan_y` in slot heights, `one_to_one` 0 to 1, `lens_mm`, `focus` (`screen`, `device` or a distance in mm) and `f_number`, null for a pinhole), `devices` (each device turned or with a hinge set: `flip`, `spin` in quarter turns clockwise, `hinge` in degrees), `duration_ms` (how long the last change should take, null for the view's own), `ease` (how it eases, null for the view's own) and `views` (the names `scene_set` takes) |
| `scene_set` | Android, iOS | yes | view?(three_quarter\|front\|side\|back\|face), yaw?, pitch?, zoom?, pan_x?, pan_y?, one_to_one?, lens_mm?, focus?(screen\|device), focus_mm?, f_number?, studio?, device?, flip?, spin?, hinge?, duration_ms?, ease?(linear\|in_out_cubic\|out_cubic\|in_cubic), reset? | Changes the 3D device view's scene (#156); what isn't given stays, and a value past its limit lands on it (pitch ±80°, zoom ±2 stops, pan_y ±0.5, pan_x ±2, less in a narrow window). `view` sets a saved view first, then `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y` and `one_to_one` override it. The camera's lens (#2156; a view keeps it): `lens_mm` the focal length (full-frame equivalent, 10 to 400; about 56.5, a 24° field of view, by default: a longer lens frames from farther away, so changing it face on is a dolly zoom), `focus` where it focuses (`screen`, the live screen's plane, the default, or `device`, the body's center) or `focus_mm` a distance from the eye, and `f_number` how wide it opens (1 to 64; 0, the default, is a pinhole with everything sharp). Each eases with the change, so a `focus` change over a duration is a focus pull. `scene_render` and `scene_record` draw an open lens's depth of field (16 draws across its pupil, averaged); `scene_locate` and the picker use the pupil's center, the same projection. `studio` (#2157) is `{key?, fill?, rim?, key_yaw?, key_pitch?}`: the studio light that lights the body, each light's strength as a multiplier (0 to 4, 1 as it always was) and the key turned (±180°) and tilted (±60°) from where it sits; it eases with the change and `reset` returns it. `flip` (turned over) and `spin` (absolute quarter turns clockwise, any whole number) are for the device `device` names (resolved like any method's, and it must exist). `hinge` (degrees, within the device's body's range; a foldable only) draws its hinge at that angle and folds the device there with `fold`, as the window's hinge drag does: the answer carries `fold`'s, or `fold_error` when it didn't fold (a device that isn't running), and the scene keeps the angle either way. `duration_ms` (at most 10000) asks the desktop to take that long to get there (and an iPhone Duo's fold to sweep that long), and `ease` along which curve (`linear`, `in_out_cubic`, `out_cubic` or `in_cubic`; without it the desktop picks: in-out from rest, out when it interrupts a motion); `reset` returns the default scene first. Returns the scene as `scene_get`; a change that changes nothing keeps the `revision`. The desktop follows the scene, and its own drags and keys write back to it |
| `scene_play` | Android, iOS | yes | script?\|demo?(phone_tour\|foldable_tour\|dual_screen\|row), device?, devices?, dry_run?, stop?, status? | A scripted run of the 3D scene (#254): a timeline of `scene_set` changes, each with a start and a duration, so a device rotates, flips, folds to hinge angles and flips while it folds, the way a product demo does. `script` is `{name?, device?, steps: [...]}` (or just the steps): a step takes `scene_set`'s `view`, `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y`, `one_to_one`, `lens_mm`, `focus`, `focus_mm`, `f_number`, `flip`, `spin`, `hinge`, `studio` and `reset` (a `focus` or `focus_mm` step is a focus pull over its duration), plus `environment` (the `environment` method's parameters) and `finish` (a `device_finish` finish, or its parameters), called for the step's device when the step starts (a headless `--scene-script` and `scene_record` refuse them), `duration_ms` (default 1000, at most 10000), `ease` (as `scene_set`'s), `at_ms` (when it starts; else when the step before ends), `with_previous` (starts with the step before: a flip while folding), `wait_ms` (a pause) and `device`. `demo` plays a built-in one: `phone_tour`, `foldable_tour` (closed, tabletop, flat and back, flipping mid-fold), `dual_screen` (through the tent and all the way back) or `row` (each of `devices` in turn). A `hinge` step folds the guest as `scene_set` does and the screen reflows; camera, `flip` and `spin` steps are only drawn. The timing is the plan's alone (one clock from the first call), so a run records the same way twice; the desktop follows the scene and eases each change. `dry_run` returns the timeline without playing it; `status` says how far the run is, and `stop` ends it at its next step (the scene stays where it is). One run at a time per process |
| `scene_record` | Android, iOS | yes | script?\|demo?(phone_tour\|foldable_tour\|dual_screen\|row), device, devices?, output, source?, dry_run?, stop?, status? | Renders a scene timeline to a video in software, with no window and no GPU (docs/research/3d-capture.md, gap 4): `scene_play`'s `script` or `demo`, on the take's own clock, so frame `i` is at `i / fps` and a take is the same on any host and any run, down to the MP4's bytes where OpenH264 encodes it (one encoder thread, so the host's core count can't change the slices; VideoToolbox's bytes are its own). Each step is applied at its planned time over its own duration and ease, starting from the scene `scene_set` keeps (which a take leaves as it is); each frame is `scene_render`'s picture of `device` at that moment (studio light, no environment). `output` is `{path?, frames_dir?, fps?(30, at most 60), width?(1280), height?(800), renderer?(auto\|software), codec?(h264\|hevc_main10\|prores_4444\|prores_4444_xq), bitrate?, crf?, supersample?(1 to 4, 2), png_depth?(8\|16)}`: `path` an H.264 .mp4 (VideoToolbox on macOS, OpenH264 on Linux and Windows builds with the `openh264` feature; without one the answer is `unsupported`), `frames_dir` a PNG sequence (`frame-000001.png`, ...), either or both. Master output (#3004): `bitrate` is the video's average in bits per second (100000 to 240000000; without it, about a fifth of a bit per pixel per frame, 1 to 40 Mbit/s) and `crf` a constant quantizer instead (0, the best, to 51; OpenH264 holds the quantizer at that value, VideoToolbox has no such mode and answers `unsupported`, a dry run too); give one, with `path`. `supersample` is the samples a pixel takes along each axis at any size (a 4K take is drawn in bands, so it supersamples as a small one does; 4 is 16 samples a pixel). `png_depth` 16 writes `frames_dir`'s PNGs at 16 bits a channel, the shading and the supersampled mean carried in floats (a live screen's picture is 8-bit). `codec` is what `path` is coded as: `h264` (an .mp4, the default), `hevc_main10` (an .mp4) or `prores_4444` and `prores_4444_xq` (a .mov), and needs `path` (a PNG sequence has none); ProRes is 12-bit 4:4:4 from the 16-bit picture, with no `bitrate` or `crf`; `hevc_main10` has no encoder yet and answers `unsupported` (give `frames_dir` with `png_depth` 16). A take whose peak memory (the size, `supersample`, the frames drawn at once and the encoder, estimated) is over four fifths of what the host has available is refused before it starts, a dry run too, and the answer says what lowers it. `renderer` "gpu" isn't built yet. `source` is what the screen shows: "synthetic" (dark glass, the default), "live" (the device's screen as it is when the take starts) or `{recording: <id>, from_ms?}` (that recording's frames, each the one at or before its time: a recording of `device`). Steps for another device aren't drawn (a warning says which). Answers `state` (`finished`, `stopped` or `planned`), `path`, `bytes`, `frames_dir`, `frames`, `rendered`, `fps`, `width`, `height`, `duration_ms`, `renderer` (the one that ran), `supersample`, `codec`, `bitrate` or `crf` (as asked, with `path`), `png_depth` (with `frames_dir`) and `warnings`. `dry_run` plans without rendering; `status` says how far the take is, and `stop` ends it at its next batch of frames, keeping the PNGs written. A take moves as the desktop window does: a motion restarts only when its target changes, so overlapping steps land at the same times in both (#2309). One take at a time per process |
| `scene_describe` | Android, iOS | yes | device, width?(1280), height?(800), hinge?; iOS: set? | One device's 3D scene as the desktop's 3D view frames it in a slot of `width` x `height` pixels (#156), from the scene `scene_set` keeps: `body` (the type's `id`, `name`, `source` published or generic with its `note`, `size_mm`, `foldable`, `hinge_range`), `finish` (`choice` as `device_finish` saved it, surfaces and colors), `environment` (as `environment` reads it), `camera` and `turn` (as `scene_get`), `placement` (the screen the frame shows on, its face, the body's roll in quarter turns and the hinge angle), `screens` (each screen's pixels, ppi, size and `rect_mm` on the body: left, right, bottom, top, mm from its center, y up) and `projection`: `view_proj` (16 numbers, column-major, world mm to clip space with depth 0 to 1), `eye_mm`, `fovy_deg`, `flat_screen` (where the flat view draws the screen: x, y, w, h) and `screen_corners` (the live screen's corners in the slot, null when it faces away). `hinge` (degrees, within the body's range) draws a foldable's hinge at that angle, else the one `scene_set` keeps for the device. A running device's screen size picks the screen (a folded foldable's cover) and the roll (landscape) |
| `scene_render` | Android, iOS | yes | device, width?(1280), height?(800), hinge?, transparent?, frame?(true), at_ms?, path?; iOS: set? | A software render of `scene_describe`'s scene as PNG (#156): the device's body in its finish under the scene's camera and turn, with the device's screenshot on its screen while it runs (`frame` false, or a device that isn't running: dark glass, and `frame_error` says why). On the stage's color, or `transparent`. PNG to `path`, else base64 in `png`, as `screenshot`; returns `body`, `frame` (whether the screen shows the device's) and `scene_revision`. `at_ms` draws the scene's last change that long after it set off, along its `ease` over its `duration_ms` (the window's in-out over 250 ms for none) from where the scene rested before it, and returns `progress` (0 to 1, eased); without it, where the change ends. Studio light only: none of `environment`'s glare or weather, and not the desktop's GPU pixels. Needs no window or GPU |
| `scene_locate` | Android, iOS | yes | device, x, y, width?(1280), height?(800), hinge?; iOS: set? | Where a point of `scene_render`'s picture lands on the device's drawn screen (#156): `x` and `y` are pixels of the `width` x `height` slot from its top-left, cast as a ray through the drawn body as the desktop's pointer is, so a tilted, turned, spun or half-folded device needs no case of its own. Returns `on_screen`; on it, `uv` (0 to 1 across and down the upright frame), `x` and `y` (the device's pixels, what `tap` takes) and `screen` (its `width`, `height` and `display`). Off the screen, or on one turned away, edge on or behind another part of the body: `on_screen` false |
| `scene_tap` | Android, iOS | yes | device, x, y, width?(1280), height?(800), hinge?, hold_ms?; iOS: set? | Taps the device where a point of `scene_render`'s picture lands on its drawn screen (#156): `scene_locate`'s pixel, then `tap` there, held `hold_ms`. Returns what `scene_locate` does. A point that isn't on the screen is refused and taps nothing |
| `farm_status` | Android, iOS | yes | iOS: set? | The farm on this host, shared by every simee process: `ceiling` (null: none), `running` and `devices` (every simulator and emulator running, as devices_usage labels them), `queue` (the boots waiting with admission wait, in order: position, pid, method, devices, state waiting or booting, waited_s, booting_s) and `headroom` (per platform, how many more phones the host admits now, ceiling included, and the verdict and reasons for one more) |
| `farm_ceiling` | Android, iOS | yes | ceiling? | Read or set the farm's ceiling: at most `ceiling` devices running on this host, for every simee process (0 clears it; none is set by default). Admission applies it: a boot past it is held (admission wait waits, refuse fails) with the reason. Returns ceiling |
| `device_lease` | Android, iOS | yes | device, action?(acquire\|renew\|release\|force\|observe\|unobserve\|status), owner?, ttl_s?, persist? | Who may change a device (#2461), on Android and iOS: a lease gives `owner` exclusive control of the device for `ttl_s` (default 60, at most 3600). `action` defaults to `status`; `persist` to false. While it is held, another client's mutating call on the device (any method that isn't read-only) is refused with `device_owned_by_other`, naming the holder and how long it has left; reads are never refused, and a device with no lease refuses nobody. A call acts as the holder by passing `owner` (every method takes it), and a socket connection that took the lease is the holder for its own calls. `acquire` takes it (the holder asking again renews), `renew` extends it from now, `release` gives it up, `force` takes it over from another holder (`previous` names it), `status` reads it. `observe` attaches the socket connection as a read-only observer: its mutating calls on a leased device answer `device_observer_read_only`. A lease ends at its ttl; one taken without `persist` also ends when its connection closes, and a session with no connection of its own (the CLI, MCP) holds by `owner` only, so its lease persists. The short input calls (`lease::ORDERED`: docs/api.md) on one device also run one at a time, in arrival order (a wait over 10 minutes fails with `device_busy`); no other method queues. The table is shared by every simee process of the user through a file under the state directory (docs/api.md "One table per host"). Returns device (its id), action, held, holder {owner, expires_in_s, persist}, previous (force), released (release), observers, observing. Simee's own state: no stock tool does this, so `backend` does not apply |
| `journal` | Android | yes | device, reveal? | What a lease's changes replaced (#2462), on Android: under a `device_lease`, a journaled setter reads the value it is about to replace and records it first; the first prior wins, so a second change keeps what the device had before the first. Lists the device's entries oldest first: seq, owner, kind (`setting:<namespace>:<key>`), key, method, backend_used (the path the setter ran on), state (applied, reverted, diverged, revert_failed) and prior and applied, redacted unless `reveal` (they can hold user data). `dirty` is true when an entry couldn't be put back. `journaled` names the methods that record (`settings` put and delete on Android so far) and `not_journaled` the setters that don't yet: their changes stay. A lease's end (release, force, ttl, connection) puts the priors back. The journal lives in the server process: a restart or a crash loses it. A revert that keeps failing is retried a few times with a growing delay, then the entry is `abandoned` and reported here; finished entries are pruned beyond 256, and a deleted device's are dropped. Returns device, holder, count, dirty, journaled, not_journaled, entries. Pure in-process state, so `backend` does not apply |
| `journal_revert` | Android | yes | device, to_seq? | Puts back what the journal recorded on a device (#2462), newest first, keeping the lease held; `to_seq` puts back only the entries after that seq. Each entry is compared with the device first: a value equal to what the change left is written back (or deleted, when the setting wasn't there); one already as it was counts as reverted; one someone else changed since is left alone and reported `diverged`. Each entry uses the path its setter ran on (native or stock) and falls back to auto when that path has gone; every step says which ran in backend_used. `backend` does not apply (it is the setter's own choice). Returns device, reverted (count), steps [{seq, kind, key, outcome (reverted\|diverged\|revert_failed), backend_used, error?}] |
| `highlight` | Android, iOS | yes | device?, shapes?, ttl_ms?(5000), append?(false), clear?(false), backend?(auto\|native\|stock) | Shapes drawn over a device's frames on the host (#2525), on both platforms: screenshots (`screenshot` with `highlights: true`) and Linux streams draw what this keeps (the desktop, and macOS streams and recordings, are still to come); the device, its windows and its observe tree never change, and no device call is made. `shapes` (at most 32) replaces what the device shows (`append: true` adds to it) and every shape ends `ttl_ms` from now (1 to 3600000, default 5000); `clear: true`, or an empty list, removes them; with neither it reads. A shape is `{type, bounds: {x, y, width, height, source_width?, source_height?}, color?, stroke_width?}` in the frame's pixels (a box given in another image's pixels, with `source_width` and `source_height`, is scaled to the frame; AutoMobile's camelCase names are accepted): `rect`, `circle` (the ellipse in the box), `hand_drawn_circle` (a wobbling circle around it, `seed?` picks the wobble) and `label` (`text` on a filled box of `color`). `color` is `#rrggbb` or `#rrggbbaa` (default red), `stroke_width` 1 to 64 (default 8). A bad shape is refused as `shapes[i]` with nothing changed. Kept per device under `<state dir>/highlight/` (private files) with the moment they end; a deleted device's go with it. Returns device, count, shapes, ttl_ms, expires_in_ms and backend_used. One path, simee's own host drawing: no stock tool draws over a device's frames, so `backend: stock` answers `unsupported` and says what is missing |
| `settle` | Android, iOS | yes | device, cpu_pct?, window_s?, foreground?(true), timeout_s?(600), settle_trace?(false); iOS: ready?(booted\|ui), backend?(auto\|native\|stock), set? | Wait until a booted device is quiet: its processes under cpu_pct (10) % of a core for window_s (10) s (foreground, the default: only foreground-QoS CPU counts), SpringBoard running; returns settle_s, cpu_pct, foreground_cpu_pct and background_cpu_pct, and cpu_s and background_cpu_s (CPU-seconds used since the first sample). Android: the guest's processes and kernel threads from /proc over adb, once a second on the guest's clock (the probe's own shell left out), all of it foreground (no QoS split: background_cpu_pct is 0), with sys.boot_completed and system_server running in place of SpringBoard; an "Application Not Responding" dialog in front fails it, naming the process (nothing dismisses it). settle_trace adds `trace`: the samples, and where 3, 5 and 10 s windows would have settled and come undone. iOS: ready ui first waits until SpringBoard's screen reads (native: as observe reads it, until SpringBoard shows a labeled button or an app is in front; stock: simctl bootstatus -b, then simctl io screenshot until it gives a PNG, which confirms a frame only, not that taps land; auto prefers native and takes stock only when native can't read at all, never after a timeout; iPhone and iPad only), then the quiet wait in what is left of timeout_s (one deadline for both; a single read may run past it); adds ui_ready and ui_s (from the call's start; in boot, after its settle wait), backend_used and fallback_reason after a fallback. A UI not readable in time fails settle with the last read and leaves boot's result with ui_ready false and ui_error |
| `profile` | Android, iOS | yes | device, name(slim\|automobile; automobile: iOS), undo?; iOS: set? | Turn a named set of daemons off on a booted device (iOS: disabled in its launchd database and stopped; Android: packages disabled for user 0, `pm disable-user`; both stay off across reboots), or with undo back on (iOS: from the next boot, except the jobs another applied profile holds or that were disabled before, returned as `kept`; a shut-down device's `create` preset is undone in its overrides file; Android: at once); returns how many changed, those that failed and those that weren't loaded (Android: not on this image). Android's slim: Device Health Services, Digital Wellbeing, Data Restore Tool, Google Partner Setup (saves CPU after a boot, not settle time). iOS's automobile: what AutoMobile turns off in every simulator it creates (PosterBoard, chronod, liveactivitiesd) |
| `clone` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, name, admission?(ignore\|refuse), created_by?; iOS: set? | Create a device as a copy of a shut-down one. iOS: a simulator (data, settings, apps; APFS clones of its files); Android: an AVD from a golden that has booted under simee (copy-on-write clones of its disks). A booted-once template's copies skip the first-boot work. created_by tags the copy as `create`'s does (#1495); the template's own tag never carries over. Returns the copy with `admission`, as `create` does |
| `golden_ensure` | iOS |  | device_type, runtime, name?, rebuild?(false), profile?(slim\|automobile), timeout_s?, settle_cpu_pct?, settle_window_s?, settle_foreground?(true), settle_timeout_s?, set? | The golden of a device type on a runtime in the device set (#1100): the device farm clones are made from (`boot_many {clone_from, count}`). Returns the recorded one while it is valid (`built: false`); otherwise creates it, boots it once until it settles, shuts it down and records it in `<state dir>/ios-goldens.json` with the runtime's identifier and build, the Xcode, the date and its UDID (`built: true`, `build_s`, the boot's timings). A golden whose runtime build changed, or whose device is gone, is stale: deleted and rebuilt (`replaced` says why); rebuild forces that. profile is the golden's recipe (#2736): its one boot runs with that launchd profile, so it stores what that profile's first boot leaves (slim on iOS 27.2: no MobileAsset downloads or wallpaper poster and widget state; the wallpaper is black and widgets are blank), and every clone inherits that data, not the profile's disables (boot clones with `profile` too). A golden built with another profile than the one asked for (none when absent) is rebuilt with it. One build at a time per host; a boot that doesn't settle deletes the device and fails. `devices` labels goldens, `tooling_inventory` lists them as `ios_golden`, `tooling_cleanup` never offers them and `boot_many` never boots one |
| `golden_list` | iOS |  | set? | The goldens recorded for the device set (`golden_ensure`): UDID, name, device type, runtime and build, Xcode, created_unix, and whether each can still be cloned (`valid`, else `stale_reason`) |
| `rename` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, name; iOS: set? | Rename a device, running or not (iOS: `simctl rename`; Android: the AVD's display name, its id staying). The name is trimmed, at most 100 characters, with no control, format or invisible character, not `booted`, a UDID's shape or any device's id, and unique among the platform's devices ignoring case |
| `export` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, to; iOS: set? | Pack a shut-down device into a portable bundle at `to` (a .tar file, else a new directory) with no host path in it: manifest.json and content-addressed chunks (1 MiB, BLAKE3, each LZ4-compressed; zero ranges stored as extents). Android: an AVD that has booted under simee (its simee disks, config.ini without host paths, boot.prop) and its system image's identity. iOS: the simulator's data directory (settings, apps and their containers, keychain) as data/, its directories, symlinks and modes in the manifest's tree, without the contents of Library/Caches and tmp (listed in `left_out`) or the symlinks an import refuses and the names holding an ignorable character (a zero-width joiner, a variation selector), which are dropped, a directory with its subtree, each listed in `dropped`, and its device type and runtime (identifier and build); only reads the device, refusing one that is booted or a `to` inside it. Captures disks, not RAM (resume is a cold boot). Records the device's links as hints (`links`: kind, its role, each peer's platform, name, form factor and system image or runtime); the link itself doesn't travel. Returns sizes, the identity and the secrets inventory |
| `app_export` | Android, iOS | yes | device, bundle_id, to, include?; iOS: set?; Android: root? | Pack one app into a portable bundle at `to` (a .tar file, else a new directory; the device bundle's format with `app` in its manifest): the parts `include` names (a list of binary, data, prefs, external; default binary and data; `keychain` is refused with the reason). Android (`bundle_id` is the package; `package` is accepted too): binary is the APK set (`pm path`, base and splits), data the app's data directory and external its `sdcard/Android/data` directory, as `tar` with each file's owner and mode in its headers, caches and the `lib` link left out, any link that leaves the app's files and any path a bundle can't hold dropped and listed in `dropped`; prefs only `shared_prefs`. The files are reached with `run-as` for a debuggable app, otherwise as root (adbd's, `su 0`, or `adb root` only with `root: true`); a release app on an image with no root is refused, and the answer's `access` says which way was used. At most 512 MiB a part. iOS: the app's bundle container (the signed .app), data container and the group containers it is entitled to, as the device lays them out, less each container's Library/Caches and tmp contents and its metadata file; prefs is Library/Preferences alone; a system app has no binary to export. Needs no shut-down device; stop the app first for a consistent copy (a file that changes while it is read fails the export). The bundle's `secrets` lists each part that can hold sign-in state, each excludable by leaving it out of `include`. Returns the parts, version, access, sizes and `dropped` |
| `app_import` | Android, iOS | yes | device, from; iOS: set?; Android: root? | Put the app a bundle `app_export` wrote into this device, of the same platform: the app is stopped, its binary installed when the bundle has one (Android: `adb install-multiple -r`, so the signature check stands; iOS: `simctl install` on a booted device), its data replaced and its preferences laid over. Android: each part is read back through the same gate as the export (a path or link that leaves the app's files is dropped and listed in `skipped`), the data directory is emptied but for `lib`, the tar unpacked as `run-as` or root, then, as root, every file given the destination's own uid (the uid differs per device) and relabeled with `restorecon`; refuses a device whose API level is older than the export's, and an app that is neither in the bundle nor installed. iOS: finds the destination's own containers by the identifier in their metadata (a container's UUID belongs to its device), starts the app once when it has no data container yet, replaces what is in each, keeps the device's metadata files, and skips a group container the device doesn't have yet (`skipped`); refuses an older iOS than the export's. Returns what was applied, skipped and installed |
| `import` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | from, name, created_by?; iOS: set?; Android: allow_mismatch?(false) | Create device `name` from a bundle `export` wrote, on the platform its manifest names (`platform` only checks it). Checks every chunk and file hash and writes nothing unless it all succeeds. Android: finds the system image by content (API, tag, ABI, revision, BLAKE3 of its images, fingerprint) and refuses, naming what to install, when none matches (allow_mismatch: use another installed revision of the same API, tag and ABI, named in `mismatch`); drops config.ini keys holding host paths (listed in `dropped`); keeps the exported device's guest identity (ro.serialno, android_id). iOS: finds the runtime by identifier and build and refuses, naming what to install, when it isn't installed; creates a simulator of the bundle's device type on that exact build in the set and puts the bundle's data directory in as its own (a new UDID; the keychain and app data come along). Before it makes the device, it refuses a tree with a path or symlink target holding an ignorable or format code point (a zero-width space, a bidi control), a target over 1023 bytes, two paths that are one on a case-insensitive volume (case, ß and ss, and Unicode normalization folded) or a path under a symlink in any such spelling, and a symlink that resolves out of data/ (following the tree's own symlinks, at most 32, only as the tree spells their names) or to a host path: an absolute target, compared folded with // and . collapsed and /System/Volumes/Data read as /, under or holding /Users, /Volumes, /tmp, /var/tmp, /var/folders (or their /private forms), /Library/Caches, /opt/homebrew, /Applications or /.vol, or with a `..`. It writes nothing through a symlink. An iOS bundle carries app executables and data its apps trust: import one as you would run its code. Links nothing: the bundle's link hints come back as `relink_hints`, to `link` again. created_by tags the new device as `create`'s does (#1495), returned as `device.created_by`; the bundle's own tag never carries over |
| `shutdown` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device; iOS: set?, force? | Shut down. iOS: a device stuck in Creating, Shutting Down or Unknown answers with its state and a way out; force: true asks the service whatever the state, then stops what is left of the device's launchd_sim tree, re-parented ones too (up to 42 s): swept (stopped after the service's call), killed (of those, by SIGKILL) |
| `erase` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device; iOS: set? | Erase content and settings (shut down first). Android: simee's user data (the userdata, cache and metadata disks in `<avd>/simee/`) is removed and cloned again from the image's golden when one has the AVD's shape, so the next boot is warm; without one the next boot is a first boot. The AVD keeps its name and config, and the stock emulator's own files are left alone (its `-wipe-data` clears them) |
| `reset` | Android, iOS | no: a physical device isn't an AVD: simee creates, boots and manages only its own emulator images | device, action?(capture\|apply\|status\|forget), keep?, keep_driver?(true); iOS: set? | Return a booted device to its baseline between sessions, in place: no clone, boot or erase. `capture` records what the device holds in `<state dir>/baselines/<platform>/<id>.json` (Android: its third-party packages and the settings provider's system, secure and global rows; iOS: its installed apps) and returns apps, settings_rows and capture_ms. `apply` (the default) reads the device again and uninstalls each app installed since, clears each baseline app's data (Android: `pm clear`; iOS: the app stopped and its data container emptied, its layout kept), puts back each settings row that changed and deletes each added since (Android, through simee's settings agent where it runs, else adb's `settings`). The AutoMobile driver (`sim_core::device_baseline::AUTOMOBILE_DRIVER`: the Android CtrlProxy APK, the iOS host app and its XCTest runners) is left alone unless keep_driver is false, and keep lists more apps left alone: never uninstalled or cleared, and on Android the settings rows they changed since the capture stay as they are (their entries added to enabled_accessibility_services, enabled_input_methods and the other component lists, a default_input_method naming one now, and the rows that go with those: accessibility_enabled, selected_input_method_subtype); a row that named one only at the capture goes back to the baseline's. A step that fails doesn't stop the rest: it is listed in failed. Returns clean (no failure and no baseline app gone), uninstalled, cleared, missing (baseline apps gone, which a reset can't reinstall), settings_put, settings_deleted, ignored (system-managed Android rows that changed on their own, left alone and not counted against clean: `sim_core::device_baseline::ANDROID_SYSTEM_MANAGED`), kept (installed apps left alone), kept_rows (changed rows left as a kept app's), failed and read_ms, apps_ms, settings_ms, reset_ms. `status` returns the plan (at_baseline, plan) without changing anything; `forget` drops the record, and so do `delete` and `erase`. Every changed row is restored, not only those a session changed: a restore scoped to the session's own changes comes with the mutation journal (#2462). iOS settings, app group containers, the keychain and files outside the apps aren't reset: `reset_keychain`, `privacy` and `erase` cover those |
| `link` | Android, iOS | yes | devices?, kind?(watch-phone\|car-phone\|headset-phone\|network), ports?, active?, link?; iOS: set? | Link devices that work together. kind is inferred from the form factors (watch + phone: watch-phone; vision + phone: headset-phone); other form factors are refused, naming each device. iOS watch-phone: a CoreSimulator device pair (as `simctl pair`), kept in the device set, so it outlives the server and a host reboot; a watch already paired with another phone is refused; active true makes it the phone's active watch (as `pair_activate`). Android watch-phone (Wear OS, both running, the phone first): the phone forwards a host port to the companion app and the watch reverses to it (`adb`), then the companion pairs; a consent screen on the phone leaves it pending, with needs saying so; saved in links.json (port, node), the bridge rebuilt when a device boots or the server starts; active is ignored. headset-phone (a visionOS or Android XR headset with a phone of the same platform): saved in each member's links.json; on iOS mechanism network (simulators share the host's network: a port one listens on is 127.0.0.1:<port> in the other); on Android mechanism net-forward: ports ({"<device>": [8080]}) names the ports members listen on, each forwarded to a host port (`adb forward`) that the other device dials at 10.0.2.2:<host_port> (the host at 127.0.0.1); linking again adds a forward a stopped member lacked and forwards a dropped one (a reboot, an adb server restart) again on its saved host port, never another (the peer dials it): when something else holds the port the link is broken and `link` says so (`unlink` and `link` again for a new port). Android XR glasses with an Android phone get mechanism bt-netsim: each member's emu bridges its Bluetooth to the link's own netsimd at boot (a running member restarts to join; pending until both did), then the phone's Glasses app pairs them (needs says how; bluetooth: group, each member's address, paired). network (kind network, 2 to 16 devices of either platform, each a peer): saved in each member's links.json; mechanism net-forward when one is Android (ports names Android members only: a simulator listens on the host's network, 127.0.0.1:<port> to simulators and 10.0.2.2:<port> to Android ones), else network (simulators alone: nothing forwarded). Android Automotive links are not yet (#439). Linking devices that are linked returns their link; link (an id) names an existing one. Returns `link`: id (a pair's UUID, or lnk-…), kind, mechanism (coresim-pair, network, net-forward, adb-forward, bt-netsim), state (active: both booted and, for a pair, connected; pending: a member is shut down, the pair isn't connected yet or a port isn't forwarded; broken: a member is gone; Wear OS: a member not running or the bridge down) with reason, needs (Wear OS and bt-netsim: what a person must do), since, active (watch pairs; null otherwise), members (device, name, platform, role, running) and, for net-forward, forwards (device, port, host_port) |
| `unlink` | Android, iOS | yes | link?, device?, kind?; iOS: set? | Remove a link (link, an id) or every link of device (of kind). iOS watch pairs: CoreSimulator unpairs it (as `simctl unpair`) and may shut the watch down and erase it while doing so. headset-phone: its forwards are removed and every member's copy. Wear OS: the bridge is taken down; a stopped member keeps a tombstone its next boot applies. Returns unlinked (the ids) and teardown, one entry per link: id, and for a pair watch and shut_down (the watch ran and was shut down); error when a step failed; an `error` beside them when a lock timeout or another step stopped the rest of a `device` unlink (the links already unlinked are still listed) |
| `links` | Android, iOS | yes | device?, kind?, state?(pending\|active\|broken); iOS: set? | Every link (of one device, of a kind, in a state), each as `link` returns it, its state derived now from the device set, the saved links and whether each member runs (no device I/O, except that a Wear OS pair is read from its guests: a bridge the adb server dropped shows as broken, and link_status rebuilds it) |
| `link_status` | Android, iOS | yes | link?, device?; iOS: set? | One link (by id, or the one device is in) as `links` shows it, probed now, with checks, each with ok and detail: whether each member exists and runs; for a watch pair whether CoreSimulator has it connected and whether it is the phone's active watch; for a headset-phone on iOS the host network; for net-forward whether each forward is still the adb server's and whether something in the device listens on its port (a forward gone or a port nothing listens on yet leaves it pending; a gone forward whose host port something else now holds leaves it broken); for a Wear OS pair the bridge (rebuilt first when both run and it is gone) and whether the phone lists the watch connected |
| `perf_series` | Android, iOS | yes | device, metrics, app?, from?, to?, last_s?, step_s? | A device's recorded metrics over a window (Unix ms; default the last 900 s), with overlapping records |
| `perf_metrics` | Android, iOS | yes | device? | Recorded metrics per device and the span of each tier |
| `perf_records` | Android, iOS | yes | device?, kind?, app?, from?, to? | List performance records (traces, hangs, audits) |
| `perf_record` | Android, iOS | yes | id | One performance record's manifest |
| `perf_record_open` | Android, iOS | yes | id | Open a performance record's artifact in its tool on the host |
| `perf_record_delete` | Android, iOS | yes | id | Delete a performance record |
| `mem_artifacts` | Android, iOS | yes | device?, bundle_id?, kind? | List the heap dumps and reports the memory tools kept (an Android hprof, an iOS memgraph, a report's text), newest first: each with its device, app, kind, tool, time (Unix ms), size and host path, and the total against the budget (`SIMEE_MEM_ARTIFACTS_GB`, 4: the oldest go first). kind is hprof, memgraph or mem_report |
| `mem_artifact` | Android, iOS | yes | id, content?, max_bytes? | One kept memory artifact: its manifest and host path, and with content (the default) its text (a report, at most max_bytes, 1 MiB by default) or its bytes as `base64` (a dump within max_bytes), else a note to read `path` |
| `mem_artifact_delete` | Android, iOS | yes | id | Delete a kept memory artifact and its file |
| `perf_retention` | Android, iOS | yes | raw_h?, mid_d?, long_d?, records_gb? | Read or set how long performance data is kept; setting deletes what the new limits drop (`records_gb: 0` every record) |
| `perf_check` | Android, iOS | yes | device, budget \| baseline, app?, from?, to?, last_s?, fail_on?(error\|warning\|never), tolerance?, min_samples?(10), allow_inexact?, max_host_load?(1.0), form_factor?, platform?(ios\|android) | Hold a window of a device's recorded metrics to a budget (TOML or JSON, inline or a path) and/or a saved baseline: each rule's value, limit, baseline delta and verdict (pass, warn, fail, not_evaluated with why), and an overall verdict; a failed check is kept as a budget_breach record over the window |
| `perf_baseline` | Android, iOS | yes | device, name, from?, to?, last_s?, metrics?, app?, ttl_d?(30), weight?, replace?, max_host_load?(1.0) | Save a window's statistics per metric, with their noise, as a named baseline perf_check compares with; an unexpired one of the same name takes the window folded in at `weight` (0-1], and is refused otherwise unless `replace: true` starts it over; trusted for `ttl_d` days |
| `perf_baselines` | Android, iOS | yes | device?, name? | List saved baselines (one device's), or one baseline's statistics with `name` |
| `screen` | Android, iOS | yes | device, display?(main\|outer\|inner\|carplay\|car); iOS: set?, panel? | Screen size in pixels: the space tap, swipe and touch take, upright as screenshot is (iOS panel: unturned) |
| `safe_area` | Android, iOS | yes | device; iOS: set? | The screen's safe area for its orientation now: insets (top, left, bottom, right) and the cutout's bounding rects (cutouts) in the screen's pixels as it shows (width, height, rotation), with insets_pt and cutouts_pt in points (iOS) or dp (Android) at scale pixels each, and source: os (Android: the window manager's insets state over adb, the largest status bar, navigation bar, caption bar or cutout inset per side, as an app's systemBars() \| displayCutout() gets; cutout_path the cutout's own path and bounds), measured (iOS: what a full-screen app's safeAreaInsets and UIScreen's exclusion area were on a booted simulator of the device type, on the runtimes in measured_on, with a note on another runtime; iOS computes them inside an app, out of a host's reach) or model (simee's screen model, with a note saying why) |
| `screenshot` | Android, iOS | yes | device, path?, display?(main\|outer\|inner\|carplay\|car), scale?, max_size?, format?(png\|jpeg\|raw), quality?, simulate?(protanopia\|deuteranopia\|tritanopia\|achromatopsia\|blur), severity?, highlights?(false), backend?(auto\|native\|stock); iOS: set? | PNG to path, else base64 in `png`; display car: Android Auto's head unit, see car_start. For an agent, a scaled JPEG (max_size 1024, format jpeg) is a small fraction of the full PNG: scale (0-1] or max_size (longest side, 0: full) shrinks it, format jpeg (quality 1-100, default 80) puts the bytes in `jpeg` and adds `format`; format raw (#121) skips the encode: tightly packed 8-bit RGBA rows, top first, in `raw` (a file at `path`), with `pixel_format` rgba8 and `stride` (bytes per row), and over a binary reply the bytes follow the line; a resized image adds image_width and image_height, while width and height stay the screenshot's full size, upright (tap and swipe take `screen`'s units, which differ on a folded Android foldable). simulate shows the screen as a viewer with that color vision or low acuity (blur) sees it, computed on the host, the same on both platforms; severity 0-1 (default 1) scales it. highlights: true draws the device's live `highlight` shapes over the image (before it is scaled) and adds `highlights`, how many. backend: native (console, framebuffer) or stock (adb screencap, simctl io; main display only) |
| `thumbnail` | Android, iOS | yes | device, refresh?(false), max_size?(240), path?; iOS: set? | The device's last frame at low resolution, kept on disk so a device that is shut down still shows what it last looked like (the desktop's grid): a PNG at most max_size (16-1024) pixels on its long side, base64 in `png` or written to path, with captured_ms (unix ms), age_ms and label ("12 s ago", or "no frame yet" with no png when none was kept), and running. A running device with no kept frame is captured first; refresh captures it first anyway when the device is running (Android under simee: one frame off its display socket at that size; iOS: its display's surface, leaving a parked device parked) and never boots one: on a device that is off it answers with the kept frame and refresh_error. shutdown keeps the last frame first. Kept in simee/thumbnail.png in the AVD's directory (Android) or thumbnails/UDID.png in simee's state directory (iOS) |
| `wait_idle` | Android, iOS | yes | device, quiet_ms?(300), timeout_ms?(10000), after_input?(true), screenshot?(false), path?; iOS: display?(main\|outer\|inner\|carplay), set?; Android: bundle_id?, backend?(auto\|native\|stock) | Wait until the screen is still: no frame has changed it for quiet_ms, at most timeout_ms (fails if it kept changing). iOS follows the display's frame callback and surface seed, reading no pixels while nothing is presented; where the seed ticks on a still screen (iOS 26.5, 10 times a second) a content hash decides. Android reads a frame count every few ms: native, emu's count of the frames the guest posts (every window, over its console; simee's emu only); stock, the app's own frames rendered (`dumpsys gfxinfo`, one adb shell a read, every 50 ms) for bundle_id or the app in front, so another process's animation (the launcher's, System UI's) isn't seen; auto prefers native. Within 500 ms of an input simee sent the device (tap, swipe, scroll, key, button, type, ...), it also waits for a change after it, the input's first frame, at most until 500 ms after the input, so the old screen isn't answered as still; after_input=false skips that. Returns waited_ms and frames (changes seen), first_frame_ms after an input (ms from it to its first frame; null when none came), on Android backend_used, fallback_reason after a fallback and bundle_id on the stock path, and with screenshot the still screen as screenshot returns it (path, else base64 in `png`) |
| `frames` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, window_s?(5); iOS: set? | The always-on frame monitor (host-side, nothing runs in the device): frames presented per second over the last second (fps), and over the last window_s (at most 10) the frame count, interval percentiles within animations (interval_p50/p95/p99_ms), long frames (over 1.5 vsyncs while the screen kept changing), idle_s and jank (none, some: 1 or more long frames, bad: 5 or more); idle is true when nothing was presented in the last second. Android: every frame the guest posts, stamped by emu (simee's emu only); iOS: the framebuffer's frame callback, monitored from the first call for the device (which waits 1 s) while it stays booted. On iOS 26.5 the callback ticks 10 times a second on a still screen |
| `frame_stats` | Android, iOS | yes | device, bundle_id?, pid?, window_s?, refresh_hz?, reset?; iOS: set? | An app's own frame report, read only when asked (Android: at most every 5 s per app, repeated reads share the read and age_ms says how old; iOS reads its stream's last window each call): Android's `dumpsys gfxinfo` for the foreground app or bundle_id (total and janky frames, percentiles, missed vsyncs, slow UI thread, deadline missed, since the app's stats were last reset; no frames since: percentiles and janky_pct null; reset (Android's): true zeroes them after the read, uncached). iOS (bundle_id or pid, which must be running; window_s, 10 s by default, and refresh_hz are iOS's): the same fields from Core Animation's Commit signposts in the device's unified log, read by one `log stream --signpost` that the first call starts (and waits up to 3 s on) and that stops after 2 minutes without a call: a frame is the interval between two commits, janky is one over 1.5 vsync periods (refresh_hz, 60 unless given), missed_vsync is round(interval / period) - 1 of those, slow_ui_thread counts UIKit UpdateSequences longer than a period; adds hitch_ms (time over the period), worst_ms, idle_gaps (gaps of 250 ms or more are an idle app, not frames), covered_s and streaming_s. high_input_latency, slow_bitmap_uploads, slow_draw_commands and deadline_missed are absent, named with their reasons in `unavailable`. Instruments' Animation Hitches doesn't run on a simulator |
| `stream_start` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, whip_url, token?, fps?(30), max_size?(1280), bitrate?(2500000), audio?(false), input?(false), own_encoder?(false); iOS: set? | Stream the screen as H.264 over WebRTC to a WHIP endpoint (plaintext http to a loopback host only, e.g. MediaMTX's `http://127.0.0.1:8889/<path>/whip`), with token as its bearer token; max_size caps the longest side (0: full size), bitrate is in bit/s; input offers the `simee-input` data channel, whose touches, keys, text, buttons, rotations, folds and scrolls reach the device (a server that refuses the data channel, as MediaMTX does, gets the stream without it: the result's input is false and input_note says why). One stream per device and URL, living in this process (`simee serve`) on a 30 s lease that stream_status renews: a stream nobody renews is stopped. Streams on one device share one encode: a stream that omits fps and max_size joins the running encoder and takes its values, one that asks for others (or own_encoder: true) gets its own. Returns stream_id, whip_resource, whep_url (where a viewer plays it: the WHIP URL's `/whip` segment as `/whep`, absent for other paths; stream_status carries it too), lease_ttl_s, shared (joined an encoder already in use), fps and max_size in force (null: full size) and, when not shared, the reason (and, with input, whether it is on). Encoded on macOS by VideoToolbox (iOS and Android devices) and on Linux by OpenH264 in a build with `--features openh264` (Android devices only); audio isn't streamed yet |
| `stream_status` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | stream_id | A stream's state (starting, running, ended and why), its stages in the order reached (requested, first_encoded_frame, whip_connected, ended; ms since requested) and stats (encoded, sent, keyframes, bytes, fps, bitrate_bps, the publisher's bitrate_estimate_bps, the viewers' pli and fir keyframe requests, input events and errors) and whep_url (as stream_start returns it, absent for a WHIP URL without a `/whip` segment); renews its lease |
| `stream_stop` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | stream_id | Stop a stream: ends its encode loop and sends the WHIP DELETE; its last status, with deleted |
| `streams` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device?; iOS: set? | This process's streams (or one device's), each as stream_status shows it, without renewing a lease |
| `record_start` | Android, iOS | yes | device, video?, lease_s?(120), keep?, logs?(true), audio?(false); Android: backend?(auto\|native\|stock); iOS: set? | Record the screen into `recordings/<device>/<id>/` (under the perf store's directory), `video` being {fps?(30), max_size?(1280; 0: full size), bitrate?(2500000)}: H.264 in 2 s fMP4 segments (`video/init.mp4`, `seg-N.m4s`, `index.jsonl`) with a manifest kept current while it runs. A recording shares the device's one encode with any stream (and other recordings) in this process: it takes the encoder's fps and max_size unless `video` asks for others, which is refused (stop what uses it, or record at what is in force). Returns once the first init segment is written: id, lease_token, state, shared_encoder, fps and max_size in force. lease_s (default 120; 0: none) is how long it lives without record_status {id, lease_token}, the only call that renews it; keep (default true) pins it against pruning; logs (default true) reads the device's log sources into `logs/<source>.jsonl` on the recording clock (Android: `adb logcat` stamped on the guest's monotonic clock, mapped through an adb clock pair read at start and checked again at stop; iOS: `log stream --style ndjson`). audio (default false) records the device's audio output into `audio/` (s16le PCM segments placed by the host time of their first sample, gaps left as gaps; the transcode muxes them into the WebM as Opus), beside any audio_capture_start: iOS through a process tap of its own, macOS 14.2 or later, as the audio tools; Android through a hold on emu's audio tee (simee's emu only), each buffer stamped with the host time the sound card plays it. Living in this process (`simee serve`, the desktop, the CLI, `simee mcp`); ended with record_stop, its lease or the process's exit. Encoded on macOS by VideoToolbox (iOS and Android devices) and on Linux by OpenH264 in a build with `--features openh264` (Android devices only). Android has two paths (`backend`, #3436): native is the above (emu's display socket); stock runs `adb shell screenrecord --bit-rate <b> --size <WxH> --time-limit 180`, starts the next file when one ends, and on record_stop pulls them and cuts them with the host's ffmpeg into the same 2 s segments (an error names ffmpeg when the host has none), so every reader reads either. `auto` takes stock on an emulator with no simee display socket (the stock emulator). The stock path has no lease, shared encoder, logs, audio or events (lease_token and lease_s are null; `video.fps`, `lease_s`, `logs` and `audio` are ignored), takes `video.max_size` and `video.bitrate`, and its frame times are the device's own; it answers backend_used and, after a fallback, fallback_reason |
| `record_stop` | Android, iOS | yes | id \| device; Android: backend?(auto\|native\|stock); iOS: set? | Stop a recording started in this process: seals its last segment and completes the manifest, which it returns (stopping a stopped recording returns it again). With device instead of id it stops nothing: the error names the device's recordings, and how to disarm its ring. Android (#3436): a recording stops on the path that made it, so `backend` only checks it: a stock recording gets SIGINT to its `screenrecord` (which finalizes the file), the pull and the cut into segments, and the answer says backend_used |
| `record_status` | Android, iOS | yes | id \| device, lease_token?; iOS: set? | A recording's state, time on the recording clock, bytes and segments written, frames the shared encoder dropped for it, and the lease left. With id and its lease_token it renews the lease; by device (it answers {ring, takes}) or with an id and no token it only reads, so a poller can't keep an abandoned recording alive. A finished recording answers from its manifest |
| `record_mark` | Android, iOS | yes | id \| device, label; iOS: set? | Append a marker with label to a running recording's events at the recording clock's now (every running recording on the device with `device`, which also marks the device's ring, so a clip saved later carries it); returns its t_ns |
| `record_ring` | Android, iOS | yes | device, seconds?, bytes?, logs?; iOS: set? | The device's always-on ring: the last `seconds` (5 to 600) of its screen, events and (with logs, off unless asked: its log sources' cost per device isn't measured yet, #1059) log lines kept in memory, for record_save to keep. seconds arms the ring (again: resizes it; nothing arms one implicitly), 0 disarms it, and without it the call reads {armed, seconds, bytes, fill, owner, note?}. bytes is its memory budget (default 48 MiB, video plus tracks), which admission counts. No lease and no id: it lives in memory in the device's recorder owner, which must be a long-lived process (`simee serve`, the desktop, `simee mcp`), and is gone when that process exits. It shares the device's encoder at the recorder's defaults (30 fps, max_size 1280, 1 s GOP) |
| `record_save` | Android, iOS | yes | device, seconds?, label?, keep?; iOS: set? | Write what the device's ring holds (its last `seconds`, or all of it) as a new recording (origin ring_save, keep false unless asked; label is the origin's reason) whose clock starts at the oldest segment kept; capture goes on. Refused over the recordings quota or the transcode backlog, as record_start is |
| `recordings` | Android, iOS | yes | device?, limit?, cursor? | The recordings on this host, newest first, as {recordings, next_cursor}: id, device, state, origin, keep, label, span, video and markers each. device is a device id as the perf store names it; with limit, pass next_cursor back as cursor for the next page |
| `recording` | Android, iOS | yes | id, keep?, label? | A recording's whole manifest (readable while it is written); keep pins it against pruning (true) or unpins it (false); label names it (an empty label clears the name) |
| `recording_events` | Android, iOS | yes | id, track(events\|logs\|network\|perf), source?, from_ns?, to_ns?, q?, limit?(100, at most 1000), cursor?, reverse?, reveal? | A page of one track of a recording, rows in time order (`rows`, each the track's line as it was written) with `next_cursor`: events (input, device, app, markers), logs (`source` picks one log file when there are several), network (flows) or perf (samples). from_ns is inclusive and to_ns exclusive, in nanoseconds on the recording clock; q is a case-insensitive substring of the row's text (an event's type and arguments, a log's tag and message, a flow's method and URL, a sample's metric). Pass next_cursor back as cursor for the next page; with reverse the page is the newest rows before the cursor (still oldest first), to page back from a time. Secrets are redacted (arguments, log messages, credential headers and secret query values) unless reveal is true, which a read-only client can't ask for and everyone else confirms |
| `recording_frame` | Android, iOS | yes | id, t_ns, max_size?, scale?, format?(png\|jpeg), quality?, path? | The screen at a time in a recording, as screenshot returns it (written to path, else base64 in `png`), with `t_ns` of the frame actually shown: the last one at or before the time (the first for an earlier time, the last for a later one), `requested_t_ns` and `source` (segments or webm). H.264 segments decode with OpenH264 (a Linux or Windows build with the openh264 feature) or the host's ffmpeg; a WebM needs the host's ffmpeg; without one the answer is `unsupported` and says what to install. The last 8 decoded frames are kept in this process |
| `recording_attach` | Android, iOS | yes | id, record_id? \| path?, kind?, t0_ns?, t1_ns?, name? | Attach a capture to a recording: a perf record's artifact (`record_id`, from `perf_records`: a Perfetto trace, an xctrace bundle, `ui_updates.json`, a heap dump, a memgraph, a budget breach) or a file or directory on this host (`path`; links aren't followed), copied into the recording's `attachments/` under `name` (default: the file's own name, numbered when taken; one plain file name of letters, digits, `.`, `_` and `-`) and listed in its manifest with `kind` (default: the record's; required with `path`: lowercase letters, digits, `_`, `-`) and its range on the recording clock, `t0_ns` and `t1_ns` (default: the record's `[t0, t1]` through the recording's clock snapshots, else the whole recording). A record's file is hard-linked when the perf store and the recording share a filesystem, so the store's retention can't take it away; the same record attached twice is one attachment. Works on a running recording too, and the perf store's own data is never changed. Records the perf store commits while a recording of the same device is running (Perfetto traces, xctrace, `ui_updates`, heap dumps, memgraphs, budget breaches) are attached the same way, without a call. A `path` copy stops at 256 MiB and 10000 files and directories and is refused past them, and isn't offered over MCP (a record is). A range's end past the recording is cut to it, and a start past it is refused. Answers {id, attached, attachments} |
| `recording_export` | Android, iOS | yes | id, format(har\|perfetto\|automobile_plan\|webm\|bundle), path, range?, redact?, reveal?, replace? | Write a recording out as a file at path (replacing what is there unless replace is false, which refuses an existing file with `already exists` and never renames over it; readable by its owner only), never changing the recording. `har` is the recording's network flows as HAR 1.2: one entry per flow with its start dated from the recording clock's wall time, sizes and timings; a flow line holds no bodies, so none is written. range is {from_ns?, to_ns?} on the recording clock: the flows that overlap it are kept, those cut by it marked `_simee.clipped`. `perfetto` is the whole timeline as a Perfetto trace for ui.perfetto.dev: a track per lane (input, device, app and marker events as slices and instants; network flows as slices of the method and URL; log lines per second as a counter with an instant per error; perf samples as counters with their unit; attachments and the video's segments and keyframes as slices) on a clock snapshot that ties the recording clock to the host's; range keeps what overlaps it. `automobile_plan` is the input events (tap, swipe, type, key, button) as an AutoMobile test plan in YAML, one step each in time order (tapAt, swipeAt, sendKeys, pressButton; iOS coordinates in points); a gap of 500 ms or more is a `# wait` comment, as AutoMobile has no sleep step; typed text and keys are placeholders (`${TYPED_TEXT_n}`, `${KEY_n}`) unless reveal, so a plan with a `redacted_text` warning doesn't run as is; a recording with no such event is refused. `webm` is the video (and audio) the transcode kept, as a WebM: no range copies the file byte for byte, a range is a stream copy by the host's ffmpeg at low priority (never a re-encode) from the keyframe at or before range's start, so the answer's start_ns says where it begins on the recording clock, and duration_ns how long it runs; a recording whose video is still H.264 segments (or whose transcode failed) answers `unsupported: transcode pending` with its state; the video is never redacted: reveal and redact do nothing to it and warnings has video_unredacted. `bundle` is a redacted copy of the whole recording as one tar archive under `<id>/`: its manifest (redaction {state: redacted, rules, tracks, omitted} and the rows it holds counted), every track (events, logs, network flows, perf samples) bounded by range, redacted, the video as it is (video_unredacted is always in warnings) and the attachments only with reveal, else named in redaction.omitted; written beside path and renamed over it when whole, so a failed or canceled export leaves nothing there. A recording still being recorded is refused (stop it first); at most 100000 rows of a track inside the range are exported, and a warning says when more were cut. Secrets (credential headers and secret query values, typed text, tokens in arguments and log messages) read [redacted] unless reveal is true (redact: false is refused: ask with reveal), which a read-only client can't ask for and everyone else confirms. Answers {id, format, path, bytes, redacted, warnings} and the format's counts (har: entries, clipped, skipped; perfetto: rows; automobile_plan: steps, skipped; webm: start_ns, duration_ns, copied; bundle: files, rows per track, omitted) |
| `recording_delete` | Android, iOS | yes | id | Delete a recording and its files; one that is still running is refused (stop it first) |
| `contrast_check` | Android, iOS | yes | device, region?, scale?, simulate?(protanopia\|deuteranopia\|tritanopia\|achromatopsia\|blur), severity?, appearance?(current\|both), restore?(light\|dark), settle_ms?(500), path?, display?(main\|outer\|inner\|carplay); iOS: set? | Text and controls below WCAG contrast in a screenshot, from pixels alone: finds text-like regions, estimates each one's foreground and background, and reports those under 4.5:1 (normal text) or 3:1 (large text of about 18 pt, icons and controls) with their box, the two colors and the ratio, and the screenshot with the findings boxed (`png`, or written to path). Text over a photo or a busy background has no one background and isn't judged. appearance both (iOS) checks the light and the dark UI (switches, waits settle_ms, checks) and leaves the device in restore (default light); Android can't switch appearance yet. region and the boxes are {x, y, width, height} in the screenshot's pixels; scale is pixels per point (default: the device's, else 1). simulate judges the screen as a viewer with that vision sees it (as screenshot's) and boxes that; under a color mode a finding with `collapsed: true` passes on the unsimulated screen, so it is told apart by color alone (WCAG 1.4.1); blur findings carry no `collapsed` |
| `screenshot_compare` | Android, iOS | yes | a, b, device?, mask?, frame?, mask_nodes?, system_masks?(true), metric?(pixel\|ssim\|delta_e), threshold?(0.1), delta_e?(2.3), gap?(4); iOS: set? | Compares two same-size screenshots with simee's perceptual diff (#3044), on the host: did the screen change? `a` and `b` are each a PNG file's path, base64 PNG data (`data:image/png;base64,...` or `base64:...`), or `device` (a fresh `screenshot` of the call's `device`, default the booted one; `device:<query>` names another). Pixels count as different by `metric`: `pixel` (default: the YIQ distance against `threshold`, 0 to 1, as pixelmatch's; anti-aliased pixels are set aside), `ssim` (the same pixels, but a region is content by structure alone, so a flat tint is not) or `delta_e` (CIEDE2000 against `delta_e`, default 2.3, one just-noticeable step: weighs hue and chroma as an eye does, so a hue change at the same brightness is caught where `pixel` misses it). In every metric, a region that is near black on both sides (CIELAB lightness up to 10) and whose pixels differ by under two `delta_e` steps on average, or is a dark-mode surface on both sides (lightness up to 18, such as #1C1C1E) and differs by under one step, is noise, so a faint tint on a dark-mode surface is the same screen while a card appearing on one is not. Differing pixels within `gap` pixels (default 4, at most 32) of each other form one region, which is told as `noise` (font hinting, GPU rounding) or `content` (a moved button, a missing row, other text) by its SSIM over the Y, I and Q planes. `mask` is a list of {x, y, width, height} rectangles blanked in both images. `frame` is an observe frame (a saved one's path, or `device`): the status bar, system windows and keyboard in it are masked unless `system_masks` is false, `mask_nodes` (node ids or identifiers in it) are masked too, and each region is named by the deepest node that holds it (`node`). Answers `same` (no content region: noise alone is the same screen), `score` (1 for identical, down to 0 when every compared pixel differs), `changed_pct` (the share of compared pixels that differ, as a percentage), `regions` ({rect, kind, ssim, shift, pixels, node?}), `metric`, and the counts compared, differing and antialiased. Images of different sizes are refused: scale one with `screenshot`'s `scale` or `max_size` first. Needs no device unless a source is `device` |
| `screen_compare` | Android, iOS | yes | a, b, device?, keep_text?(false), threshold?(0.75); iOS: set? | Compares two observed screens by their hierarchy (#3044), on the host: is this the same screen as the baseline? `a` and `b` are each a saved observe frame's path (an `observe` answer written to a file) or `device` (a fresh `observe` of the call's `device`, default the booted one; `device:<query>` names another). Scores the windows (a window opened or closed, ignoring system windows, the status bar and the keyboard), the focused window and its screen (the activity or view controller) and the interactive controls (their ids and roles; `keep_text: true` also their text), over the match `diff::tree` makes between the frames (by identifier or resource id, then unique role and label, then parents and children), so one screen scrolled or with other data in its rows is the same screen, and a dialog over it is not. Answers `same` (the score is at least `threshold`, 0 to 1, and neither the focused window nor the screen differs), `score` (0 to 1) and `reasons`, one line each, empty when the same. Frames of different platforms are not the same screen. Needs no device unless a source is `device` |
| `gym_check` | Android, iOS | yes | task \| checks, seed?, params?, which?(success\|precondition), answer?, since?, root?(true), device?; iOS: set? | Runs an agent-gym task's checks against a device and scores them (#2563, docs/gym.md), read only: every check reads through an existing read method and writes nothing; the UI reader an `observe` check starts (it holds Android's one UiAutomation connection) is stopped when the call ends, and one already running is left alone (`reader_stopped`). `task` or `checks` is required: `task` is a task file's absolute path (its `success` checks, or its `precondition` with `which`; `seed` draws its parameters as an episode does, or `params` replays the ones an episode recorded), or `checks` is a list of `{kind: {…}}` objects (`params` renders their `{name}` placeholders). `db` reads `db_query` and compares `expect` (a scalar: the first column of the first row; a list: the first row; a list of lists: every row; null: no rows); on Android, when the app is not debuggable (no run-as), it runs the same query as root (`su 0` or adbd's own root, never `adb root`) and says `via: root`; `root: false` turns that off. `prefs` reads `prefs_read`, `file` reads the file in the app's container (it exists, and holds `contains`), `observe` looks for a node showing `text` or `content_desc`, `foreground` reads `foreground`, `log` reads `logs` (`since` is Unix ms, so a log line or flow from before the episode is not read) for a line matching `pattern`, `network` reads `network_flows` for a flow to `host` (with `method` and `path`), `answer` compares the agent's final text, passed as `answer`, and `judge` is left for an LLM: reported as `judge` and not scored. `observe`, `foreground`, `network_flows` and an iOS app's container are read once per call, so the checks agree with each other. Answers `pass` (every scored check passed), `score` (the fraction that did, the reward), the counts, `results` ({index, kind, status: pass\|fail\|error\|judge, passed, detail, observed?, via?}: `error` is a state that could not be read and earns no credit), the task id, the rendered `params`, and the device and its platform. Needs no device when every check is an `answer` or a `judge` |
| `plan_run` | Android, iOS | yes | device, plan, params?, screenshots?(on_failure\|never), run?, owner? | Runs an AutoMobile plan on one device (#3339, docs/plans.md), step by step through the method table, so each step is a call as a client would make it (the device lease applies, `owner` goes with each). `plan` is a plan file's absolute path, or the YAML itself (a value with a newline). `params` fills the plan's `${name}` placeholders; a `secretParameters` value never reaches the record. A step that names an element (`tapOn`, `waitFor`, a swipe's container) is resolved against a fresh `observe`: exact `text`, `textAny`, `id` or `contentDescription`, then the center of the node found, else the step fails naming the selector. `retries` and `optional` are the step's own; `expect` is checked against the step's answers. With `screenshots: on_failure` (the default) a failed step captures an `observe`, saved beside the record. It blocks until the run ends; `run` names it (lowercase letters, digits and `_`) so another connection can `plan_cancel` it meanwhile. Answers the record, as `plan_status` does: {run, device, plan, status: passed\|failed\|canceled\|interrupted, error?, duration_ms, steps: [{index, tool, status: passed\|skipped\|failed\|interrupted, attempts, duration_ms, calls, error?, capture_file?}]}. Kept under `<state dir>/broker/plans/<run>/`; each step's duration is the series `plan.<run>.step_ms` in the perf store. Not yet: a step naming a plan `device` label, and `lookFor` in a swipe or scroll, fail the step |
| `plan_status` | Android, iOS | yes | run | The record of a plan run (#3339): its status (`running`, `passed`, `failed`, `canceled` or `interrupted`) and its steps. A run whose process is gone reads as `interrupted` and is never resumed. An unknown run is refused. Needs no device |
| `plan_cancel` | Android, iOS | yes | run | Cancels a running plan (#3339): the step in progress finishes and is recorded, then the run ends `canceled`. Refused for a run that is not running. Needs no device |
| `sdk_capabilities` | Android, iOS | yes | device, bundle_id, process?, backend?(auto\|native\|stock) | What the app's SDK declared over the SDK channel (#3338, docs/design/sdk-channel.md): the capability document from its `hello` (or its latest `capabilities` message) and `declared`, the ids in it. Answers {device, bundle_id, process, declared, capabilities, backend_used}. Reads the host's end of the channel, so it needs the app running with the SDK armed: an app with no connection is refused (`not_connected`). `process` names one of the app's processes (default: the newest connection). One path (simee's channel): `backend: stock` answers `unsupported` |
| `sdk_request` | Android, iOS | yes | device, bundle_id, kind, payload?, timeout_ms?, process?, backend?(auto\|native\|stock) | Asks the app's SDK something over the SDK channel and answers its reply (#3338, docs/design/sdk-channel.md): the in-app-only state and actions a host can't reach. `kind` is `screen_identity` (the screen the app named), `trigger` ({trigger}), `observation.snapshot`, `observation.action` ({action}), `webview.snapshot` ({webview}), `webview.action` ({webview, action}), `car.templates`, `car.action` ({action}), `accessibility.focus` ({id}), `accessibility.magic_tap`, `keystore.reset` ({scope}), `capabilities`, or an app-defined capability id (lowercase letters, digits, `.`, `_`, `-`; any object `payload`). `payload` defaults to `{}`. Checked before anything is sent: an invalid kind or payload is refused as `invalid_payload`, naming the field, and a kind the app doesn't declare (see `sdk_capabilities`; `screen_identity` and `capabilities` need none) as `capability_missing`, listing what it does. The error text starts with its code: `not_connected`, `busy` (the connection already has its limit of requests in flight), `timeout` (no `res` within `timeout_ms`, default 10000, at most 30000; a late `res` is dropped), or the app's own `not_registered`, `unknown_kind`, `failed`. Answers {device, bundle_id, process, kind, body, backend_used}. It goes to the newest connection of the app (an app that restarted answers from its new process), or the `process` named. Not kinds: preferences, SQL, the keychain and network rules, which the host does itself: `prefs_*`, `db_*`, `reset_keychain` and `network_*`. One path (simee's channel): `backend: stock` answers `unsupported` |
| `pools` | Android, iOS | yes | name? | Each device pool (#3435, docs/design/session-broker.md "Pool"): its settings from `<state dir>/broker/pools/<name>.json`, its members and their states (`creating`, `warming`, `idle`, `assigned`, `resetting`, `quarantined`, `destroying`, with `uses`, `idle_since_s`, `parked`, `lost` and the boots that `failures` in a row), the host `verdict` (`held_by` says when the farm's ceiling or an unreadable farm made it a hold) and `next`, the actions the policy plans on the next pass. Reads files and `farm_status`; boots nothing. Not yet: `pool_set` writes the file (#2466); until then write it by hand. Needs no device |
| `pool_run` | Android, iOS | yes | name? | One pass of the pool runner over each pool (or `name`), #3435: refreshes the members from `devices`, asks the policy (`sim_core::broker::pool`) what to do and carries it out through `boot_many` (admission refuse), `park`, `unpark` and `shutdown`: boots to `warm_min` without passing `max`, shuts down members idle past `idle_ttl_s`, replaces a member the host no longer lists, retires one at `max_uses`, quarantines a device whose boot failed `quarantine_after` times in a row. A hold or backoff verdict, or a farm at its ceiling, boots nothing. Returns per pool `{verdict, held_by?, actions, booted, failed, quarantined, removed, errors}`. A second `pool_run` on a pool mid-pass answers busy; a device another owner leases is never booted, parked or shut down. Needs no device |
| `a11y_tree` | Android, iOS | yes | device, display?(main), flat?(false), interactive_only?(false), max_nodes?(2000), app?; iOS: set?, backend?(auto\|native\|stock) | The screen's accessibility tree (#671; iOS: through observe's in-device helper, or with backend stock Apple's host-side AXPTranslator, #2746; Android: from the host, no agent in the device): each element has id (its path, `0.2.1`), role (application, group, button, text, image, text_field, switch, checkbox, radio, slider, heading, link, list, list_item, tab, scroll_view, web, other), label, value, hint, identifier, bounds {x, y, width, height} in screen pixels (the space tap takes), enabled, focusable, focused, selected, checked, heading, actions, order (reading order from 0) and native (the platform's own fields), with children nested, or with flat a list in reading order where each element has its parent's id instead (`elements`). interactive_only keeps controls and what leads to them. A tree past max_nodes (default 2000) is trimmed deepest first and `truncated` counts what was left out. A field the platform can't give is null: iOS has no focusable flag, Android's dump has no heading flag; a switch's state is `checked` on both. iOS reads the frontmost app (its windows, its keyboard and SpringBoard's alerts over it, under one application node) through observe's in-device helper (native: about 0.5 to 1 s to start the helper, 50 to 100 ms a read after), or with backend stock through the host's accessibility translator (1 to 3 s the first time on a host after a boot, about 0.1 s in a later process, 50 to 150 ms a read after; source ax); auto falls back to it; Android runs `uiautomator dump --compressed` over adb (about 2 s per call, and a running TalkBack may lose its focus ring) and app narrows it to that package's windows. Answers {source, read_ms, nodes, total, truncated, scale?, tree \| elements} |
| `a11y_element` | Android, iOS | yes | device, x, y, display?(main), app?; iOS: set?, backend?(auto\|native\|stock) | The deepest accessibility element at a screen pixel (the space tap takes), with its ancestors outermost first (#671): {element, ancestors, center} where element and ancestors are the a11y_tree nodes without children, and center is the pixel at the middle of the element's bounds, which tap activates. element is null when the pixel is outside every element. Reads the whole tree to answer, so it costs what a11y_tree does |
| `tap` | Android, iOS | yes | device, x, y, hold_ms?, display?(main\|outer\|inner\|carplay\|car); Android: backend?(auto\|native\|stock); iOS: set?, panel?, repair? | Tap at pixels, held hold_ms (default: iOS 10, Android 8) |
| `swipe` | Android, iOS | yes | device, x1, y1, x2, y2, duration_ms?, settle?, display?(main\|outer\|inner\|carplay\|car), edge?(top\|bottom\|left\|right; iOS); Android: backend?(auto\|native\|stock); iOS: set?, panel?, repair? | Swipe between pixels over duration_ms (default 300); edge (iOS) starts at that screen edge (home, app switcher, Control Center) |
| `scroll` | Android, iOS | yes | device, x, y, dx?, dy?; iOS: set?, panel?, display?(main\|outer\|inner\|carplay), repair? | Scroll what is at pixel (x, y) by (dx, dy) pixels (each default 0, one of them non-zero; dy > 0 scrolls down, as a wheel does) with touch drags that rest before each lift (no fling), starting again near (x, y) when one would run far from it; an iPad's main screen scrolls as a trackpad does instead, with the pointer moved to (x, y); display carplay (iOS) drags on the car screen in its pixels. Answers {strokes, via} (via: drag or wheel) |
| `pinch` | Android, iOS | yes | device, x?, y?, direction?(in\|out), distance_start?, distance_end?, scale?, rotation_degrees?, duration_ms?; iOS: set?, panel?, display?(main\|outer\|inner), repair? | Two-finger pinch about pixel (x, y) (default: screen center) from distance_start to distance_end apart (or scale times the start; direction picks defaults), turning rotation_degrees (-360 to 360) along an arc, over duration_ms (1-10000, default 300) |
| `multi_touch` | Android, iOS | yes | device, action(tap\|long_press\|swipe), x?, y?, fingers?, finger_spacing?, direction?(up\|down\|left\|right), distance?, duration_ms?; iOS: set?, panel?, display?(main\|outer\|inner), repair? | 2-5 fingers (default 2) in a row about (x, y) tap, long_press (duration_ms 500-3000, default 1000) or swipe toward direction |
| `drag_path` | Android, iOS | yes | device, points, hold_ms?, release_hold_ms?; iOS: set?, panel?, display?(main\|outer\|inner), repair? | One finger along points [{x, y, duration_ms?}] (2-100; a segment default 200 ms), holding hold_ms first and release_hold_ms last (each up to 3000) |
| `drag_and_drop` | Android, iOS | yes | device, from, to, hold_ms?, duration_ms?, release_hold_ms?; iOS: set?, panel?, display?(main\|outer\|inner), repair?, icon_drags? | Press from {x, y} for hold_ms (600-3000, default 600: past the long press that starts a drag), drag to {x, y} over duration_ms (300-2000, default 500), pause release_hold_ms (100-3000, default 200), release. iOS icon_drags: true first lets home-screen icons drag (iOS 27.2 SpringBoard pauses them; a shim in SpringBoard clears that, restarting SpringBoard once, until false or shutdown) |
| `touch` | Android, iOS | yes | device, x, y, phase(down\|move\|up), display?(main\|outer\|inner\|carplay), edge?(top\|bottom\|left\|right; iOS); iOS: set?, panel?, repair? | One raw touch sample; iOS panel takes the unturned framebuffer's pixels (swipe too) |
| `button` | Android, iOS | yes | device, button(home\|lock\|side\|siri\|apple-pay\|action \| back\|volume-up\|volume-down\|recents\|menu\|up\|down\|left\|right\|select\|play-pause), hold_ms?; Android: backend?(auto\|native\|stock); iOS: set?, repair? | Press a hardware button of the device's form factor (Siri Remote, Android TV D-pad; Apple Watch home is the crown), held hold_ms (default Android 8, iOS 80; iPhone and iPad home and lock 10). siri: iPhone/iPad refuse it on legacy input (crashes backboardd) |
| `type` | Android, iOS | yes | device, text, mode?(keys\|paste\|auto), clear?, restore_clipboard?, clipboard_settle_ms?; iOS: set?, repair?, backend?(auto\|native\|stock) | Press US ASCII and control keys, paste other text (replacing the clipboard unless restore_clipboard). clear first empties the focused field (Android below API 34 reads it back, ~2 s a read, with a `warning` if text stays; iOS: Cmd+A, Backspace, no read-back). iOS: native only, mode auto only |
| `key` | Android, iOS | yes | device, usage \| android_keycode; Android: modifiers?, long_press?, hold_ms?, backend?(auto\|native\|stock); iOS: set?, repair? | Press a key by HID usage (iOS: down and up 3 ms apart); on Android also any KEYCODE_* or combination (android_keycode: HOME, 26, CTRL+C), held for long_press (1 s) or hold_ms. Native needs API 34+ and a key qwerty2.kl maps (not META or WAKEUP); stock is `adb shell input` |
| `repair_input` | iOS |  | device, set? | Bring back the legacy HID path after the device switched its input to dtuhidd (Xcode 27: Device Hub sets com.apple.coredevice.dtuhidd.active). You rarely need it: while the flag is set, touches, keys and buttons go through dtuhidd itself, and only input it can't carry (3+ fingers, the pencil, pointer, Apple Pay, Action; watch, TV, CarPlay and Vision touches and keys) is refused with an error naming dtuhidd. repair?: true on an input call repairs first and sends the legacy way. Clears and posts the flag, restarts backboardd (SpringBoard restarts with it, so the app in front goes to the background) and waits for SpringBoard, about 10 s. Returns before and after ({dtuhidd_active, path: legacy\|dtuhidd\|unknown}) and elapsed_ms |
| `open_url` | Android, iOS | yes | device, url; iOS: route?(auto\|app), bundle_id?, set? | Open a URL (Android: `am start` VIEW) |
| `install` | Android, iOS | yes | device, path \| existing, if_changed?, reset_data?; Android: paths?, downgrade?, grant_all?, test?, user?, backend?(auto\|native\|stock); iOS: set? | Install an .app (Android: .apk or .aab; `paths` adds splits). if_changed skips an identical build ({skipped: true, reason}); reset_data clears its data too |
| `uninstall` | Android, iOS | yes | device, bundle_id; Android: user?; iOS: set? | Uninstall an app (Android: the package name; `pm uninstall`) |
| `launch` | Android, iOS | yes | device, bundle_id, restart?, malloc_stack_logging?; iOS: args?, env?, shaped?, ui_trace?, set?; Android: activity?, extras?, flags?, user?, wait_foreground?, backend?(auto\|native\|stock) | Launch an app. restart (default true) terminates first, false fronts it; malloc_stack_logging: mem_leaks stacks (Android: root). Android: activity (of the app), extras, flags, user as intent's; wait_foreground: 30 s at most |
| `terminate` | Android, iOS | yes | device, bundle_id; Android: user?; iOS: set? | Terminate an app (Android: `am force-stop`) |
| `app_state` | Android, iOS | yes | device, bundle_id, backend?(auto\|native\|stock); iOS: set? | An app's state: {bundle_id, state (foreground\|background\|suspended\|terminated), running, pid, suspended}. foreground: in front (Android: its activity is resumed on display 0; iOS: foreground names it); suspended: running but held off the CPU (Android: the cached-app freezer froze it; iOS: its process is stopped by a signal, as on a parked device; RunningBoard's own suspension can't be read from the host, so such an app reads background with suspended null); background: running otherwise. backend: Android's two paths run one `adb shell` of pidof, the process's cgroup.freeze and dumpsys activity activities, native over simee's own adb client, stock the adb binary; iOS native finds the process by its launchd label (libproc) and reads foreground natively, stock reads `simctl spawn launchctl list`, the host's `ps -o stat=` and foreground's stock path |
| `wait_for_app_state` | Android, iOS | yes | device, bundle_id, state(running\|foreground\|background\|suspended\|terminated), timeout_ms?(5000, at most 60000), backend?(auto\|native\|stock); iOS: set? | Wait until an app is in `state` (running: any but terminated; background: background or suspended), reading as app_state does every 100 ms (a read that fails, as one can mid-transition, is read again): app_state's answer with matched (false when timeout_ms passed first, with the last state read; the last read's error when none worked) and waited_ms. iOS native: a cold first call starts observe's helper (seconds, up to about 35 s), which can run past the 5 s default timeout_ms |
| `background_app` | Android, iOS | yes | device, bundle_id, kill?(false), backend?(auto\|native\|stock); iOS: set? | Send a running app to the background: Home when it is in front, then a wait (up to 5 s) for it to leave the front; kill: then kill it (Android: `am kill`, which stops only a process Android considers safe to; iOS: SIGKILL) and wait for it to go. Answers app_state's fields with was (the state before), pressed_home, killed and waited_ms; note when the app outlived the kill. An app that isn't running is an error. Android: Home is `input keyevent 3` over simee's adb client (native) or the adb binary (stock); iOS: native only (the HID's Home; simctl has none) |
| `crash_app` | Android, iOS | yes | device, bundle_id, signal?(SIGABRT\|SIGSEGV\|SIGBUS\|SIGILL\|SIGFPE\|SIGTRAP), timeout_ms?(60000, at most 180000), backend?(auto\|native\|stock); iOS: set? | Crash a running app with a signal (default SIGABRT) and wait for its crash report: {bundle_id, pid, signal, crashed (the process went, or the system started another), state (`running` when a process of the app is still there and its front can't be told), report, waited_ms}; report is the one naming the crashed pid (Android: the DropBox report's text, as crash_reports gives it; iOS: the .ips path on the host), null with a note when none came within timeout_ms (the host's ReportCrash can take a minute on a loaded Mac). An app that isn't running is an error. The signal goes only to a pid still the app's: Android checks it with pidof and signals in the same `adb shell`, as the shell user, else as root (`su 0`, google_apis images; without su, no crash_app); iOS native checks the pid's launchd label again right before kill(2), stock signals the app's job with `simctl spawn launchctl kill`; a pid that is no longer the app's is an error and nothing is signaled |
| `startup_time` | Android, iOS | yes | device, bundle_id, kind?(cold\|warm\|hot, default cold), runs?(5, at most 50); iOS: settle_ms?(500), timeout_ms?(15000), set? | Time an app's start (#166): `runs` starts of one kind, answering `median_ms`, `p90_ms` (nearest rank), `min_ms`, `max_ms`, `samples_ms` in order, `method` (what was measured) and `kind`. Android: `am start -W`'s `TotalTime`, which equals the logcat `Displayed` time; cold stops the app first (`-S`), warm presses Back first (the process lives, the activity is gone), hot presses Home; a start whose `LaunchState` isn't the kind asked for is left out and named in `discarded` (the call gives up after twice `runs` starts), `activity` is the one started. iOS: from the `launch` call to the app's scene becoming content ready (FrontBoard's `scene content state changed: ready`: the app committed its first frame), with `os_transition_median_ms` (the system's launch animation, the first change of the screen) and `screen_settled_median_ms` (the last change of the main screen before it held still for `settle_ms`, the answer on a runtime that logs no content state) beside it; cold terminates the app if it runs and waits until its process is gone, so the timed launch starts it (the device is never rebooted); warm does the same after one untimed launch in the call, so the two differ only in the first start (cold's is the call's first launch of the app, warm's follows the untimed one with the app's files in the host's page cache; every later start of either follows the previous start's launch and terminate, and a simulator has no cache of one app to drop); hot starts it once and presses Home before each start (a start that finds a new process fails). Launches, terminates and presses Home on the device; the method is in [benchmarks.md](benchmarks.md#methods-app-start-timing) |
| `apps` | Android, iOS | yes | device; iOS: set?; Android: all? | Installed bundle ids (Android: third-party packages; all adds the system's) |
| `app_info` | Android, iOS | yes | device, bundle_id, backend?(auto\|native\|stock); iOS: set? | One installed app: version and build, install time, debuggable and its signing, its entry points and deep links. Android (`package` is accepted for `bundle_id`): `dumpsys package` (versionName and versionCode as version and build, min_sdk, target_sdk, DEBUGGABLE, firstInstallTime and lastUpdateTime as the device prints them), the base APK's v2/v3 signing block read in three small ranges (each signer certificate's SHA-256), the launcher activities, every activity intent filter and the deep links of its VIEW + BROWSABLE filters (`scheme://host/path`, a prefix ending in `*`); backend: native reads them over simee's own adb client (no adb binary; devices simee's emu runs), stock through the adb binary. iOS: the bundle's Info.plist (version, build, name, executable, minimum_os, sdk, URL schemes), its executable's signature (identifier, team_id, SHA-256 cdhash, kind adhoc\|certificate\|unsigned) and entitlements (a simulator build's `__entitlements` section first), associated domains, debuggable as get-task-allow, the bundle's modification time as install_time, and deep links (`scheme://`, `https://` per applinks domain); native finds the bundle container on the host, or a system app's bundle in the runtime root (its `Applications` or `System/Library/CoreServices`), stock asks `simctl get_app_container` (a booted device) |
| `appearance` | Android, iOS | yes | device, mode(light\|dark\|auto) \| follow_host; iOS: set? | Light or dark UI (Android also auto), or the host's with follow_host (macOS), followed while leased. A lease's end puts back the mode it replaced |
| `screen_awake` | Android, iOS | yes | device, on?, backend?(auto\|native\|stock); iOS: set? | Keep the screen on (on: true), put back what that replaced (on: false), or read (no on). Android: `svc power stayon true` (stay_on_while_plugged_in every plug, 15 on API 36; 7 by the setting itself where svc changes nothing) and the longest screen-off timeout, each read back; on: false puts back the stay-on and timeout it replaced, or runs `svc power stayon false` when nothing was recorded. Returns {on, stay_on_while_plugged_in, screen_timeout_ms, commands}, with prior {stay_on_while_plugged_in, screen_timeout_ms} for on: true and restored (the settings put back) for on: false. Under a `device_lease` the priors are put back when the lease ends (release, force, its connection closing or its ttl); `device_lease`'s release and force list them in restored. backend: stock is adb's shell; native (the guest channel's settings call) isn't built yet, so auto runs stock. iOS: a simulator never locks itself, so nothing changes: {on: true, changed: false, prior: null, note} |
| `location` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, latitude, longitude; iOS: set? | Simulated location |
| `location_route` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, action?(start\|pause\|resume\|stop\|status), gpx? \| kml? \| points?, speed? \| timestamps?, rate?, loop?, interval_ms?, wait?; iOS: set? | Play a route as timed location updates (#191): gpx or kml (the document, or a path to it) or points ([[latitude, longitude, altitude?]] or {latitude, longitude, altitude?, time_s?} objects), paced at speed m/s or by the route's own timestamps (the default; rate scales them), an update every interval_ms (100-60000, 1000 by default) on deadlines, looped if loop. iOS: each update is `location`; Android: the console's `geo fix` with altitude and speed. Starting returns once the first update reached the device and replaces a route already playing there; the route then plays in this process (wait: true plays it in the call). pause (one standing update), resume, stop, and status (the default without a route) return {state: playing\|paused\|finished\|stopped\|failed\|idle, progress, elapsed_s, duration_s, lap, distance_m, total_distance_m, updates, fix} |
| `privacy` | Android, iOS | yes | device, action(grant\|revoke\|deny\|reset\|read), service?, bundle_id, backend?(auto\|native\|stock); iOS: set? | Privacy permission (#2470; backend: iOS native is CoreSimulator's privacy calls, stock is `simctl privacy grant\|revoke\|reset` for the services simctl takes, a change needing a booted device; Android native (the guest agent) isn't built, so native is unsupported and auto runs stock, adb's `pm`, `dumpsys package` and `appops`; every read comes from the same stores): grant, revoke, deny (denied with no prompt), reset (not determined: the next request prompts) or read (changes nothing; service defaults to all, the whole app); service is required for the rest. Every action reads back and returns states: {name: {state: granted\|denied\|limited\|not_determined, ...}}; a change that doesn't read as it should is an error. iOS: grant, revoke and deny through CoreSimulator (deny is revoke: TCC's denied), reset through its reset call; read from the device's TCC.db access rows (auth_value) and locationd's clients.plist for location (authorization), in process, keyed by simee's names (a TCC row it has no name for by its identifier); service is one of simee's names (all, calendar, contacts, contacts-limited, location, location-always, photos, photos-add, media-library, microphone, camera, motion, reminders, siri, speech, bluetooth, focus; each a TCC service but location and location-always, which map to CoreLocation's `__CoreLocationWhenInUse` and `__CoreLocationAlways` as simctl's do) or a `kTCCService…` identifier; an unknown name errors with that list. Android: service is camera, microphone, location, location-always, contacts, calendar, photos, notifications (API 33+), all, or a permission's full name (android.permission.CAMERA); the permissions it maps to that the app requests are changed with `pm grant\|revoke`, or, for an app that targets an API before 23, with their app-ops (`appops set ... allow\|ignore\|default`); deny adds `pm set-permission-flags <pkg> <perm> user-set user-fixed` and reset `pm clear-permission-flags` with the same flags after `pm revoke`; read and a whole-app reset cover every runtime permission in `dumpsys package`; returns {bundle_id, service, action, granted, target_sdk, permissions: {name: granted}, states: {name: {state, granted, flags}}, app_ops: {op: mode}, commands} as read back (docs/api.md "Android settings") |
| `push` | Android, iOS | yes | device, bundle_id, payload; iOS: set? | Deliver a push to an app. iOS: an APNs payload (object). Android: an FCM message, {data, notification}: delivered to the app's Firebase receiver (com.google.android.c2dm.intent.RECEIVE) as Google Play services delivers one, as root (adbd's or `su 0`, which google_apis images have); data values are sent as strings, and notification's fields (FCM v1's names: title, body, channel_id, ..., sent as gcm.n.<field>, channel_id as gcm.n.android_channel_id) make it a notification message the Firebase SDK shows as the app's own while the app is in the background. It is delivered as a normal-priority message, and a force-stopped app gets nothing, as with real FCM |
| `status_bar` | Android, iOS | yes | device, time?, data_network?, wifi_mode?, wifi_bars?, cellular_mode?, cellular_bars?, operator?, battery_state?, battery_level?; iOS: set? | Override status bar. Android: SystemUI's demo mode, which replaces the whole status bar: time as a time of day (HH:MM); data_network lte-a shows LTE+, 5g-uwb and 5g-uc 5G+, hide no type, wifi the Wi-Fi icon; Wi-Fi's 0-3 bars scale to Android's 0-4; searching and failed show no bars; charging and charged show the battery plugged in; no operator (the demo status bar has no carrier name) |
| `clear_status_bar` | Android, iOS | yes | device; iOS: set? | Remove status bar overrides (Android: leaves demo mode) |
| `content_size` | Android, iOS | yes | device, size; iOS: set? | Dynamic Type size (name or 0-11). Android: `settings put system font_scale` at the size's scale (large 1.0, extra-large 1.15, extra-extra-large 1.3, up to 2.0; docs/api.md "Android settings"), or size reset (Android only) to delete it; returns {size, font_scale, commands} as read back |
| `display_density` | Android | yes | device, dpi?, resolution?, reset? | The display's density and size (`wm density` / `wm size`): dpi (72-1000) and resolution (<width>x<height>) override them, reset: true puts both back, and with none of them it only reads. Returns {dpi, physical_dpi, override_dpi, resolution, physical_resolution, override_resolution, commands} as read back. Not on iOS: a simulator's screen is its device type's |
| `tasks` | Android | yes | device, backend?(auto\|native\|stock) | Android's tasks, topmost first, from `dumpsys activity activities`: {count, resumed_task, tasks: [{id, user, package, affinity, root_activity, top_activity, mode, bounds: {left, top, right, bottom}\|null, resumed, activities: [{component, index}]}]}. A task's activities run from its root (index 0) to its top. mode is the windowing mode as Android prints it (fullscreen, freeform, pinned for picture in picture, multi-window for split screen from API 32, split-screen-primary and -secondary below, undefined); API 24-27 print none, so mode is null there. bounds is the window's resolved rectangle (API 30+), else its override. backend: stock is adb; native (API 30+) is simee's guest agent asking the activity service for the same dump with no shell, the same result. Not on iOS |
| `window_mode` | Android | yes | device, task\|bundle_id, mode(fullscreen\|freeform\|pip\|split), bounds?, side?(top\|left\|bottom\|right), backend?(auto\|native\|stock) | Moves an Android task (`task`, an id from `tasks`, or `bundle_id`'s resumed or topmost task) to a windowing mode and reads the dump back: fullscreen; freeform (turns on enable_freeform_support and force_resizable_activities when they aren't 1 and returns their earlier values as settings_before and, as restore, the `settings` calls that put them back (it doesn't make them); bounds {left, top, right, bottom} resize it, and bounds the system clamps are an error); split (the WM Shell's moveToSideStage, API 32+; side picks the stage, bottom or right by default; a freeform task is made fullscreen first); pip (brings the task forward and presses Home: an app enters picture in picture only if it declares support and does so when the user leaves it). Each mode tries its candidate commands in order and stops at the first the dump shows took effect; a mode the task is already in changes nothing. Returns {task, package, mode, previous_mode, windowing_mode, bounds, changed, method, attempts: [{command, outcome(ok\|failed\|not_reached), detail?}]}; none reaching the mode is an error listing the attempts. backend: stock is adb; native isn't built yet, so auto runs stock. Release differences: docs/android.md "Window modes". Not on iOS |
| `widgets` | Android | yes | device, action?(list\|bind\|read\|remove), bundle_id?, provider?, name?, id?, backend?(auto\|native\|stock) | Android's home-screen widgets (app widgets). list (the default) returns {count, providers: [{provider, package, user, min, min_resize ({width, height, unit}: as the provider's XML declared them, dp for a layout, decoded from the dump's complex value on every release), update_period_ms, resize_mode, categories, zombie}], widgets: [{id, provider, user, host: {package, id}, simee_bound}], skipped (provider rows simee couldn't read)}, only bundle_id's (package's) when given. bind (provider: package/class from list) allocates an id under simee's own host and binds it, as the shell user after granting it the bind permission (the appwidget service's own call, as the guest agent makes it): the provider sees an instance; nothing is on the home screen. read returns the widgets on screen {count, widgets: [{name, bounds, texts, class}]} from the accessibility tree (the launcher's AppWidgetHostView, labeled with the widget's name; name filters, case-insensitive; the picker's previews are left out). remove (id) deletes an id simee bound and reads the dump back; a launcher's widget is refused (only its host can delete it: on Launcher3, drag it to the Remove target). Placing on the home screen is the launcher's (Launcher3: observe's Home `custom:Widgets`, then `custom:Add to home screen` on the widget's cell). backend: list and read have both paths (stock: `dumpsys appwidget` and `uiautomator dump`; native: simee's guest agent's appwidget dump, API 30+, and observe's frame, which needs no agent); bind and remove are native only. list and read never fall back after a native failure (a failed dump or frame is the error; only a failed native check, such as no agent on this host, runs stock). Bound ids and the shell's bind grant persist, across reboots and into a golden or a bundle, until remove (by id; the grant has no shell command to revoke it: `cmd appwidget` has none on API 35). Not on iOS |
| `users` | Android | yes | device, backend?(auto\|native\|stock) | Android's users from `pm list users` and `am get-current-user`: {count, current, users: [{id, name, kind(full\|guest\|profile\|restricted\|demo\|system), flags, flag_names, running, current}]}. current is null when the release has no `am get-current-user`; a `pm` that prints no user is an error (it exits 0 on failure). backend: stock is adb; native is simee's guest agent (the app_process server `settings` uses) calling IUserManager and ActivityManager, from API 30 (auto runs stock below it), with the same result. Not on iOS |
| `getprop` | Android | yes | device, keys?, backend?(auto\|native\|stock) | Android's system properties from one `getprop`: {count, properties: {key: value\|null}, missing?: [key]}. With keys (names like ro.build.version.sdk) one entry per key, null and listed in missing for a property the device doesn't have (an empty one is ""); without, every property. backend: stock is the `adb` binary; native is the same `getprop` over simee's own adb client, for devices simee's emu runs (auto runs stock on a stock emulator). Not on iOS |
| `wear` | Android | yes | device, ambient?(on\|off), surface?(tile\|complication\|watch_face), id?, watch_face?, slot?, type?, backend?(auto\|native\|stock) | Drives a Wear OS watch (refuses any other device): ambient (on\|off) sends the power keys (KEYCODE_SLEEP, KEYCODE_WAKEUP) and reads `dumpsys power`'s wakefulness back (Dozing is ambient, Awake is interactive; ambient needs the always-on display on, and the result says `reached`); surface tile adds the tile `id` (a pkg/cls component) to the carousel and shows it (returns index); watch_face sets `id`, a pkg/cls component or a bare package for a Watch Face Format face; complication puts the provider `id` (pkg/cls) in `slot` with `type` (short_text, long_text, ranged_value, icon, small_image, large_image, or the AndroidX number as text) of `watch_face` (a component or package; the current face when omitted). Both may be given: ambient runs first; with neither it only reads the power state. Returns {ambient: {requested, wakefulness, reached}, surface?: {command, result, index?, shown?}, backend_used, fallback_reason?}. The surface calls use the Wear OS system's undocumented debug broadcast: a result of 0 means this image has no receiver. backend: stock is adb; native isn't built yet, so auto runs stock. Not on iOS |
| `settings` | Android | yes | device, action(get\|put\|delete\|list), namespace(system\|secure\|global), key?, value?, user?, backend?(auto\|native\|stock) | Get, put, delete or list keys of Android's settings provider (the system, secure or global table) for the default user (0) or user (a user id or current). key names the setting for get, put and delete; value (a string, number or boolean, sent as its text) is put's. get returns {namespace, key, value} (null: no such key); put and delete read the key back and return the same, a reading that isn't what they did being an error, and delete adds deleted (whether a row was there); list returns {namespace, count, settings: {key: value}}. Each result names user when one was given. backend: native (API 30+) is simee's settings agent in the guest, a provider call over its socket with no adb shell per call (started on first use and reused); stock is `adb shell settings`; auto prefers native and runs stock, saying why, when this host can't supply the agent (no cached dex, no javac or d8) or the device is older. A value of null reads as no key; over stock, in list, a multi-line value's later lines that look like key=value read as rows (get reads it exactly; native keeps each row whole). Not on iOS |
| `content` | Android | yes | device, action(query\|insert\|update\|delete\|call), uri, projection?, where?, sort?, values?, method?, arg?, extras?, user?, backend?(auto\|native\|stock) | Query, insert into, update, delete from or call a content provider, for the system user or `user` (an id or current). uri is content://authority[/path]. query takes projection (a list of column names), where (a SQL selection) and sort, and returns {columns, count, rows: [{column: string\|null}]}: every value is a string as `content` prints it (a blob is BLOB) and NULL is null; on stock, which reads the printed text, give projection when a value may contain `, name=`, which without it reads as the next column (native keeps each row whole). insert takes values (name to string, number, boolean or null; a whole number past 32 bits is a long, a fraction a double, `{type: s\|i\|l\|d\|b, value}` forces a type); update takes values and where; delete takes where (none removes every row); each returns {output}. call takes method, arg and extras (typed as values, no null) and returns {result, bundle: {key: string\|null}}, the printed Bundle's top-level entries (null for `Result: null`; a value that itself prints `, key=` outside matched brackets splits early: result keeps the whole text). The shell user can reach only exported or shell-granted providers (a refusal is an error); `content` often exits 0 on failure, so its output is read for the error. backend: stock is the guest's `content` command over adb (API 24+; user current is resolved with `am get-current-user` first); native is simee's guest agent (the app_process server `settings` uses) calling the provider's IContentProvider directly, API 30+, as shell (uid 2000, com.android.shell) where stock `content` calls as its real caller (root under a root adbd); a provider that refuses the agent with a SecurityException acted on nothing, so auto runs stock for that call and says why; command is the content line or the provider call. Neither path caps a query's rows. Not on iOS |
| `system` | Android | yes | device, dnd?(off\|priority\|alarms\|none), animation_scale?, brightness?, screen_timeout_ms?, backend?(auto\|native\|stock) | Set and read back Android's do not disturb filter (dnd: off, priority, alarms or none, and on or true for none, as `set_dnd on` reads; `cmd notification set_dnd`, API 30+), the window, transition and animator animation scales (animation_scale: 0 to 10, one value for all three; 0 turns animations off), the screen brightness (brightness: 0 to 255, and the manual mode so it applies) and the screen-off timeout (screen_timeout_ms: 1 to 2147483647), each over `settings put` and read back (a reading that isn't what was set is an error). With none of them it only reads. Returns {dnd, animation_scale (null when the three differ), animation_scales: {window, transition, animator}, brightness, brightness_auto, screen_timeout_ms, commands}; null is a setting no one has set. backend: stock is adb's shell; native (API 30+) is simee's guest agent: the settings provider's calls and the notification service's own `set_dnd` command, with no shell; auto prefers native. Not on iOS |
| `clock` | Android | yes | device, time_s?, offset_s?, backend?(auto\|native\|stock) | Read the guest's wall clock and time zone, or set it: time_s is Unix seconds, offset_s moves it by signed seconds from what the guest reads now (not both). Returns {epoch_s, time_zone, utc_offset, utc_offset_s, host_epoch_s, skew_s, commands}, read back after a set (it must be within 10 s of what was asked). Stock is `date` and `cmd alarm set-time` (`date -u` as root on an image without it); auto_time says whether automatic time is on, which may move a set clock back (`settings put global auto_time 0`); the time zone is `locale`'s time_zone. Native (API 30+, which auto prefers) is simee's guest agent: it reads the clock and zone in the guest and sets the time through the alarm service's own `set-time` command, as stock does, with no shell (no emulator console sets a running guest's wall time; emu's console `clock` is its timer rate and steps). Not on iOS |
| `ime` | Android | yes | device, action?(list\|enable\|disable\|set\|current\|reset), id?, user?, backend?(auto\|native\|stock) | Android's input methods. list (the default) returns what is installed and enabled; enable and disable change the enabled set; set makes an enabled method the default; current reads the default; reset restores the image's defaults. id is `package/class` as list shows it. Each change is read back (a refusal that exits 0 is an error). Returns {action, current, enabled, installed? (list), previous? (set: the default before, to set again to restore it; null when none was set: reset is the way back), commands}. reset reads current and enabled back after it. user is an id or current (the default, as `ime` acts). backend: stock is adb's `ime` and `settings` (`ime list` prints only the current user's methods, so another user is refused there); native is simee's guest agent (the app_process server `settings` uses) from API 30: IInputMethodManager's lists for any user, and the input_method service's shell command (what `ime` is) for enable, disable, set and reset, as shell. Both read the default from the secure setting `default_input_method`; commands names what ran (`ime ...` or `input_method ...`); a SecurityException refusal acted on nothing, so auto runs stock for that call. Not on iOS |
| `connectivity` | Android | yes | device, wifi?, data?, bluetooth?, nfc?, airplane?, location?, backend?(auto\|native\|stock) | Android's connectivity toggles (#2445): set any subset of Wi-Fi (`svc wifi`), mobile data (`svc data`), Bluetooth (`svc bluetooth`), NFC (`svc nfc`), airplane mode (`cmd connectivity airplane-mode`) and location services (`cmd location set-location-enabled`) to true or false, and every one of the six is read back: {wifi, data, bluetooth, nfc, airplane, location: boolean\|null (null: no such radio), commands, backend_used}. Airplane mode is applied first, so a radio asked for beside it wins; it is the setting network_state reads as offline. A radio that doesn't read back as asked is an error. With none given it only reads. backend: native runs over simee's own adb client (no adb binary; devices simee's emu runs), stock through the adb binary. Not on iOS: a simulator has no such radios |
| `jobs` | Android | yes | device, bundle_id?, run?, force?, backend?(auto\|native\|stock) | Android's scheduled jobs (#2513), from `dumpsys jobscheduler`: each job's id, user, package, service, whether WorkManager schedules it (the worker class isn't in the dump), periodic interval and flex, required and unsatisfied constraints, network type, and the time until it may first run and its deadline in ms (negative: already eligible or overdue), and whether it is pending or running. `bundle_id` limits the list to one app. With `run` (a job id; needs `bundle_id`) it starts that job now with `cmd jobscheduler run` and returns once it started, not finished; `cmd` exits 0 when it refuses, so the output is read: a job whose constraints aren't met is an error that names `force: true`, which runs it anyway (`-f`). Listing reads the dump the guest prints from API 29 on; older images may not parse. adb only so far (`backend: native`, the app_process server's JobScheduler reads, is refused). Not on iOS |
| `alarms` | Android | yes | device, bundle_id?, backend?(auto\|native\|stock) | Android's pending alarms (#2513), from `dumpsys alarm`: each one's package, type (RTC_WAKEUP, RTC, ELAPSED_WAKEUP, ELAPSED) and whether it wakes the device, tag, the time until it is due in ms (negative: overdue), window, repeat interval, flags and the PendingIntent or listener that fires. `bundle_id` limits the list to one app (the dump has no filter, so simee applies it). Android has no shell command that fires a pending alarm, so there is no `fire`: `jobs` with `run` starts a job now. adb only so far (`backend: native` is refused). Not on iOS |
| `push_file` | Android | yes | device, host_path, device_path, backend?(auto\|native\|stock) | Copy a host file to a path on an Android device (#2475): anywhere the shell can write (/sdcard, /data/local/tmp), binary-safe, an existing file overwritten. host_path and device_path are absolute; device_path has no `..`, and an existing device directory takes the file under its own name. Returns {host_path, device_path (where the file landed), bytes, backend_used}. backend: native runs over simee's own adb client (no adb binary; devices simee's emu runs), stock is `adb push`. `push` is the FCM method; for an app's own container files use `write`. Not on iOS |
| `pull_file` | Android | yes | device, device_path?, host_path, bundle_id?, apks?, backend?(auto\|native\|stock) | Copy a file from an Android device to the host (#2475): anywhere the shell can read, binary-safe, missing host directories made. host_path is absolute; the file arrives beside it as `<host_path>.simee-partial` and replaces an existing host file only once complete. With `bundle_id` and `apks: true`, host_path is a directory and every APK of the installed app (`pm path`: the base and its splits) is copied there. Returns {device_path, host_path, bytes, backend_used}, or {bundle_id, apks: [{device_path, host_path, bytes}], backend_used}. backend: native runs over simee's own adb client (no adb binary; devices simee's emu runs), stock is `adb pull`. Not on iOS |
| `display_profile` | Android | yes | device, cutout?(none\|corner\|double\|hole\|tall\|waterfall), nav_mode?(default\|gesture\|threebutton\|twobutton), oem?, force_dark?, backend?(auto\|native\|stock) | Android's display profile (#2484), each set read back: a display-cutout overlay, the navigation-bar overlay (default puts back what was in force before simee's first change to it, and does nothing if simee hasn't changed it), an OEM persona's display facets (oem: pixel-baseline, samsung-oneui, xiaomi-hyperos, oneplus-oxygenos, oppo-coloros, motorola, huawei-emui, vivo-funtouch, realme-ui, meizu-flyme, asus-zenui, sony-xperia, tecno-hios: a punch-hole cutout, One UI's three-button bar; it is the whole display, so unset facets are put back and one persona undoes the one before; cutout and nav_mode win over it) and force dark (`setprop debug.hwui.force_dark`). Returns {cutout, nav_mode, force_dark, previous: {cutout, nav_mode}, available: {cutout, nav_mode} (what the image ships), oem?, commands, backend_used}; an overlay the image lacks is an error. API 29+ (below it null). No Build props or SystemUI. None given only reads. backend: stock is `adb shell`; native isn't built, so auto runs stock. Not on iOS |
| `screen_lock` | Android | yes | device, pin?, password?, none?, old?, backend?(auto\|native\|stock) | Android's screen lock (#2473): set a PIN (digits, 4+) or a password (printable ASCII, 4+), or clear the lock with none: true; exactly one of the three. old is the credential in force now, which the framework needs to change or clear a lock that is set. `locksettings` exits 0 on failure, so its output is read. A credential is a secret: it is never logged or echoed, and `commands` shows it as ***. Returns {lock: pin\|password\|none, commands, backend_used}. backend: native runs `locksettings` over simee's own adb client (no `adb` binary), stock through the `adb` binary; the same words either way. Not on iOS |
| `haptics` | Android | yes | device, action(start\|read\|stop), bundle_id?, backend?(auto\|native\|stock) | Android's vibrations (#2954): record the haptic and vibration events apps ask for and read them back. start marks the guest's clock; read answers every vibration since the mark, oldest first; stop answers them too and ends the recording. bundle_id keeps one app's. Each event: {at_ms (after the mark), time (as the guest printed it), kind (oneshot\|waveform\|predefined\|composed\|other), source: vibrator_service, duration_ms (the effect's steps summed, once through), amplitude (0-1, null for the default), effect? (click, tick...; primitives joined by commas), pattern? (a waveform's steps), repeat?, played_ms? (how long it ran), status? (finished, cancelled_by_user, ignored_background...), usage?, package?, uid?, reason?}. Read from the vibrator service's history (`dumpsys vibrator_manager`, API 30: `dumpsys vibrator`, times to the second), which is bounded: a long recording loses its oldest events. Returns {recording, since?, count?, events, unparsed?, unparsed_lines?, source, limits, backend_used}. A history line in a format this reader does not know is counted in unparsed (first lines in unparsed_lines, a note in limits) and never reads as no vibrations: when none of a history parses, read fails. Times print with no year or UTC offset: the year is inferred from the read and the offset at start is kept. backend: native is simee's own adb client, stock the `adb` binary. Not on iOS yet (#2948's in-process shim) |
| `prototype` | Android | yes | device, action(show\|patch\|dismiss\|status\|inspect\|await_event), spec?, id?, patch?, base_revision?, all?, timeout_ms?, name?, kind?, after_sequence?, backend?(auto\|native\|stock) | Android only (#3330): a prototype spec shown, patched, dismissed and read on the device through CtrlProxy's WebSocket (the CtrlProxy app must be running; the host reaches it over an `adb forward`). show: spec (an object, JSON text or a file path) is validated first and sent as show_prototype; an invalid one is refused with its JSON path before anything is sent. Returns {id, revision (the host's: 1 for the first show, one more for each show or landed patch), device}. patch: id and patch (an array of add, replace, remove, test and replaceNode ops on /data and /state) apply to the stored spec on the host and the result is validated, then patch_prototype is sent. base_revision is the revision the patch was built on: it is required when an op touches /state, and a revision that isn't the latest is refused as stale (with the latest) before anything is sent. Returns {id, revision, device_revision}. A device's own conflict answer comes back as its error text. dismiss: id, or all: true, sends dismiss_prototype and drops the events kept for it; returns {dismissed}. status: what the host knows without asking the device: the prototypes this session shows on it (or id's), each with its kept revisions (20 at most) and its event counts, and whether a connection is open. inspect: inspect_prototypes, the device's own list. await_event: id, waits up to timeout_ms (10000; at most 300000) for the prototype's next pushed event (a tap's emit, a change) that matches name, kind and after_sequence, each event delivered once in order; returns {event: {sequence, kind, name, payload}} or {event: null, timed_out: true}. One connection per device, kept between calls; a broken one is reported and dropped, never replayed (the request may have run), and the next call connects afresh. Native only: stock answers unsupported, since adb has no command for a prototype. iOS answers unsupported until its agent lands (#3321). Returns {backend_used} |
| `clipboard_get` | Android, iOS | no: it runs through simee's emulator (emu): its clipboard pipe or its display frames, which a physical device doesn't have | device; iOS: set? | The device clipboard's plain text, exact (unicode, newlines): returns {text}. iOS: `simctl pbpaste`. Android: emu's clipboard pipe (`clipboard get-hex` on its console, any API level whose guest runs the clipboard agent; not under the stock emulator) |
| `clipboard_set` | Android, iOS | no: it runs through simee's emulator (emu): its clipboard pipe or its display frames, which a physical device doesn't have | device, text; iOS: set? | Put plain text on the device clipboard, exact (unicode, newlines; empty clears it; at most 16 MiB of UTF-8), and confirm it: iOS reads it back (`simctl pbcopy` then `pbpaste`); Android waits up to 2 s for the guest to take it (emu's `clipboard set-hex` and `clipboard status`; not under the stock emulator) |
| `locale` | Android, iOS | yes | device, setting(language\|locale\|app_language\|time_zone\|rtl), value?, reset?, bundle_id?; iOS: set? | Read, set (value) or reset (reset: true) the device's languages (language: BCP 47 tags, most preferred first, commas between), region format (locale: one tag), one app's languages (app_language, with bundle_id), time zone (time_zone: an IANA name) or forced right-to-left layout (rtl: true or false; iOS: one app's with bundle_id, else every app's), each read back: returns {setting, value, bundle_id?, commands, restarted, restart_ms?, note}. iOS: AppleLanguages and AppleLocale in the device's global domain (a reset writes back what it held before) or the app's, TZ in the device launchd's environment (until it shuts down), AppleTextDirection and NSForceRightToLeftWritingDirection; apps relaunch to pick each up. Android over adb: language and locale both set the system locales (`settings put system system_locales`), applied by restarting the framework (`am restart`: every app stops; restarted and restart_ms say so) only when they aren't already in force; `cmd locale set-app-locales` (API 33+), `cmd alarm set-timezone` (API 29+; reset puts back the host's zone the emulator gave at boot), `debug.force_rtl` (apps lay out with it from their next start) |
| `add_media` | Android, iOS | yes | device, paths, album?; iOS: set? | Add photos and videos (paths: absolute host paths; JPEG, PNG, GIF, WebP, BMP, HEIC, AVIF, MP4, MOV, 3GP, WebM) to the device's library, so its photo picker and Photos app show them; each file's name and first bytes must agree, and every file is checked before the device is touched. Returns {added: [{path, kind, format, ...}], ...}. iOS: `simctl addmedia` (no WebM). Android over adb: `adb push` to /sdcard/DCIM/<album> (album: default simee) under a safe name that replaces nothing already there, a media scan (`content call ... scan_file` from API 30, else the MEDIA_SCANNER_SCAN_FILE broadcast; scan is null when it was refused, and from API 30 the provider's index on close then lists the file), then the media store read until it lists each file by its exact path (device_path, uri, indexed); names are unique ignoring case, as /sdcard is; HEIC from API 28, AVIF 31 |
| `add_files` | Android, iOS | yes | device, paths, location?(downloads\|documents), backend?(auto\|native\|stock); iOS: set? | Add documents (paths: absolute host paths; PDF, text (.txt, .md, .csv, .json, .xml, .html), RTF, Office (.docx, .xlsx, .pptx, .doc, .xls, .ppt), OpenDocument, EPUB and archives (.zip, .gz, .tar, .7z)) where the system file picker and Files app list them; each file's name and first bytes must agree (a CSV or other text format is any text), and every file is checked before the device is touched. Returns {added: [{path, format, mime, name, device_path, uri, ...}], location, directory, ...}. Android: `add_media`'s pipeline into /sdcard/Download (downloads, the default) or /sdcard/Documents: a push under a safe name that replaces nothing already there (ignoring case), the media scan, then the media store read until it lists each file by its exact path (uri, indexed), so DocumentsUI (ACTION_OPEN_DOCUMENT) lists it; stock scans and reads with adb's `content`, native through simee's guest agent's provider calls (API 30+). iOS: a copy into the Files app's On My iPhone (downloads: its Downloads folder; documents: its top), the local File Provider's storage found by its app group (group.com.apple.FileProvider.LocalStorage), under the host file's name or a numbered one, never replacing a file, then listed back (listed); simctl has no command for the Files app, so iOS has no stock path |
| `increase_contrast` | Android, iOS | yes | device, on; iOS: set? | Increase Contrast (Android: high-contrast text, `high_text_contrast_enabled`, and from API 34 the color contrast, `contrast_level` 1.0 or 0.0) |
| `accessibility` | Android, iOS | yes | device, text_size?, bold_text?, increase_contrast?, reduce_motion?, reduce_transparency?, color_filter?, invert?, magnification?, extra_dim?; iOS: set? | The display and text accommodations by one set of names on both platforms: sets the fields given and reads every one back, returning {fields: {<name>: {supported: true\|"partial"\|false, needs_relaunch, rendered_in_captures: boolean\|null, note, value?}}, commands}; a field the platform can't change has no value, and setting it is an error. Android over adb: text_size (a name, 0-11 or reset, as content_size), bold_text (`font_weight_adjustment` 300, API 31+), increase_contrast (as the method of that name), reduce_motion (animation scales 0; partial: an app reads them when it starts), color_filter (off, protanomaly, deuteranomaly, tritanomaly or grayscale: the daltonizer), invert, magnification and extra_dim (`reduce_bright_colors_activated`, API 31+); no reduce transparency. invert, color_filter and extra_dim are applied by the system but not drawn in the emulator's captured frames (rendered_in_captures: false). iOS: only invert (`InvertColorsEnabled`, which the framebuffer shows at once); every other field answers unavailable with its reason (docs/api.md "Accessibility") |
| `accessibility_reset` | Android, iOS | yes | device; iOS: set? | Put every accessibility field back to the system's default (Android: the settings deleted; iOS: invert off) and check each reads as one; answers as accessibility does |
| `dynamic_island` | iOS |  | device, suppressed, set? | Hide the Dynamic Island |
| `backlight` | iOS |  | device, on, set? | Display backlight |
| `keyboard_language` | iOS |  | device, language, set? | Software keyboard language (not on Android: a keyboard's language is its input method's subtype, which only that input method's settings choose; no host command sets it) |
| `hardware_keyboard` | Android, iOS | yes | device, on; iOS: set? | Connect the hardware keyboard (Android: the emulator's keyboard stays attached; off shows the on-screen keyboard beside it and on hides it, `show_ime_with_hard_keyboard`) |
| `keyboard_layout` | iOS |  | device, layout?, save?, restore_to?, set? | The hardware keyboard's layout: a name (`German`), a Mac input source (`com.apple.keylayout.German`), `host` (the Mac's current input source) or `restore` (what the device had before the first change); none reads. Puts a keyboard for the layout's language first in the device's `AppleKeyboards` with that `hw=` layout, posts AppleKeyboardsPreferencesChangedNotification, then switches the keyboard in use to that language as Simulator's "Use the Same Keyboard Language as macOS" does (`switched_to`; a restore switches back) and waits 3 seconds for apps to follow (about 3.5 s a call, about 7 s when the device saved its old keyboards over simee's and the call writes and switches again); no app is relaunched. A restore of a device that had no keyboards switches to its own language (`AppleLocale`, else `AppleLanguages`), whose default keyboards the switch saves. Answers the layout by name (one of `known`) and its device name (`hw`, e.g. `Swiss German`), the keyboards before and after, and the layouts known. An unknown name or a Mac layout with no exact row is refused with the list (not on Android: a physical keyboard's layout is chosen per input device in Settings, and no host command sets it). It changes what the keys the desktop and `key` send type (German checked on iOS 27.2 and 26.5, #1830), never `type`: `type`'s keys are still a US keyboard's, so after a non-US layout `type {text: "yz"}` types `zy` on German; use `type {mode: "paste"}` for exact text. A set and a restore also answer `note`, which say so. A read also answers `restore_to`, the keys a set changes as the device has them now; a `restore` given it as `restore_to` writes exactly that back and leaves what a plain `restore` puts back alone, and a set with `save: false` keeps nothing for a plain `restore` (the desktop follows the host's layout this way, #1244) |
| `ca_debug` | iOS |  | device, option, on, set? | Render overlay (see ca_debug_state for names) |
| `ca_debug_state` | iOS |  | device, set? | Every render overlay and whether it is on |
| `reset_keychain` | iOS |  | device, set? | Delete every keychain item |
| `memory_warning` | Android, iOS | yes | device; iOS: set?; Android: bundle_id? | Simulate a memory warning (Android: `am send-trim-memory` RUNNING_CRITICAL to bundle_id's process, by default the foreground app's) |
| `notify` | Android, iOS | yes | device, name; iOS: state?, set?; Android: bundle_id?, extras? | Post a Darwin notification (optionally setting its state). Android: a broadcast, `am broadcast -a <name>` as the shell user, to bundle_id's receivers or every registered one (since Android 8 a manifest receiver hears an implicit broadcast only with bundle_id; only an exported receiver hears the shell user, so one with android:exported="false" or registered RECEIVER_NOT_EXPORTED gets nothing while the call still succeeds), with extras by JSON type (string, null, boolean, integer: int or long, other numbers: float); a protected system broadcast is refused, and a broadcast has no state |
| `intent` | Android | yes | device, action \| data \| component, kind?(start\|broadcast\|service), type?, categories?, bundle_id?, extras?, flags?, user?, wait?, backend?(auto\|native\|stock) | Android: send an intent (`am start`, `am broadcast` or `am startservice`; default kind start). Give at least one of action, data or component; bundle_id restricts it to a package (`am -p`). extras is an object: a string, null, boolean, integer (int, or long past 32 bits), other number (float) or array of numbers or strings go by their JSON type (a string in an array can't safely hold a comma: `am` splits on it); {type, value} names one (string, null, bool, int, long, float, uri, component, int_array, long_array, float_array, string_array, int_list, long_list, float_list, string_list). flags are FLAG_ACTIVITY_*/FLAG_RECEIVER_* names or numbers; user is an id, current or all; wait (start only) is `am start -W` and answers the launch's status, activity, launch_state and total_time_ms. An `am` error (no activity to resolve, a protected broadcast, no such service) is an error; a broadcast answers its result code. Two paths: native (API 30+) is simee's guest agent, which builds the intent from typed fields and makes the binder calls `am` makes (startActivityAsUser, startActivityAndWait for wait, broadcastIntent, startService) and reports them as `command`; stock is adb's `am` and reports its command line. Both answer the same fields and `am`'s errors. A broadcast is native only below API 34: from 34 the system drops a result for a caller with no app, so auto runs stock there (which waits for the receivers) and native refuses |
| `app_links` | Android, iOS | yes | device, bundle_id, action(get\|set\|verify\|reset), domains?, state?, backend?(auto\|native\|stock); Android: user?; iOS: set? | A package's app links. iOS (#3052; native only: simctl has no associated-domains command): the app's applinks entries in swcd's database, in Android's shape: each domain's state (verified: approved, denied, or none), its site and user approvals, mode, last check, error and override; a domain the entitlement claims that swcd hasn't registered reads registered false. set verified (or approved) is simee's override: the site approved, every path matched and no re-check, so an https link to the domain opens the app with no apple-app-site-association fetch; denied denies it the same way; selected and unselected set the user's approval; no_response, reset and verify drop the approvals so swcd checks again. swcd is stopped around a write; reinstalling the app makes swcd check again, so set it after an install. Android 12+ (API 31): get reads `pm get-app-links` (id, signatures, each domain's verification state, each user's link handling and selected and unselected domains); set takes domains (host names, or all) and a state: selected or unselected (the user's choice, `set-app-links-user-selection`, for user, default 0) or a verification state (no_response 0, verified 1, approved 2, denied 3, or that code; `set-app-links`); verify asks the system to verify again (`verify-app-links --re-verify`, which finishes after it returns: get reads the result); reset clears the package's state. Every action but get answers the links as they read afterwards. Two paths: native (API 31+) is simee's guest agent calling `DomainVerificationManager` (get, and set to verified), reporting its calls as `commands`; stock is adb's `pm`. A user's selection (shell lacks UPDATE_DOMAIN_VERIFICATION_USER_SELECTION), verify, reset and the other states are `pm`'s alone: auto runs stock for them and says why. Native reads the API's coarser states: none, verified, denied, legacy_failure and verifier codes exactly; an unmodifiable verified domain reads approved, or system_configured for a system app; migrated and restored read modifiable_verified; a verified domain the user also selected reads disabled |
| `biometric` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, action(match\|nomatch\|enroll\|unenroll), face?; iOS: set?; Android: finger_id?, pin?, timeout_s? | Touch ID / Face ID. Android: the fingerprint sensor (the console's `finger touch <id>` then `finger remove`): match touches an enrolled finger (finger_id, default 1), nomatch one that isn't (default 99); enroll (#2473) drives Settings' enroll flow until `dumpsys fingerprint` counts one more: it confirms the screen lock with pin (required: set one with screen_lock first; never logged or echoed), taps through the intro and consent, and touches the sensor with finger_id (default 1); screens are matched in English; up to timeout_s (180); returns {enrolled, finger_id, enrolled_before, enrolled_count, touches, taps, pin_entries}; clearing the screen lock removes the fingers. unenroll and face are iOS's |
| `exec` | Android, iOS | yes | device, program, args?, env?; iOS: set?; Android: timeout_s?, max_bytes?, root? | Run a program inside the device; returns stdout/stderr. Android: over adb as the shell user, the argv passed through unchanged (quoted, so nothing in it is expanded; a program can't start with `-`), with exit_code; past timeout_s (30, at most 86400) it is stopped and the call fails, and a stream that reaches max_bytes (8 MiB) is cut there (truncated true) and the program stopped if it still ran (exit_code null). Stopping it stops its process group, so what it started too. root is Android only (an iOS simulator refuses root: true before anything runs). On Android, root: true runs it as root (adbd's own root, else `su 0`; #2474): on a device with neither (a user build) the call fails before anything runs and never falls back to the shell user |
| `logs` | Android, iOS | yes | device, last?, stream?(false), since?, regex?, backend?(auto\|native\|stock); iOS: predicate?, stop_stream?(false), set?; Android: lines?, bundle_id?, tag?, min_level?, buffer?, clear?(false) | Log lines (default 1m): iOS's unified log; Android's console and logcat (info+), up to lines (1000), by bundle_id, tag, min_level (V..F). stream: a kept stream (iOS: stop_stream ends it). regex filters lines. backend, since (Unix ms), buffer (comma-separated main, system, crash, events, radio; default all) or clear (empties them) read once, with backend_used (Android: buffers, cleared). Native: simee's agent on logd (Android 30+), CoreSimulator (iOS). Stock: adb logcat, simctl |
| `processes` | Android, iOS | yes | device; iOS: set? | Device processes with CPU and memory. Android: the guest's `ps -A` (cpu is CPU time over the process's life), each app process with its package |
| `kill` | Android, iOS | yes | device, pid \| bundle_id, signal?; iOS: set?; Android: force? | Signal a device process (default 15, SIGTERM). iOS: bundle_id signals the app's. Android: bundle_id stops the app instead (`am force-stop`); a process the shell user may not signal is signaled as root (`su 0`, on google_apis images); init, zygote, zygote64, system_server, surfaceflinger, servicemanager, hwservicemanager, vndservicemanager, vold, lmkd, logd, adbd, netd, installd, ueventd, keystore2 and statsd are refused unless force |
| `connections` | Android, iOS | yes | device, bytes?; Android: dns?; iOS: set? | Open sockets of device processes (Android: the guest kernel's /proc/net/tcp, tcp6, udp and udp6, matched to processes by the socket inodes in /proc/<pid>/fd, as root where the image has su; each row has the socket's uid, and pid is null for one no process could be matched to, as another user's is without root). bytes: TCP rows get bytes_in and bytes_out, the counts for that socket (iOS: nettop's flow, one host spawn; Android: ss's tcp_info in the same adb call, as root only: without su there are none); UDP rows and sockets the platform doesn't list have none. With bytes, iOS TCP rows also get opened (unix ms): when the kernel created the flow, from the network statistics nettop reads (NetworkStatistics' startAbsoluteTime, in this process, no spawn). Android TCP rows get opened under simee's emu when the connection crossed its NAT: when its SYN reached the NAT, on the host's clock (the console's network flows, one console command); the guest kernel records no open time (ss's tcp_info, /proc/net/tcp and the socket inode's times, which sockfs leaves 0, have none), so loopback and adb sockets, listeners, UDP and the stock emulator's rows have none. Under simee's emu, Android rows also get host: the name the guest last resolved to the remote address through the NAT's resolver by when the socket opened (else the soonest after), from the console's network dns (one console command): only what that recent log still holds, its last 512 DNS messages, so a busy device's older sockets lose their host within seconds, and a name counts for at most its answer's TTL or 10 minutes; a row with no such lookup has no host, and its remote stays the address (never a reverse lookup). dns (Android, simee's emu): the log's lookups follow the sockets as rows {kind: "dns", id, name, type, rcode, addresses, cnames, asked, answered} (id: the DNS message's; times unix ms, null for a half the log lost or an answer not yet back) |
| `traffic` | Android, iOS | yes | device; iOS: set? | Bytes in/out per device process (Android: per app uid since boot, from the kernel's eBPF mAppUidStatsMap as dumpsys prints it, or /proc/net/xt_qtaguid/stats on Android 9 and older; each row has the uid, and pid is the app's own process, null when it isn't running or the uid is shared) |
| `mem_leaks` | Android, iOS | yes | device, bundle_id \| pid, raw?, timeout_s?(120), save?; iOS: set? | Leaked memory of a running app (iOS: the host's `leaks`; Android: libmemunreachable's scan, debuggable or shell-profileable apps, at most the 100 largest leaks, timeout_s ignored): totals, and the leaks grouped by type and allocation stack, most bytes first, each with its instances and stack (innermost frame first; launch with malloc_stack_logging for stacks). raw adds the report as printed; save keeps the report as a memory artifact (mem_artifacts), on iOS with the leaks' .memgraph for Xcode |
| `mem_heap` | Android, iOS | yes | device, bundle_id \| pid, raw?, timeout_s?(120), save?; iOS: set?; Android: gc_first?(true), record?, limit?(500), retained?(false), top?(20), path_to? | A running app's heap by class: zones, node and byte totals, and every class with its count, bytes and average size, most instances first. iOS: the host's `heap`; raw adds the report as printed. Android: an `am dumpheap` hprof (freezes the app while written; a debuggable app, or any app on a userdebug image), kept as a record (answered as `record`, with its id and path); record reads a kept one; retained adds what each class and the `top` biggest objects keep alive (retained sizes and dominators) and the leaked Activities, Fragments, Views and ViewModels (`top` of them, each with its shortest path from a GC root and the field holding each step), and with path_to (an object id as 0x…) the shortest path from a GC root to it; raw adds what `am dumpheap` printed. Either way the hprof (always kept) or, on iOS with save, the report is listed by mem_artifacts |
| `mem_vmmap` | Android, iOS | yes | device, bundle_id \| pid, raw?, timeout_s?(120), save?; iOS: set? | A running app's memory regions (iOS: the host's `vmmap --summary`; Android: /proc/<pid>/smaps by kind of mapping, as root on a google_apis image, else through `run-as <package>` for a debuggable app, as on a google_apis_playstore image): each region type's virtual, resident, dirty, swapped and (iOS) volatile and empty bytes and count, the iOS malloc zones, and the totals. raw adds the report as printed; save keeps it as a memory artifact |
| `mem_history` | iOS |  | device, bundle_id \| pid, address, raw?, timeout_s?(120), set? | The allocation stack of an address in a running app (the host's `malloc_history`), as events with their stacks; needs the app launched with malloc_stack_logging (MallocStackLogging=1 logs live allocations only). raw adds the report as printed |
| `hang_watch` | iOS |  | device, bundle_id \| pid, action?(start), threshold_ms?(2000, at least 250), since?, set? | Watch a running app's main thread for stalls (iOS only). start reads the thread's scheduler state through libproc (a poll costs microseconds; every second, or twice per threshold under 2 s) and, once it has been running at 50% of a core or more for threshold_ms, captures its stack with the host's `sample`: one event {seq, kind: "hang", pid, stalled_ms, stack} per stall. status lists the events after `since` (a seq); stop ends the watch and answers its events. Finds CPU-bound stalls only: a thread blocked on a lock or I/O looks idle. Android: its ANRs are in crash_reports, with the blocking stack |
| `mem_meminfo` | Android | yes | device, bundle_id \| pid, raw?, details?(true), timeout_s?(120), save? | A running app's memory by category (`dumpsys meminfo`, any app, no root): each category's PSS, private dirty and clean, swapped and heap bytes, the total, with details the Dalvik rows, and the Views, Activities and other object counts. raw adds the report as printed; save keeps it as a memory artifact |
| `mem_alloc_sites` | Android | yes | device, bundle_id \| pid, raw?, timeout_s?(120), limit?(500), save? | Where a running app's live native memory is allocated from (malloc_debug's `backtrace` heap dump, `am dumpheap -n`; needs the app launched with malloc_stack_logging, a userdebug image): its allocation stacks with the live count and bytes of each, most bytes first, the sizes allocated and each frame's image and file offset. The dump has no pointers, so this is Android's answer in place of mem_history, not a join by address. raw adds the dump as printed; save keeps it as a memory artifact |
| `ui_updates` | Android, iOS | yes | device, app, source?, duration_s?(5), top?(50); iOS: set?, keep_trace?, skips?, causes?, relaunch?, dsym?; Android: mapping? | Which UI of a running app updated over a window of duration_s (the caller drives the app meanwhile): totals and the nodes that re-ran most, each with its file, line, updates, skips, time and causes where the source sees them, and what the source can't see (limits). iOS, SwiftUI view body evaluations: source trace (default; the app's own AttributeGraph trace, launched with ui_trace; relaunch true terminates an app that wasn't and launches it again with the tracer, resetting its state, and the result says relaunched; skips or causes true traces at level 3, about 2.7 times the bytes, and fills skips and causes as classes (a dynamic property: @State, @StateObject or @ObservedObject, which the trace can't tell apart; @self, a parent-passed input; observation) and cause, each update's class counted (parent, dynamic_property, observation, initial, unknown, or classes joined by +); file and line are each app view's var body line from the build's dSYM: dsym, else one beside the app or that Spotlight indexed for its UUID, else null and why in limits) or instruments (xctrace's SwiftUI template, the default device set; fills causes). Android, Compose: source inspector (default; simee's agent in the app's runtime counts every restartable composable's updates and skips, a debuggable app; mapping is a minified app's R8 mapping.txt, at most 300 s) or trace (the Compose runtime's own trace sections in a Perfetto capture: passes, frames and update time from any app, per-composable counts and causes when it bundles runtime-tracing, no skips, at most 120 s). Each window is kept as a ui_updates record (record, or null and why in limits); on iOS, keep_trace keeps the raw .ag-trace or .trace in it too (trace_file) |
| `method_trace` | Android | yes | device, app, duration_s?(3), top?(30) | ART method tracing of a running Android app over a window of duration_s (at most 8; the caller drives the app meanwhile): every method entry counted, so the calls are exact, with each method's wall time (total and self), CPU time and threads. composables lists the Compose functions (methods that take the compiler's Composer) by calls, methods every method by total time, threads each thread's calls. The app must be debuggable or have <profileable android:shell="true"/>; any other writes an empty trace and the call says so. A traced app writes about 25 to 30 MB a second, read back over adb and dropped (nothing is kept), and runs slower while it is traced; calls include a composable's skipped runs. Android only; the exact version of ui_updates' counts, with time |
| `profile_vm` | Android | no: it samples from simee's emulator (emu) and its hypervisor, which a physical device doesn't have | device, seconds?(10), rate?(1000) | A whole-system CPU profile sampled from the hypervisor for seconds (1 to 600) at rate Hz (10 to 10000): emu stops every vCPU together each round, walks its frame-pointer stack through the guest's page tables and lets it go on, with nothing running in the guest. A vCPU halted in WFI is idle. The guest kernel's frames are named from /proc/kallsyms, read as root (su 0, a google_apis image) with kptr_restrict lowered for the one read; user-space frames are [unknown] for now. Writes folded stacks (a flame graph's input) and a Perfetto trace beside emu's raw samples in the AVD's state dir (each profile keeps the newest 5 sessions' files there and removes older ones), and answers with their paths, the kernel, user and idle shares, the hottest leaf functions (top), the rounds missed and the time sampling held each vCPU out of the guest (overhead). Past 5% of the vCPUs' time the rate halves (slowed). simee's emu on Apple silicon only |
| `touch_latency` | Android | no: it runs through simee's emulator (emu): its clipboard pipe or its display frames, which a physical device doesn't have | device, gesture?(tap\|swipe), samples?(20), x?, y? | Touch-to-pixel latency (#2521): sends the gesture `samples` times and times each input (a tap's touch down, or each move of a swipe, 10 moves 60 px right and down per swipe) from the moment simee hands it to the device to the first display frame that changes the 64x64 region around the touch, as a frame client of emu's display socket sees it. Turns on the pointer location overlay (system/pointer_location, whose crosshairs mark every touch) for the run and puts the setting back afterwards, also when the run fails. Answers median, p90, p99 and max in ms over the inputs that changed a frame, and `missed`, those that changed none within 3 s. One warm-up gesture first is not counted. Gestures start at x, y (device pixels; default (700, 1500) scaled to the screen); a tap or swipe there acts on whatever is under it, so start on a still screen (a launcher's empty workspace; swipe on a list). samples is 1 to 500; each tap takes about 0.4 s. simee's emu only. Not on iOS: nothing draws every touch into the framebuffer |
| `containers` | Android, iOS | yes | device, sizes?; iOS: backend?(auto\|native\|stock), set?; Android: root? | App data and bundle containers. Android: each third-party app's data dir (`data/user/0/<package>`) and APK dir; the file methods take paths in one app's container (`data/data/<package>`, `data/user/<n>/<package>`, `sdcard/Android/data/<package>`, the APK dir read only) and reach it through run-as for a debuggable app, otherwise as root when adbd is root or `su 0` works. None of them runs `adb root` unless given root: true, since it restarts adbd and drops the device's adb forwards and open shells. iOS: each app's containers found by their metadata; native reads it in process, stock runs `plutil` per container (the list is the same either way and, being a list, names no backend_used) |
| `ls` | Android, iOS | yes | device, path?; iOS: set?; Android: root? | List a directory under the device data dir (Android: in an app's container) |
| `read` | Android, iOS | yes | device, path; iOS: set?; Android: root? | Read a file (base64; Android: at most 128 MiB) |
| `write` | Android, iOS | yes | device, path, text \| base64; iOS: set?; Android: root? | Write a file |
| `rm` | Android, iOS | yes | device, path; iOS: set?; Android: root? | Remove a file or directory |
| `du` | Android, iOS | yes | device, path?; iOS: set?; Android: root? | Size in bytes (Android: of a path in an app's container) |
| `clear_container` | Android, iOS | yes | device, path; iOS: set?; Android: root?, pm_clear? | Empty a container (an app's data) without deleting it (Android: or a directory in one. pm_clear: true clears an app's whole data dir with `pm clear --user <n>` instead, which reaches a release app without root but also stops the app, wipes its external dir and resets its runtime permissions) |
| `defaults_read` | iOS |  | device, domain, set? | Deprecated, removed next release: use `prefs_read`. Read a preferences domain |
| `defaults_write` | iOS |  | device, domain, key, value, type?, set? | Deprecated, removed next release: use `prefs_write`. Write a preference (type: string\|int\|float\|bool) |
| `prefs_stores` | Android, iOS | yes | device, bundle_id; iOS: set? | An app's preference stores, each with the id the other prefs_* methods take: Android `shared_prefs/<name>.xml` and DataStore `datastore/<name>.preferences_pb`, iOS the app's domain (its bundle id) and its app-group suites; any other iOS domain is reachable by its name |
| `prefs_read` | Android, iOS | yes | device, bundle_id, store?, fresh?; iOS: set? | Every key of an app's preference stores (or one) with its typed value, {type, value}: string, int, long, float, double, bool, string_set (Android), date (ISO 8601), data (base64), array and dictionary (iOS; of typed values), and the read-only unsupported {native, raw} for what no type holds exactly. iOS reads integers as long and reals as double. Without store, each store answers {store, values} or {store, error}. fresh (iOS): read through cfprefsd, one in-device call, for writes it hasn't flushed to disk yet (it flushes about every 10 s) |
| `prefs_write` | Android, iOS | yes | device, bundle_id, store, key, value, type(string\|int\|long\|float\|double\|bool\|string_set\|date\|data\|array\|dictionary); iOS: set? | Set one key to a typed value (refused when the value isn't of its type or the store can't hold the type); visible says whether the app sees it now or after_relaunch, app what was done to the app for it (untouched, stopped, relaunched: a running Android app writes its old values back over the file), with a note on why |
| `prefs_delete` | Android, iOS | yes | device, bundle_id, store, key; iOS: set? | Remove one key; visible and app as prefs_write's |
| `prefs_batch` | Android, iOS | yes | device, bundle_id, store, ops([{key, type, value} \| {key, delete: true}]); iOS: set? | Set and remove several keys of one store, all or nothing: every op is checked first (each key once), then the store is written once or not at all |
| `prefs_watch` | Android, iOS | yes | device, bundle_id, store?, cursor?, wait_ms?, stop?; iOS: set? | Changes to an app's preference stores (or one), as `logs` stream does: the first call starts a feed in this process and returns a cursor; a call with it returns the changes since, {store, key, old, new, at}, oldest first, waiting up to wait_ms (at most 60000) for one, and the next cursor (reset: the feed restarted, re-read; missed: changes dropped unread past its 16 MiB; ended: the device stopped or nobody read it for 5 minutes, and a call without a cursor starts anew; stop: true with a cursor ends its feed now) |
| `sdk_events` | Android, iOS | yes | device, bundle_id?, cursor?, kinds?(navigation\|interaction\|handled_exception\|crash\|anr\|hang\|notification_action\|custom), wait_ms?, backend?(auto\|native\|stock); iOS: set? | The events the AutoMobile SDK in the device's apps sends over its channel, as a cursor feed and a long poll like prefs_watch (docs/design/sdk-channel.md): the events after cursor (the oldest kept when left out), oldest first, and the next cursor, waiting up to wait_ms (at most 60000) for one. Answers {events: [{bundle_id, kind, seq, event}], cursor, dropped, connected}; event is the SDK's own JSON. kinds filters (custom: any type but the others'; the network, log, frame metrics, storage and lifecycle events never appear: other methods read those). Without bundle_id it reads every bundle of the device, merged in arrival order. dropped: events its log (10,000 or 16 MiB per bundle) evicted before the cursor got to them. A cursor from an older log (the device's channel started over) is refused with how to restart. The channel's endpoint is per platform (Android: a socket the emulator serves or an adb reverse port, #2479; iOS: a loopback port, #2480): a device with none, or no app connected, waits out wait_ms and answers no events with connected: false, which is not an error. backend: stock answers unsupported: adb and simctl have no SDK channel |
| `observe` | Android, iOS | yes | device, backend?(auto\|native\|stock); iOS: set?, automation?(assert\|off\|report; report: the deprecated name of off) | Every window on every display with its accessibility tree, in one read by the device's resident reader: an observe frame of wire format v1 (docs/observe.md: {wire, frame, platform, device, epoch, seq, captured_ns, device_uptime_ms, source, read_ms, displays, focus, windows} and backend_used). Android: simee's UiAutomation server (app_process, no APK), started by the first observe or watch and left running until observe_stop or a reboot ends it; while it runs it holds the device's one UiAutomation connection. iOS: simee's accessibility helper in the simulator, kept per device by a long-lived process; every iOS frame says automation (whether the device-wide automation mode was on), its display in the interface's orientation (width and height as turned, rotation in clockwise quarter turns from portrait) and errors (one {pid, app, error} per process whose read failed, the others' windows still in the frame). iOS turns it on (without it, no windows) until observe_stop or a one-shot call's end puts it back (if simee and the helper are killed, the next start does); automation: off never sets it, assert fails busy instead of reading. backend: native is the resident reader, which auto runs first. Android's stock path (#2432) is uiautomator dump in the same frame shape (source: uiautomator, path keys p0.1.2, the active window only, no heading, state description or keyboard; docs/observe.md "The stock path"), which auto reads when the reader can't start on the device (unsupported, not_built); it answers busy while simee's reader holds UiAutomation (observe_stop releases it). iOS's stock answers unsupported and says what simctl lacks. An error starts with its code, busy (another UiAutomation client holds the connection, or another simee process asserts the iOS device's automation mode), not_booted, not_built (the reader can't be built: Android's dex, iOS's helper), unsupported or extract |
| `watch` | Android, iOS | yes | device, cursor?, wait_ms?, stop?, kinds?(toast\|snackbar\|live_region\|announcement\|notification); iOS: set?, automation?(assert\|off\|report; report: the deprecated name of off) | The device's UI as a feed, a long poll like prefs_watch: without a cursor it starts (or joins) the device's feed in this process and answers {cursor, frames: [an observe frame]}; with the cursor, the diff frames since (docs/observe.md "Diffs"), oldest first, each based on the one before, waiting up to wait_ms (at most 60000) for one, and the next cursor (reset: true with a whole observe frame when the cursor's diffs are gone: replace what you hold; ended: the feed ended, with error saying why when the reader failed, or nobody read it for 5 minutes, answered to its cursor from then on; a call without a cursor starts anew; stop: true with a cursor ends it now and answers stopped: true and ended: true, or stopped: false with a note when the cursor's feed had already ended or isn't one this process runs). Every answer also carries events: the transient UI after the cursor that frames miss (docs/observe.md "UI events"; Android: toasts, snackbars and other live regions, announcements, notifications; iOS: announcements, with VoiceOver off; each with kind, text, package, device_uptime_ms and captured_ns), oldest first, of kinds (all when left out), each appearance once; events_dropped: true when the cursor is behind the 256 the feed keeps. iOS reads through the helper observe keeps, after an accessibility notification or simee's own input; automation as observe's. Errors as observe's |
| `observe_stop` | Android, iOS | yes | device; iOS: set? | Stops the device's UI reader and gives back what it holds: on Android, simee's UiAutomation server releases the device's one UiAutomation connection and exits, so uiautomator, instrumentation tests and AutoMobile can connect. The device's watch feed ends (its cursor answers ended: true) and this process's observe connection closes. Answers {stopped: whether a reader was running, watch_ended: whether a watch feed was}; the next observe or watch starts the reader again. iOS: the device's accessibility helper exits, and puts back the automation switches an assert changed. Errors as observe's |
| `act` | Android, iOS | yes | device, window, key, action, args?, expect?, backend?(auto\|native\|stock); iOS: set? | Runs an accessibility action on one node through the device's UI reader (docs/observe.md "Actions"), addressed as observe and watch address it: window is the window's id, key the node's key. action is one the node's actions list (click, long_click, focus, accessibility_focus, select, scroll_forward, scroll_backward, set_selection, set_text, expand, dismiss... or custom:<label> / custom:<id>) or clear_text; args are the action's own: set_text {text}, set_selection {start, end}, scroll_to_position {row, column}, set_progress {value}, next_at_movement_granularity {granularity, extend_selection?}, scroll_in_direction {direction}. Answers {accepted: whether the framework accepted it, offered: whether the node listed it, window, key, action}. A window or key that is gone is refused with the code stale and nothing is performed: observe again. A key names a View, and a list that recycles its rows keeps the key when it rebinds the row to other data, so without expect a recycled row is acted on; expect {label?, value?, identifier?} (each a string or null, as observe gave them) is checked on the device first and a node that differs is refused with stale. An action is never sent twice: an error with the code ambiguous ("ambiguous: the action may or may not have run...") means the connection failed after it was sent, so observe before sending it again. Errors as observe's, plus stale. tap, swipe and type keep working on coordinates. iOS (#2434) runs set_text, append_text and clear_text on a text field: a tap focuses it, Cmd+A and Delete empty it, the text is typed as type types it, and the answer adds value (read back; null for a secure field), secure and verified (false with a warning when the field holds something else after 3 s); it waits at most 10.2 s in all (two 3 s focus taps, 0.6 s to empty, the 3 s read-back), plus the typing. verified: false is an edit that ran: don't send it again. Once a key has reached the field no error is stale: a field gone or unreadable after the typing answers value: null, verified: false and a warning, a device gone at the read-back answers not_booted (keys may have been sent), and a failure partway is ambiguous. A secure field's pasted text is taken off the pasteboard after. No stock path. iOS's node actions (#2429; docs/observe.md "Actions on iOS"; iOS 26.5 to 27.2, else unsupported): click, increment, decrement, show_on_screen, scroll_/page_ forward/backward/up/down/left/right, dismiss, focus, custom:<name>, activate_link {text?, occurrence?}, long_click, press_and_hold {duration_ms?}. A long press, and the tap after a refused click or focus, land only where the node is on top in a fresh read (no keyboard, alert or bar over it), else a long press is refused naming what covers it and a refused click answers no_tap; the tap also needs the node unchanged after the refusal. via: hid means that second attempt. The answer adds via (ax or hid) and ax_error. Android (#2432): backend native is the reader; stock reads the screen with uiautomator dump, finds the node by its window and key (a stock frame's), checks expect, and runs input at its bounds: click and focus tap its center, long_click holds it 1 s, scroll_forward and scroll_backward swipe across it, set_text and clear_text tap it, press Delete once per character it shows and type with input text (printable ASCII only); other actions answer unsupported. Its answer adds via: input, and accepted means the input was delivered. auto runs the reader, and input only when the reader couldn't start on the device. append_text is iOS's |
| `global_action` | Android, iOS | yes | device, action(back\|home\|recents\|notifications\|quick_settings\|power_dialog\|toggle_split_screen\|lock_screen\|take_screenshot\|keycode_headsethook\|accessibility_button\|accessibility_button_chooser\|accessibility_shortcut\|accessibility_all_apps\|dismiss_notification_shade\|dpad_up\|dpad_down\|dpad_left\|dpad_right\|dpad_center\|menu\|media_play_pause); iOS: set? | Runs a global action through the device's UI reader, as an accessibility service would: back, home, recents, the notification shade, quick settings, the power dialog, lock screen and more (each from the API level that added it; an older device answers accepted: false). Answers {accepted, action}. iOS (#2429): home only (the Home button; the answer adds via: hid); the others answer unsupported. Errors as observe's |
| `hit_test` | Android, iOS | yes | device, x, y, display?; iOS: set? | The node at a screen pixel (x, y in screen pixels, as tap takes them; display a display's id from observe, 0 by default), from one observe read: the topmost window holding the pixel, then its deepest node holding it that is visible to the user. Answers {hit, window, key, node (its fields, no children), seq: the read's}; hit: false with nulls when no node is there. Pass window and key to act (iOS: its text edits). iOS reads through its helper as observe does, in framebuffer pixels. Errors as observe's |
| `foreground` | Android, iOS | yes | device, backend?(auto\|native\|stock); iOS: set? | What is in front of the device: {bundle_id, pid} of the foreground app (the launcher's or SpringBoard's when no app is), Android's resumed activity (activity, fully qualified), task_id and user, screen_on, locked (the lock screen is in front: the keyguard shows and no app shows over it), keyguard_showing (the keyguard, iOS: SpringBoard's lockstate, shows at all, an app such as Camera may be over it), and on Android secure (unlocking needs a credential) and rotation (degrees, as rotate reports it), on iOS orientation (as rotate takes it) and app_switcher. A field the platform doesn't have, or the read didn't say, is null. backend: Android's paths run one shell of dumpsys activity, window policy, power and window displays, native over simee's own adb client (no adb binary; devices simee's emu runs), stock over `adb shell`; iOS's native path reads the apps on screen through observe's helper (the first call starts it, about 3 s) and SpringBoard's lockstate and hasBlankedScreen notification states through CoreSimulator; iOS's stock path reads the same states with `simctl spawn <udid> notifyutil -g`, the running apps with `simctl spawn <udid> launchctl list`, and the front app from the host's `ps -o pid=,pri=`: the one app above the default band (31), or the highest when it is in the focal band (47, RunningBoard's UserInteractiveFocal role) and no other is, SpringBoard when no app is above 31, null when the apps can't be told apart (the home screen's widget renderer counts as SpringBoard on both paths); it has no orientation or app_switcher (null). The stock front app is a heuristic: pri is the current priority of a process's highest thread, which a busy main thread lowers and a real-time thread raises, so auto stays native, which reads the apps on screen. On iOS a read that fails leaves its fields null; the call fails only when every read did |
| `wake_and_unlock` | Android, iOS | yes | device, pin?, timeout_s?(20), backend?(auto\|native\|stock); iOS: set? | Wake the screen, dismiss the lock screen and say what the screen shows after: {unlocked: true, was_asleep, was_locked, steps (wake, dismiss, enter_pin, in the order they ran), state (as foreground answers it; on iOS only its lock and screen fields)}. A device already awake and unlocked is left alone. A secure lock (Android: a PIN, pattern or password) needs pin (digits), typed only once SystemUI says the PIN bouncer is on screen (waited for up to 5 s) and never retried, logged or echoed; it is on no host process's command line (native sends it over simee's adb socket, stock on `adb shell`'s input), but inside the guest `input text`'s command line holds it while it runs. A secure lock without one, a PIN bouncer that never shows (a pattern or password lock; nothing is typed), a wrong PIN, a keyguard behind an activity shown over it (a call, an alarm, the secure camera; nothing is typed), a lock state that can't be read, or a lock screen still up after two dismissals is an error saying which. Android: `input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `input text` and KEYCODE_ENTER, the lock read as foreground reads it and the bouncer from SystemUI's dump; native runs them over simee's own adb client (no adb binary; devices simee's emu runs), stock through the `adb` binary. iOS: simulators have no passcode (pin is refused): Home wakes the screen and a swipe up from the bottom edge dismisses the lock screen, with SpringBoard's lockstate and hasBlankedScreen read between steps; the stock tools send no input, so iOS has only native |
| `keyboard` | Android, iOS | yes | device, hide?, backend?(auto\|native\|stock); iOS: set? | The software keyboard: {shown, type (text\|number\|decimal\|phone\|email\|url\|datetime), return_key (return, go, search, send, done, next...), return_label, window}, as observe frames give it (docs/observe.md "Keyboard"); with no keyboard shown every field but shown is null. hide: true hides a shown keyboard first and waits up to 2 s for it to go (an error says it didn't), answering the state after with hidden: whether this call hid it. Native reads one observe frame through the device's UI reader (iOS: the first call starts its helper, about 3 s); Android hides with the reader's global Back, iOS with a hardware key (F13), which puts the software keyboard down only while the hardware keyboard is connected (the default) and keeps it down until hardware_keyboard {on: false} (the result carries a `warning` saying so; a later field then reads shown: false). Android's Back as hide reads first, so a keyboard already gone is not Backed, but one that goes between the read and the Back lets Back reach the app. Android's stock path is `adb shell dumpsys input_method` (mInputShown and the served field's inputType and imeOptions; no window or return_label) and hides with `input keyevent KEYCODE_BACK`. iOS has no stock path (simctl can't read the keyboard): backend stock is refused as unsupported |
| `ime_action` | Android, iOS | yes | device, action(go\|search\|send\|done\|next), backend?(auto\|native\|stock); iOS: set? | Performs the focused text field's editor action, as its return key does: {action, return_key, via}. Refused before anything is sent when no keyboard is shown, or when the keyboard's return key is another action (a field whose key is search can't be asked for done; return, a multi-line field's Enter, matches none), so observe or keyboard says which to ask for. Android native performs ACTION_IME_ENTER on the focused node through the UI reader (act ime_enter, API 30+), which the field's OnEditorActionListener receives with the action's id; stock sends `input keyevent KEYCODE_ENTER`, which the listener receives as IME_NULL with the key event. Android native also can't act (and auto runs stock) when the frame has no focused node or the keyboard doesn't name its return key (Gboard's toolbar after a hardware key); stock then reads imeOptions and refuses, sending nothing, when the field names no action (input type none: a TYPE_NULL view, a WebView, no EditorInfo). A refusal from a screen native read (no keyboard, another return key) doesn't fall back. iOS taps the keyboard's return key (refused while it is disabled, as over an empty search field), or presses HID Return when the keyboard shows none (that result carries a `warning`: the simulator is left in hardware-keyboard mode, so the software keyboard stays down on later fields until hardware_keyboard {on: false}, and an ime_action refusal for a hidden keyboard says so); it has no stock path |
| `system_alert` | Android | yes | device, press?(accept\|deny\|<label>), backend?(auto\|native\|stock) | Android: the system alert on top of the screen (an ANR or crash dialog, a runtime permission prompt, any AlertDialog), and with press the button that answers it. Without press: {alert: null \| {kind(anr\|crash\|permission\|location\|other), title, message, buttons: [{label, kind(allow\|allow_once\|deny\|other), window, key, id, bounds}], window, process, system_process}}. press is accept (the first allow button, else the first allow-once one), deny (the first deny one), or a button's label matched whole, ignoring case; the result adds {pressed: the button, via}. A crash dialog has only a close button, which accept and deny both press. An ANR of a system process (System UI, the launcher, the phone), or of one the frame doesn't name, is answered with Wait only: accept, deny and `Wait` press it, and a label that names Close app or App info is refused, so the method never kills a process the device needs. A press with no alert showing, or one that names no button, is refused before anything is sent (and doesn't fall back to the other path, which would read the same screen). Native reads the UI reader's frame and presses with `act click` on the button's node; stock reads `uiautomator dump` (about 2 s) and taps the node's bounds with `input tap`. Both report backend_used. iOS answers unsupported until its alerts land (#2449) |
| `db_list` | Android, iOS | yes | device, bundle_id; iOS: set? | An app's SQLite databases (Room, Core Data, GRDB, raw SQLite): {path, name, container, bytes, wal_bytes}, path as the file methods take it. iOS: the app's data container and its app groups', on the host; Android: its data directory, through run-as (a debuggable build) |
| `db_tables` | Android, iOS | yes | device, bundle_id, path, snapshot?; iOS: set?; Android: root? | A database's tables and views with their columns, {name, type, sql, columns: [{name, type, not_null, default, pk}]}, read as db_query reads |
| `db_query` | Android, iOS | yes | device, bundle_id, path, sql, params?, limit?(1-10000), snapshot?, if_changed?; iOS: set?; Android: root? | Read with the platform's own `sqlite3 -json` (the host's on iOS, the guest's as the app on Android): read-only, at most limit rows (500 unless asked), {columns, rows, row_count, truncated, token}. params binds ?1 or :name ({"1": v}, {"name": v}; a blob as {base64}). Reads the live database through SQLite's own locking (WAL included); snapshot: true reads a consistent copy of the database and its WAL instead. token is the database's and its WAL's size, inode and time and the WAL index's header, read before the query; if_changed: <token> (sent with the same path and sql) answers {unchanged: true, token} from those alone while they are the same, so a poller re-reads only after the app commits. Android `root: true` (db_query and db_tables; #2563) is for an app that isn't debuggable, which run-as refuses: it runs as root (adbd's own, else `su 0`; never `adb root`, which restarts adbd) and reads a copy made in /data/local/tmp, so the app's own files are never opened by root; a device with no root fails before anything runs |
| `db_exec` | Android, iOS | yes | device, bundle_id, path, sql, params?, limit?(1-10000); iOS: set?; Android: stop_app? | Write with `sqlite3`: {changes, columns, rows (what RETURNING gave), app, running, through, note}. It goes through SQLite's own locking beside the running app, which reads the rows on its next query but whose caches (Room observers, Core Data objects) don't see it; Android stop_app: true runs am force-stop first |
| `crash_reports` | Android, iOS | yes | device; iOS: set?; Android: bundle_id? | Crash reports for this device, newest first: iOS entries are host file paths, Android entries are report text. Android: the crashes, ANRs and tombstones the device's DropBox kept, each headed `<time> <tag> <process> pid <pid>: <summary>`, after an `incomplete:` line when a tag's dump was cut; bundle_id keeps that app's |
| `failures_watch` | Android | yes | device, cursor?, wait_ms?, bundle_id? | Failures as a feed, a long poll like observe's `watch` that keeps no state on the host: without a cursor it answers {cursor, failures: []} (where the feed stands now; `crash_reports` has the past); with the cursor, the crashes, ANRs and native crashes the device's DropBox filed after it, oldest first, waiting up to wait_ms (at most 60000) for one, and the next cursor. Each failure is {at, kind(crash\|anr\|native_crash), tag, process, pid, package, summary, report}; bundle_id keeps one app's; missed_possible: true says the cursor is older than every entry DropBox still holds, so some may have rotated out unread; incomplete says a tag's dump was cut (as in crash_reports) and its newest failures may be missing: read `logs` for them. Android only, one path (adb, as crash_reports); iOS has no feed yet |
| `info` | Android, iOS | yes | device; iOS: set? | Paths and identity, with the device's links |
| `network_shape` | Android, iOS | no: shaping goes through the emulator console's network speed and delay, which a physical device doesn't have | device, preset?(offline\|3g\|edge\|lte\|lossy\|very-bad\|none), offline?, latency_ms?, down_kbps?, up_kbps?, loss_pct?; iOS: port_base?, port_count?, rules?([{pattern, offline?, latency_ms?, down_kbps?, up_kbps?, loss_pct?}]), proxy?(default true), inject?(false\|true\|"launchd"\|"boot"), set? | Shape the device's network without root. proxy: a shaping HTTP/SOCKS proxy set in the device's configd_sim. inject: an in-process socket shaper; "boot" reboots the device with it in launchd's environment so every process, WebKit included, is shaped live by the profile. Android: the emulator's NAT through its console (`network speed <up>:<down>` kbit/s, `network delay <ms>`, and simee's `network loss <pct>`; what isn't given keeps the device's value, and only what changes is sent) and offline as airplane mode (`cmd connectivity airplane-mode`), returning the commands sent; loss_pct means different things per platform: on iOS the percent of new connections that time out, on Android the percent of the guest's TCP, UDP and ICMP packets dropped in each direction. On Android it (so lossy and very-bad) is refused on the stock emulator, whose console has no loss command, and rules, port ranges, proxy and inject are refused on Android |
| `network_state` | Android, iOS | yes | device; iOS: set? | Current profile, proxy port, injection and inspection state (Android: the console's `network status`, as network_status, and airplane mode as offline; a latency range set from the console reads as its mean, as does a loss that differs each way; proxy_port is the inspection proxy's, null while not inspecting; injected false). trust_note: while inspecting after trust: "manual", the CA left in Download and how to install it (not trusted until the person does). stale: a simee process that exited left the device inspected (its CA trusted in the system or user store, or its proxy set): network_inspect {on: false} cleans it up; inspected_by: another live simee process's pid |
| `network_flows` | Android, iOS | yes | device, since?, seq?, frames_after?, bodies?, reveal?; iOS: set? | Connections through the device's proxy: host, bytes, duration, outcome (iOS: and the `process`/`pid` that opened it, when a listing came while its connection was open); with network_inspect on, one per request with status, url, headers, protocol and body sizes. Each carries `proxy_id`, the same for every flow of one proxy start and new on a restart (`seq` begins again then). Credential headers (Authorization, Cookie, Set-Cookie, API keys, tokens) read [redacted] and bodies are left out unless reveal: true (in MCP, not a read: confirmed, and refused to a read-only client). since: only flows after that seq. seq: that flow (its bodies with reveal). bodies: include them (needs reveal; Android: only while inspecting). A WebSocket's flow is listed at its upgrade, `ws_open` while the socket is open, and gains `ws_frames` as they end: read them again with seq and frames_after (the `ws_next` of the last read) for only the new ones |
| `network_mock` | Android, iOS | yes | device, rules([{id, match?{method?, host?, path?, query?, headers?}, respond?{status?, headers?, body?, body_file?}, delay_ms?, rewrite_request?{path?, set_headers?, remove_headers?}, rewrite_response?{status?, set_headers?, remove_headers?, body?, body_file?}}]), expect?([rule]) \| file; iOS: set? | Mock rules in the device's inspecting proxy (rules act on what network_inspect decrypts or watches; HTTP/1.1 and HTTP/2). The first rule whose match fits a request decides it: match by method, host and path (`*` matches any run), query and headers ([name, pattern] pairs that must be there). respond: answer instead of the origin (status, headers, a body (a string as it is, other JSON as JSON) or a body_file read each time); delay_ms: wait first (up to 120000; on HTTP/2 a forwarded request's delay holds the connection's later requests too); rewrite_request: change the path or headers before the origin gets it; rewrite_response: change the origin's status or headers, or replace its body. rules are written to simee's file for the device ([] clears them); expect (with rules) makes the set a compare-and-set: the rules the new list was built from, as network_mocks listed them. If the proxy follows other rules by now, nothing is written and the error says to list them again, so a client with a stale or partial view can't delete rules it never saw; file instead names an absolute path to a JSON array of rules simee re-reads whenever it changes (relative body_files are found beside it). Connections open when rules are set close, so the app's next requests meet them. Each flow a rule decided carries mocked: its id. network_inspect {on: false} and network_clear drop the rules. Mocked hosts must still be reachable: the proxy connects to the origin first. Returns rules (how many), file and inspecting |
| `network_mocks` | Android, iOS | yes | device; iOS: set? | The mock rules the device's proxy follows (network_mock), the file they come from, and error: why the file's latest edit couldn't be read (the rules before it stay) |
| `network_breakpoints` | Android, iOS | yes | device, rules([{id, match?{method?, host?, path?, query?, headers?}, on?(request\|response), timeout_ms?(30000)}]); iOS: set? | Breakpoints in the device's inspecting proxy (they act on what network_inspect decrypts or watches; HTTP/1.1 and HTTP/2): a request (or, with on: "response", the origin's response to it) a breakpoint's match fits is held until network_release lets it go, edited or as it was, or until timeout_ms (default 30000, at most 120000: a hold always ends) runs out and it goes on as it was. Matching is as network_mock's, the first breakpoint of each stage that fits. On HTTP/1.1 a held request or response holds its connection; on HTTP/2 a held response holds its stream only, while a held request holds the connection's later requests (stream ids only go up) but not the responses already coming. rules replace the old ones ([] clears them, and open connections stop holding at once); what was held goes on as it was, and connections open when non-empty rules are set close, so the app's next requests meet them. Each exchange a breakpoint held carries breakpoint in network_flows: how long, and whether it was edited, released as it was or timed out. network_inspect {on: false} and network_clear drop the rules. Returns rules (how many) and inspecting |
| `network_paused` | Android, iOS | yes | device; iOS: set? | What the device's breakpoints hold now (network_breakpoints), oldest first: id, breakpoint, stage, method, host, path, request_headers (credentials [redacted]), for a response status and response_headers, and held_ms, timeout_ms and remaining_ms; and the breakpoints themselves |
| `network_release` | Android, iOS | yes | device, id, edit?{respond?, rewrite_request?, rewrite_response?}; iOS: set? | Let go of a held request or response (id from network_paused), as it was or edited. A held request takes edit {respond: {status?, headers?, body?}} (the app gets this, the origin never hears of the request) or {rewrite_request: {path?, set_headers?, remove_headers?}} (the origin gets the changed request; its body can't be edited); a held response takes {rewrite_response: {status?, set_headers?, remove_headers?, body?}}. Bodies are given inline: a string as it is, any other JSON as JSON. A hold that timed out or was released already is refused, and one whose app went away (it reset the stream or closed the connection; a GOAWAY ends nothing) answers that the app is gone: such a hold leaves network_paused at once and goes nowhere. A release that came first wins: the exchange goes on and the app's reset follows it. In MCP this confirms like network_mock, since the app receives what the edit says. Returns released (the id), stage and edited |
| `network_har` | Android, iOS | yes | device, path, bodies?, reveal?; iOS: set? | Write the device's proxy log to path as a HAR 1.2 file (mode 0600) a browser's network panel imports: one entry per request network_inspect decoded, tunnels left out and counted. Bodies only with bodies: true and credential headers and secret query values as sent only with reveal: true (in MCP either is confirmed, and refused to a read-only client). Returns entries, bytes and what the log (500 flows, 64 MiB of bodies and headers) had already dropped (flows_dropped, bodies_dropped, headers_dropped), which the file's log.comment says too |
| `network_replay` | Android, iOS | yes | device, flow(seq), reveal?, body_limit?(bytes, default 1048576), timeout_s?(30); iOS: set? | Send a request network_flows captured again, from the host through the device's proxy so its shaping profile applies, over HTTP/1.1 (HTTPS needs the `inspect` build feature). Returns status, status_text, outcome and error, millis and ttfb_ms, response_headers (credentials [redacted] unless reveal: true) and, only with reveal: true, response_body cut at body_limit. Refuses a tunnel inspection didn't decode, or a request whose body or headers weren't kept whole. The replay is logged as a new flow. It goes out from the host's address, not the device's (in MCP: confirmed every time) |
| `network_inspect` | Android, iOS | yes | device, on, body_limit?(bytes, default 1048576); Android: trust?("manual"\|"image"); iOS: set? | Decrypt the device's HTTPS through its proxy with this host's simee CA (iOS: in its keychain; Android: in its system, APEX and user stores, which Chrome needs, on a google_apis image; an image without root, a Play Store image, is refused unless trust: "manual", which leaves the CA in Download for the person to install from Settings and says how in trust_note; trust: "manual" on an image with a root shell is refused: simee installs the CA itself, omit trust). On an AVD simee's emu runs, an image without root takes the CA through emu's system image instead (no su, at every boot until off, #713; trust: "image" asks for it on any image): the answer says reboot_required, and dm-verity is off while it is declared; off withdraws it, effective at the next boot. Pinned hosts pass through. Off closes decrypted connections and removes the simee CA files the device's record says inspection wrote (a CA cert_install or a person added stays) and its proxy setting, from any simee process (after one that crashed too); after trust: "manual" it removes only the file left in Download, answers ca_removed: false and notes that a CA installed from Settings stays trusted until the person removes it. Needs the `inspect` build feature to turn on, not to turn off |
| `network_clear` | Android, iOS | yes | device; iOS: set? | Remove shaping and inspection: clear the device proxy, stop the proxy, remove injection and the simee CA, also what a simee process that exited left (Android: `network speed full`, `network delay none`, `network loss none` under simee's emu, and airplane mode off) |
| `port_reverse` | Android | yes | device, action?(add\|list\|remove), device_port?, host_port? | Map a port on the device to a port on the host (`adb reverse tcp:<device_port> tcp:<host_port>`), so an app reaches a dev server on the host at localhost:<device_port>. add (host_port defaults to device_port; one mapping per device port, a new one replaces it) records the mapping for the device, so a boot through simee makes it again (adbd forgets it when the device stops) and deleting the device clears it; on a stopped device it is made at the next boot. remove takes device_port. Every action returns running and reverses: device_port, host_port, recorded (false: made by another tool's `adb reverse`) and active (whether the device holds it now; null while stopped). Not on iOS: a simulator shares the Mac's network, so a server on the Mac is already at localhost in it |
| `fault` | Android | yes | device, kind(doze\|standby_bucket\|inactive\|battery_saver\|data_saver\|thermal\|always_finish_activities\|trim_memory\|kill\|storage_fill\|package_disable\|package_hide\|selinux_permissive\|readonly_data\|memory_pressure\|hibernate\|kill_profile\|reset), on?, bundle_id?, pid?, bucket?(active\|working_set\|frequent\|rare\|restricted), status?(none\|light\|moderate\|severe\|critical\|emergency\|shutdown), trim_level?(hidden\|running_moderate\|background\|running_low\|moderate\|running_critical\|complete), free_mib?, mb?, profile?(samsung-sleeping\|samsung-auto-disable\|recents-swipe-kill\|doze-restricted) | Put the device in a fault condition (on, the default), or take it out with on: false, over adb's shell: doze (`dumpsys deviceidle force-idle deep`, off `unforce`), standby_bucket (an app's `am set-standby-bucket` to bucket, read back: `bucket` is the one in effect, `requested` the one asked for, and a `note` says when Android kept another, as API 35 does for system apps and restricted; off puts back the one it had, and leaves an app simee never set alone), inactive (`am set-inactive`), battery_saver (`settings put global low_power`), data_saver (`cmd netpolicy set restrict-background`), thermal (`cmd thermalservice override-status` to status, API 29+; off `reset`), always_finish_activities (`settings put global always_finish_activities`) and storage_fill (a ballast file at /data/local/tmp/simee-ballast sized from `df` to leave free_mib free on /data, replacing an earlier one only once the new size is valid; off removes it). Doze and battery saver first unplug the battery (`dumpsys battery unplug`), and `dumpsys battery reset` runs once neither is on, or when turning one on fails; both overwrite a level, charging or AC state set earlier with `battery`, and `reset` restores the real battery the same way. trim_memory (`am send-trim-memory` to bundle_id or pid at trim_level; a foreground app takes only running_moderate, running_low and running_critical, and the error names that cause) and kill (`am kill`: a background app's processes; an app still running afterwards is an error saying it is in the foreground) act once. package_disable (`pm disable-user --user 0`, off `pm enable`), package_hide (`pm hide`, off `pm unhide`) and hibernate (`cmd app_hibernation set-state`, API 31+; off clears it) take bundle_id and read the state back, so a command that exits 0 and changed nothing is an error. selinux_permissive (`setenforce 0`, off `1`) and readonly_data (`mount -o remount,ro /data`, off `rw`) need root: a google_apis or userdebug image with adbd running as root (otherwise the error says so), and one already permissive or read-only is left alone and not put back. memory_pressure holds `mb` MiB (1 to 8192) of incompressible memory in a shell process kept for an hour at most, so the low-memory killer picks off cached apps; it returns when the memory is held, and off or a new `mb` replaces it (native: the on-device lmk-pressure helper, not built yet). kill_profile applies a named bundle of the kinds above to bundle_id (`profile`: samsung-sleeping is the restricted standby bucket, samsung-auto-disable hibernation, recents-swipe-kill `am kill`, doze-restricted Doze plus the restricted bucket; each recipe's gaps are in docs/android.md, Fault injection), each step recorded like its own kind, and off undoes what can be undone. reset turns every condition off and puts back each app simee changed (kept in the AVD's simee/fault.json). Returns the commands run and the state after (as fault_state); output that says a command failed is an error |
| `app_ops` | Android | yes | device, bundle_id, op?, mode?(allow\|ignore\|deny\|default\|foreground), backend?(auto\|native\|stock) | Android app ops (`appops`): with no op, every op the app has set: {bundle_id, ops: [{op, mode, scope(uid\|package\|null), detail}]}; scope is null where the listing can't tell (`appops get` prints `Uid mode: ` before the first uid op only; read the op for its scope); with op (SCHEDULE_EXACT_ALARM, SYSTEM_ALERT_WINDOW, MANAGE_EXTERNAL_STORAGE, WRITE_SETTINGS, POST_NOTIFICATION (API 33+), or any op name `appops` knows, with or without the android: prefix), its effective mode ({bundle_id, op, mode, scope}: a uid mode other than default wins over the package's; an op the app never set is default); with mode too, sets the package's mode and reads it back ({bundle_id, op, mode, scope, previous_mode, changed}; a mode that doesn't read back, or an op the device doesn't know, is an error because `appops` exits 0 either way; when the uid-level mode overrides the package's the error says so: on API 33+ POST_NOTIFICATION's is kept by the runtime permission, so use notification_policy {enabled}). backend: stock is adb `appops`; native (API 30+) is simee's guest agent running the appops service's own shell command through its binder, with no adb shell, read the same way; auto prefers native and runs stock when the agent can't run or the service refused it before anything changed. Not on iOS |
| `notification_policy` | Android | yes | device, bundle_id?, enabled?, dnd_access?, listener?, listener_access?, backend?(auto\|native\|stock) | Android's notification policy. Reads {listeners: [component], dnd_access: [package] (user 0's do-not-disturb grants, from `dumpsys notification`'s condition providers, else the secure setting), changes: [], and, with bundle_id, notifications_enabled (the POST_NOTIFICATIONS permission, the POST_NOTIFICATION op's effective mode, API 33+, and the app's importance in `dumpsys notification`, where NONE is blocked; null with notifications_error when they can't be read, as before API 33), importance (the app's, as `dumpsys notification` prints it, or null), channels: [{id, name, importance}] from `dumpsys notification` (null with channels_error when it fails)}. Sets and reads back: listener (a package/class component) with listener_access true or false (`cmd notification allow_listener\|disallow_listener`); dnd_access true or false for bundle_id (`allow_dnd\|disallow_dnd`); enabled true or false for bundle_id (`pm grant\|revoke` android.permission.POST_NOTIFICATIONS from API 33, which the permission controller mirrors into the op; below it the POST_NOTIFICATION op: `enabled: true` sets `default`, `false` sets `deny`). A setting that doesn't read back is an error. Changing a channel's importance isn't possible from the shell. backend: stock is adb; native (API 30+) is simee's guest agent running the notification and package services' own shell commands and dumps through their binders and reading the settings provider, with no adb shell, read the same way; auto prefers native and runs stock when the agent can't run or a service refused it before anything changed. Not on iOS |
| `notifications` | Android | yes | device, bundle_id?, backend?(auto\|native\|stock) | Android's active notifications (#2471), as `dumpsys notification --noredact` lists them: {count, notifications: [{key, bundle_id, id, tag, channel, importance, title, text, sub_text, ongoing, actions: [label]}]}, one app's with bundle_id. backend: stock is adb; native (API 30+) is simee's guest agent dumping the notification service through its binder, with no adb shell, read the same way; auto prefers native and runs stock when the agent can't run. Posting is `notification_post`; tapping, dismissing and clearing a notification, and iOS's Notification Center, are not here yet (#2471). Not on iOS |
| `notification_post` | Android | yes | device, text, title?, tag?, backend?(auto\|native\|stock) | Posts a local notification on Android (#2471): `cmd notification post`, as the shell package (`com.android.shell`), then reads it back from `dumpsys notification` by its tag (default `simee`; a post with the same tag replaces the last) and returns {tag, notification} as `notifications` lists it; one that isn't listed afterward is an error, because `cmd` exits 0 either way. Posting needs the notification service's shell command: on a device where it isn't there the error says what the device printed. backend: stock is adb; native (API 30+) is simee's guest agent running the same command through the service's binder. Not on iOS |
| `app_compat` | Android | yes | device, action(list\|enable\|disable\|reset), bundle_id?, change?, backend?(auto\|native\|stock) | Android compatibility changes (API 30+). list reads `dumpsys platform_compat`: each change's id, name, the target SDK it turns on at, and, with bundle_id, the override set for that app (override: true, false or null); change filters it. enable, disable and reset set one app's override (bundle_id and change, a change id or name, are required; reset without change clears the app's every override). change `target_sdk:N` is every change that bumping the app from its own targetSdk (`dumpsys package`) T to N turns on, those with T < since <= N, not the logging-only or default-off ones, so an app can be run as if built for N without rebuilding it; N <= T is refused. In `list` without a bundle_id there is no T: it is the changes that turn on at N itself (the step from N - 1). Setting an override stops the app's process (app_killed: only when one changed; a reset with nothing to clear says already). Native: `cmd activity compat` over simee's own adb client; stock: `am compat` through adb. A release build's app can be overridden only for a debuggable one: the device's refusal is the error. Overrides persist until reset; reverting them on release as mutation-journal entries waits on the journal (#2462). iOS has no per-app equivalent |
| `fault_state` | Android | yes | device | Which faults are active (active, by kind) and what the device reports for each, null where it can't say: doze (deep idle forced) and idle_state, battery_saver, data_saver, thermal_override and thermal_status, always_finish_activities, storage (/data's total_bytes and free_bytes), ballast_bytes (null without a ballast) and packages: each app simee set a bucket on or made inactive, its bucket now, bucket_before, inactive, disabled, hidden and hibernated; plus selinux (enforcing, permissive or disabled), data_readonly and memory_pressure_mb (null without a holder) |
| `inspect_ca` | Android, iOS | yes |  | This host's simee inspection CA and the devices given it, naming no device and making nothing: ca (null until network_inspect first turns on; else label, subject, issuer, sha256, not_before, not_after, expires, expired and certificate, its PEM file; never the key), directory (simee's inspect state) and devices, one per inspection record: platform, device, inspecting (the simee process that turned it on still runs; false: a leftover that network_inspect {on: false} or network_clear undoes), pid, since_ms, proxy_port (the host port of the device's proxy, on 127.0.0.1), ca_sha256 (each simee CA the device was given) and current (one of them is this CA) |
| `certs` | Android, iOS | yes | device; iOS: backend?(auto\|native\|stock), set? | The device's trusted certificate authorities: system (the image's or runtime's own) and user (added: cert_install, Settings, HTTPS inspection), each with label, subject, issuer, SHA-256, expiry, whether it is a CA, removable, added (put on the device, not shipped with it; the same on both platforms), file and disabled (Android's store file and whether the system CA is switched off; null on iOS), declared (Android: declared for the AVD's image, #713; null on iOS) and simee (a simee inspection CA), user first; and inspection_ca: whether this host's simee CA is in the device's stores (present) and, on Android, trusted (iOS: null, its per-root trust settings aren't read). Android: the store apps read (Android 14+: Conscrypt's APEX store, or `/system/etc/security/cacerts` when `dalvik.vm.extra-opts` sets `-Dsystem.certs.enabled=true`, as a CA declared through the image does) and the user store, which needs root (a google_apis image); iOS: the roots added to the device's trust store, and its runtime's system roots; native reads the store in process, stock runs the `sqlite3` CLI (backend_used says which) |
| `cert_install` | Android, iOS | yes | device, pem, scope?(system\|user); iOS: set? | Trust a CA certificate (PEM, or base64 DER) on the device; one it already trusts changes nothing (already: true). Android, needs a google_apis image (root): scope system (the default) is trusted by every app until reboot, through a tmpfs over the system store (and on Android 14+ over Conscrypt's APEX store); user goes in the user store, trusted only by apps whose network security config opts in. iOS: a root in the device's trust store (simctl keychain add-root-cert), needs it booted; scope user only |
| `cert_remove` | Android, iOS | yes | device, fingerprint; iOS: backend?(auto\|native\|stock), set? | Stop trusting a CA added to the device, by its SHA-256 or the start of it, at least 16 hex digits as `certs` prints them (colons and case don't matter; a start that fits several CAs is refused with them named): Android's user store and simee's system-store tmpfs (with the last CA in it, simee's tmpfs and APEX binds are unmounted, an older simee's this boot included; another tool's mount stays and the answer's `note` says so; a CA under a mount simee can't prove is its own is an error that says to reboot), iOS's trust store (trustd restarts; native edits it in process, stock runs `sqlite3`). A CA the image or runtime ships is refused |
| `audio_state` | Android, iOS | yes | device; iOS: set? | Device audio settings. iOS: the routed host UIDs and volume, and every host audio device. Android: from `dumpsys audio`, the media stream's volume (as audio_volume's level) and mute, every stream's index, range, mute and output devices, the ringer mode and the audio focus stack with its owner; no host devices (emu plays on the host's default output) |
| `audio_volume` | Android, iOS | yes | device, level(0-100); iOS: set? | Device output volume. iOS: 100 = unity, for audio clients started afterwards. Android: the media stream's volume index, the level scaled to its range, live (`cmd media_session volume`, or `media volume` on older images; as root on API 34, whose shell is refused) |
| `audio_route` | iOS |  | device, scope(input\|output), uid \| "default", set? | Pin the device's input or output to a host device (any device, including loopback); applies to clients started afterwards. Android: not available: emu's sound card uses the host's default output and input, with no per-device route, and the guest has one output, the card |
| `audio_capture_start` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, path?(.wav); iOS: mute?, set? | Capture this device's audio output; returns capture_id. iOS: a process tap (no driver); mute silences it on the host meanwhile. Android: emu's sound card's playback tap, the PCM the guest plays as it wrote it (a WAV at path, or a file of simee's that the stop measures and removes); one capture per device; simee's emu only |
| `audio_capture_stop` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | capture_id | Stop a capture: frames, sample_rate, duration_ms, rms, peak, dbfs, path. Android adds channels, dropped_frames, format and peak_hz (the strongest tone's frequency, null for silence) |
| `audio_mute` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, on; iOS: set? | Silence (or restore) this device's audio; returns whether it is muted. iOS: on the host, a per-device null sink. Android: mutes the guest's media stream: `cmd audio adj-mute` on API 35 and later; earlier images set its volume to 0 and the unmute restores the volume it had |
| `mic_source` | iOS |  | device, source(off\|silence\|tone\|file), bundle_id?, hz?, gain?, path?, set? | What an app's microphone hears, without a driver or root (#2948): a tone (hz, default 440; gain 0-1 of full scale, default 0.5), a WAV file on the host (path, absolute; looped; gain default 1), silence, or off (the host's input again). For bundle_id's app, else every app on the device without its own. simee's in-app shim, which `launch` inserts into an app that has a source, hands the app's Core Audio input (AVAudioEngine, voice processing IO, AudioQueue) the source's samples; an app launched with it follows later changes within about 250 ms, one launched without needs a relaunch. Not covered: apps simee doesn't launch, and system processes (Siri, dictation) |
| `audio_transcribe` | Android, iOS | yes | path(.wav), language?, model? | Speech in a WAV file as text, offline (#2952): needs no device, so it takes a capture from audio_capture_stop {path} on either platform or any WAV on the host, as an absolute path to a regular file (16- or 32-bit PCM or float, any rate and channels, at most 600 s). The audio is averaged to mono and brought to 16 kHz, then transcribed by Whisper on candle (CPU); the model's files are fetched on first use, checked against pinned SHA-256s and cached under simee's state directory. model: tiny.en (the default, English only); language: an ISO 639-1 code (`en`), checked against the model. Returns text, segments [{start_ms, end_ms, text}], model, language, path, duration_ms, sample_rate and elapsed_ms. Needs a simee built with `--features transcribe`: without it the call says so |
| `audio_wait` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, until(sound\|silence\|tone), tone_hz?, threshold_dbfs?, min_ms?, timeout_ms?; iOS: set? | Wait for the device's audio output to start (sound) or stop (silence) making sound, or to play a tone at tone_hz (#2951), on the tap audio_capture_start uses (iOS: a process tap; Android: emu's tee, simee's emu only). 20 ms windows are measured by RMS (a tone: its frequency's share by Goertzel, at least 40% of the window); a window at or above threshold_dbfs (default -50) is sound, and it takes one 6 dB lower to be quiet again. min_ms is how long the state must hold (default 500 for silence, 0 for sound and a tone); time with no audio from the tap is silence once it has delivered (or after 1 s of nothing), but never while an iOS tap rebuilds, and a tone_hz under 50 or at or above half the stream rate is refused; the answer can come a few seconds after timeout_ms while the tap stops. Answers at once when met, else at timeout_ms (default 10000, at most 600000): matched, waited_ms, at_ms and duration_ms (when the state that met it began, from the call's start, and how long it had held; null when not met), rms_dbfs (the last window), loudest_dbfs, peak, peak_dbfs and peak_hz (the strongest frequency in what was loud; null when nothing was) |
| `camera_sources` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | kind?(host\|virtual\|synthetic) | The sources a device camera can link to, each with the `source` id camera_link takes: the host's cameras (built-in, external, Continuity Camera, and virtual cameras such as OBS Virtual Camera, flagged `virtual`) and the synthetic kinds (pattern:testcard, qr:, text:, image:, video: on macOS and Linux, solid:); and the host's camera permission (macOS: the TCC status of the app that started the server, with the fix when it blocks capture), read without ever prompting |
| `camera_link` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, facing(back\|front\|both), source; iOS: set? | Feed a device camera from a source: a source id (webcam:<id>, pattern:testcard, qr:<text>, text:<text>, image:<absolute path>, video:<absolute path> (macOS and Linux, looped), solid:<color>; emulated is the test card, none turns the camera off) or a host camera's name, index or part of its name (obs finds OBS Virtual Camera; an ambiguous one fails listing the matches), saved by its stable id; a `device:<name>` source is saved with its kind and identity when linked, `device:ios:<udid>` for a simulator or `device:android:<avd>` for an AVD, never the name or `booted`, and opens only that kind, so a device that later answers to the name (or an AVD created under a deleted simulator's UDID) can't take the link over; write `device:android:<name>` or `device:ios:<name>` yourself to pick one, which a name an AVD and a simulator both answer to requires (a name no device has yet is saved as written, and links saved without a kind open an AVD of that name first, else a simulator, except a bare string shaped like a simulator's UDID, which is always the simulator: #1268 saved those). Saved with the device: it comes back on every boot and survives a server restart. Android: a running device is relinked live through emu's console (`camera link`), a shut-down one gets it at boot (-camera-back, -camera-front); a camera that was off at boot appears only after a reboot (the guest lists its cameras once). iOS: injects the camera shim device-wide and serves the source from the running server (needs `simee serve`; back and front are linked independently, each on its own feed; apps already running need a relaunch) |
| `camera_unlink` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, facing?(back\|front\|both); iOS: set? | Remove a device camera's link (default both): it goes back to the AVD's own camera (config.ini hw.camera.*), live on a running device and at every boot |
| `environment` | Android, iOS | yes | device?, name?(daylight\|sunlight\|forest\|highway\|night_city\|jogging\|off), time_of_day?(0-24), weather?(clear\|overcast\|rain), intensity?(0-4), coating?(glossy\|anti_reflective\|matte), brightness?(0-1), heading?(-180-180), cloud_cover?(0-1), tilt?(-90-90), roll?(-180-180), polarized?, cadence?(120-220), hold?(hand\|wrist), paused?, motion_time?(0-3600), render_quality?(low\|medium\|high\|auto) | The environment the desktop's 3D view lights the device with, saved per device (#1378): glare, reflections and motion over the screen's glass, as it looks outdoors in the sun. With no parameters, reads it. `name` sets a place (`off` clears it) and starts from its own time and weather; the rest override the saved one: `time_of_day` (hours) sets the sun's place and light, `weather` the sky and rain on the glass, `intensity` scales every light, `coating` the cover glass (glossy, anti_reflective or matte), `brightness` the screen's own light against it (0-1), `heading` which way the user faces (degrees: the sun moves round the sky), `render_quality` pins the cost (`auto` follows the frame time). `sunlight` (#1379) is direct sun on the glass: `cloud_cover` (0 clear to 1 overcast) thins the sun, `tilt` leans the device back (degrees; the glint lands when tilt is about half the sun's elevation), `roll` turns it about its axis and `polarized` puts polarized sunglasses between the user and the glass. `forest` (#1381) is a hike under a leaf canopy: green light, the sun only through gaps in the leaves as sunflecks drifting over the screen, and a walking hand's sway. `night_city` (#1380) is a street at night: streetlights, lit windows, neon signs and passing cars mirrored in the glass as out-of-focus discs (the eye focused on the screen blurs every distant light to one size), the screen dimmed for the dark unless `brightness` says otherwise, and `surround_ratio`: the screen's white to the street's luminance (IES RP-1 sets 3:1 near, 10:1 remote). `highway` (#1382) rides in a car, for a head unit or a phone in a mount: the road's curves sweep the sun across the glass and its vibration jitters the light, `time_of_day` after dusk dims the screen to night brightness and lights the cabin, and `weather: rain` puts rain and wipers on the windshield, not on the device's glass. `jogging` (#1383) is a run on a wooded trail: `cadence` (steps a minute, 170 unset) sets the bob and sway, `hold` carries a phone in the `hand` or a watch on the `wrist` (raised and turned toward the eye for a glance every 8 s; unset, the desktop follows the device: a watch on the wrist), and the trees' shade passes over the glass. `motion_time` (seconds) freezes any motion at that moment, `paused` true freezes it (at 0 s unless `motion_time` says) and false runs it again. Returns the environment, its settings, what its light comes to (`summary`, `sun_lux`, `screen_nits`, `contrast_ratio`: the screen's white to black under the glare; under a canopy `shade_contrast_ratio` and `sunfleck_contrast_ratio`), a runner's `gait` and `paused_at`, and the environments there are. It changes how the device is drawn, never its frames: `screenshot`, streams and recordings stay the device's own, and taps and overlays work through the glass |
| `device_finish` | Android, iOS | yes | device?, finish?, body?, bodies?, platform?(ios\|android), form_factor?; iOS: set? | The case color the desktop's 3D view draws the device in, saved per device (#1471). With no parameters, reads it: `finish` is `default` (the body's own), a color's name from the body's list (`deep-blue`, `peony`: an iPhone's, a Pixel's, a watch case's or an iPad's real colors) or a custom `#rrggbb`. `finish` sets it (`default` clears it). The device's own 3D body decides which colors it may be set to (a color it isn't sold in is refused, listing the ones it is) and its `swatches` (id, label, frame and back colors) come back. That body is the one the desktop draws (#1515): an Android device's hardware row unless it runs, then the body its AVD's own screen and hinge make. A color is refused, and nothing saved, when it can't be checked: the device (a running AVD's config) can't be read or has no 3D body; `default` always clears. `body` (a device type such as `iPhone-17-Pro` or `pixel_9`) lists that body's swatches instead, with no `device` needed (then the result is the body's `body`, `name` and `swatches`); a finish set with it is still checked against the device's own body, and refused when `body` names another. An unknown `body` is refused naming the nearest ids. `bodies: true` lists every id `body` accepts (`id`, `name`, `platform`, `form_factor`; `platform` and `form_factor` narrow it), no device needed; with a `device`, `platform` picks the platform it is looked up on, as on every device method. A deleted device's saved look (finish and environment) is removed with it. It changes how the device is drawn, never its frames: `screenshot`, streams and recordings stay the device's own |
| `camera_links` | Android, iOS | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device?; iOS: set? | Each linked device camera (one device, or every device): facing, source (and a host camera's name), live (what the running emulator shows) and state: linked, saved (applies at the next boot), relinked (changed from the console; the next boot restores the saved link), unsaved (linked from the console only), off, source missing (the host no longer lists the camera: the device shows the test card until it is back) or permission missing, with the fix |
| `network_env` | iOS |  | device, set? | Environment that makes one app launch shaped; for simctl, prefix each key with SIMCTL_CHILD_ (not on Android: an app starts from an intent with zygote's environment, and the emulator's NAT shapes the whole device, not one app) |
| `console` | Android | no: it drives the emulator console, which a physical device doesn't have | device, command \| commands | Emulator console commands (`adb emu`'s protocol: sensor, geo, sms, gsm, finger, power, ...); reply lines |
| `battery` | Android | no: it drives the emulator console, which a physical device doesn't have | device, level?(0-100), charging?, ac?, status?(unknown\|charging\|discharging\|not-charging\|full), health?(unknown\|good\|overheat\|dead\|overvoltage\|failure\|cold), present? | The emulator's battery (the console's `power`): set the level in percent, plug in or unplug the charger (charging: AC on and charging, or AC off and discharging), or set ac, status, health and present one by one; with nothing to set, reads it. Returns level, ac, status, health and present as the emulator reports them (`power display`), which the guest's `dumpsys battery` shows |
| `cellular` | Android | no: it drives the emulator console, which a physical device doesn't have | device, rssi?(0-31), voice?(home\|roaming\|searching\|denied\|unregistered), data?(home\|roaming\|searching\|denied\|unregistered) | The emulator's cellular radio (the console's `gsm`): the signal strength (rssi, TS 27.007's 0 for -113 dBm or less to 31 for -51 dBm or more, shown as bars) and the voice and data registrations (data unregistered, searching or denied drops guest IP traffic at the emulator's NAT: Wi-Fi is off by default, so that is all of it, DNS included, and only adb keeps working; with EMU_VIRTIO_WIFI=1 Wi-Fi traffic is unaffected; stock only reports the change and passes traffic (checked in an API 36 guest, #160); on API 31+ the radio HAL reports data registration from voice's, so `dumpsys telephony.registry` shows only voice changes; network_shape offline, airplane mode, takes the whole device offline). Returns voice and data as `gsm status` reports them (null for a state it calls unknown) |
| `phone_call` | Android | no: it drives the emulator console, which a physical device doesn't have | device, action?(incoming\|accept\|busy\|hold\|cancel\|list), number? | A call's far end (the console's `gsm`): incoming rings the device from number; accept answers the device's outgoing call to number (or takes it off hold), busy refuses one, hold holds the call and cancel hangs up. Returns the calls (`gsm list`): direction (inbound\|outbound), number and state (incoming, waiting, active, held, ringing, or unknown while dialing); list (the default) only lists |
| `audio_event` | Android | no: it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have | device, kind(interruption_begin\|interruption_end\|headset_connect\|headset_disconnect\|bluetooth_connect\|bluetooth_disconnect\|focus_loss\|focus_loss_transient\|focus_gain) | Audio interruptions and focus changes an app reacts to (#2953). Android, from API 30: simee's guest agent asks AudioService for audio focus as shell and holds it, so the app that holds focus gets onAudioFocusChange as it would from another app: focus_loss takes AUDIOFOCUS_GAIN for media (the app gets AUDIOFOCUS_LOSS and leaves the focus stack, so a later focus_gain sends it nothing), focus_loss_transient AUDIOFOCUS_GAIN_TRANSIENT for media (AUDIOFOCUS_LOSS_TRANSIENT), interruption_begin AUDIOFOCUS_GAIN_TRANSIENT for voice communication, as a call takes it (AUDIOFOCUS_LOSS_TRANSIENT); focus_gain and interruption_end give simee's focus back (the app that lost it transiently gets AUDIOFOCUS_GAIN). Only focus changes: no route, device or call state changes, and the focus lasts while the agent runs (a reboot or a new simee build gives it back). headset_connect and headset_disconnect are refused: the images' audio policy declares no wired headset output, so no AudioDeviceCallback route change can be made without changing it. bluetooth_connect and bluetooth_disconnect are refused until emu's Bluetooth controller (#2960). Returns {kind, platform, sent (what the app was sent), request ({action, gain?, usage?}: what simee asked AudioService), held (simee holds focus now), backend: guest_agent, limits}. Not on iOS yet: AVAudioSession's notifications are posted inside the app's process, so they come with the in-process audio shim (#2948) |
| `sms` | Android | no: it drives the emulator console, which a physical device doesn't have | device, from, text | Deliver an SMS to the device (the console's `sms send`), which the guest's SMS provider stores and the default SMS app shows: from is a phone number (digits, * and #, an optional leading +; at most 20) or a sender name of at most 11 letters and digits; text is one line (its runs of spaces arrive as one), sent in several parts when long. An AVD started from a golden has Google Messages off (it lengthens the post-boot tail) and a marker saying simee turned it off: the first sms to it turns Messages back on, makes it the SMS app when no app holds that role (an app under test that holds it keeps it; API 28 and older have no `cmd role`), removes the marker, then waits (up to 15 s) for Messages to start cold, so that call is slower; later ones aren't (each checks, one adb call of at most 10 s). A device without the marker is left as it is, Messages off or not. The raw console's sms send doesn't turn it on. Returns {messages_started} (true when this call turned Messages on), messages_note (why Messages wasn't made the SMS app) and messages_unchecked (why) when adb couldn't check; the SMS is sent either way |
| `memory` | Android | no: it drives the emulator console, which a physical device doesn't have | device, target_mib? | The device's memory as the emulator sees it (emu's console `memory`; not on the stock emulator): host_rss_bytes (the emulator process's resident memory on the host), guest_ram_resident_bytes (how much of the guest's RAM that is, measured over emu's own mapping; macOS counts those pages twice in host_rss_bytes and the footprint) and, when it runs with -balloon, the virtio-balloon: balloon (none, waiting for the guest's driver, no_driver, or active; a booted guest without the driver gets virtio_balloon loaded over adb as root, since stock images never load it, and no_driver means it can't be: no su, or no module), reporting (free page reporting on: pages the guest leaves free go back to the host), balloon_bytes and target_bytes (what it holds and was asked to), reported_bytes and released_bytes (what the guest reported free and the host got back since boot), and guest {total_bytes, free_bytes, available_bytes, caches_bytes} from the guest's own statistics, asked for fresh (null until its driver sends them). target_mib asks the balloon to hold that many MiB of the guest's memory (0 lets it all go; refused past the guest's RAM less 256 MiB or a tenth, whichever is more, from boot on; needs -balloon, which software mode lacks), then reports; the guest gives memory back under pressure on its own |
| `sensor` | Android | no: it drives the emulator console, which a physical device doesn't have | device, name?(acceleration, gyroscope, magnetic, orientation, temperature, proximity, light, pressure, humidity, ...), values? | The emulator's sensors (the console's `sensor`): set one to values (acceleration, gyroscope, magnetic and orientation take 3, rgbc-light 4, the rest 1) or, with no values, read it; returns name and values as the emulator reads them back. With no name, lists the sensors the device has ({sensors}) |
| `shake` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device; Android: duration_ms?(1000), intensity?(30); iOS: backend?(auto\|native\|stock), set? | Shake the device. Android: the accelerometer swings intensity m/s² each way along the device's x axis every 50 ms for duration_ms (at most 60000), over one console session, then goes back to what it read before, even when a swing fails. iOS: UIKit's shake motion event (`motionEnded` with `.motionShake`, SwiftUI's shake handlers), one event with no duration_ms or intensity (refused): native posts the `com.apple.UIKit.SimulatorShake` Darwin notification through CoreSimulator, stock runs `simctl spawn <udid> notifyutil -p` of it; returns {backend_used} |
| `siri` | iOS |  | device, phrase, backend?(auto\|native\|stock), set? | iOS only: open Siri with a typed request, as if phrase (at most 1000 bytes) had been spoken; Siri answers it on screen (read it with observe or a screenshot). Native sends AssistantServices' typed request to assistantd from an in-device tool, what XCTest's XCUISiriService does; it returns once assistantd has the request, not when an answer or intent finished. Siri must be on in the device's settings (it is on a new simulator). When SpringBoard dismisses the request at once (iOS 26.5: "Siri Not Available", no network path and no on-device understanding) it answers Unavailable with the reason. Stock: unsupported, since `simctl` has no Siri button or assistant command. Returns {backend_used} |
| `prototype_launch` | iOS |  | device, bundle_id, args?, env?, backend?(auto\|native\|stock), set? | iOS simulator only: launch an app (terminating it first) with AutoMobile's prototype agent inserted, the dylib `scripts/ondevice-build.sh ios:prototype-agent` builds (SIMEE_PROTOTYPE_AGENT in the server's environment, else the newer of a copy beside simee and the checkout's ondevice/out), with its own loopback port and token, and check the agent's handshake. Apple's system apps are refused. Returns {pid, prototype: {port, token, agent_version, protocol_version, capabilities, app_instance_id?}, backend_used}: a client connects to 127.0.0.1:port and sends {type: "hello", token} first. simee's in-app shim is inserted before it when it applies (a mic source), as `launch` does; like `launch {ui_trace}`, the app's own library list replaces a boot-injected shaper's for the app. Up to about 25 s (20 s for the agent to listen, 5 s for its hello). Stock: unsupported, since no stock tool inserts or talks to the agent |
| `ctrlproxy` | Android, iOS | yes | device, port?, backend?(auto\|native\|stock); iOS: action?(install\|start\|status\|stop), xctestrun?, timeout_ms?, bundle_id?, set?; Android: action?(install\|enable\|status\|remove), apk?, version? | CtrlProxy on a device. Android: the APK (`scripts/ondevice-build.sh android`) and its accessibility service, over adb. install is `adb install -r` of apk; enable adds the service to enabled_accessibility_services after the services already there (twice changes nothing) and turns accessibility on; status reads whether it is installed (version_name, version_mismatch against version), enabled, bound by the system and answering `connected` on its WebSocket port (forwarded to a free host port, or port); remove takes the service out, leaving the other services as they were, and uninstalls. Native runs adb over simee's own client (a device simee's emu runs); stock through the `adb` binary, which the status probe's port forward needs on both. Returns {state, installed, version_name, version_code, version_mismatch, enabled, bound, answering, services, probe_port, supported_commands, probe_error, changed, services_before, disabled, uninstalled, apk, backend_used} as the action has them. iOS: CtrlProxy's XCTest runner (ondevice/ios/control-proxy) on a simulator. xctestrun is the runner's .xctestrun from `scripts/ondevice-build.sh ios` (its `ctrlproxy-iphone-xctestrun` line), needed by install and start. install puts the runner and its host app on the device; start installs what is missing, runs the runner's service test with `xcodebuild test-without-building` (in the default device set only) and waits up to timeout_ms (180000; at most 600000) for its /health on the host's 127.0.0.1:port to name this device: port is the one given, else the first free one from 8765 (a simulator shares the host's network, so each device's runner needs its own); bundle_id is the app it drives by default. A runner simee started that still serves is kept (adopted: true). status (the default) reads whether the runner is installed and serving (starting while a start waits for it); stop ends xcodebuild's process group and the runner, a start still waiting included. Two devices' starts never share a port. Native installs, lists and terminates through CoreSimulator; stock through `simctl install`, `get_app_container` and `terminate`. Returns {installed, running, starting, port, ws_url, pid, device_id, runner_bundle_id, host_bundle_id, adopted, waited_ms, log, stopped, was_starting, backend_used} as the action has them; xcodebuild's output is in log |
| `motion_trace` | Android | no: it drives the emulator console, which a physical device doesn't have | device, action(record\|replay), sensors?, duration_ms?, interval_ms?, trace? \| csv?, hold_last? | Record or replay the emulator's motion sensors over time (#191, the console's `sensor get` and `sensor set`). record: reads sensors (by default the acceleration, gyroscope and magnetic ones the device lists) every interval_ms (10-1000, 20 by default) for duration_ms (at most 60000, 5000 by default) and returns {sensors, interval_ms, duration_ms, samples: [{t_ms, sensor, values}]}, a row when a sensor's values change. replay: sets a trace's samples (record's result, its samples, or a path to that JSON) or csv's rows (`t_ms,sensor,v1[,v2,v3]`, the text or a path) at their times over one console session (at most 60 s), then puts each sensor back to what it read before unless hold_last; returns {samples, sensors, duration_ms, restored} |
| `rotate` | Android, iOS | yes | device, orientation?(portrait\|landscape-right\|portrait-upside-down\|landscape-left; iOS); Android: lock?, user_rotation?(0-3); iOS: via?(auto\|relay\|sweep), set? | Rotate 90° clockwise, or to an orientation (iOS). Android: lock or user_rotation (clockwise) set the auto-rotate lock instead |
| `fold` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, folded(true\|false) \| angle(0-180; 0-360 dual-screen) \| posture(closed\|half-opened\|opened\|flipped\|tent\|laptop); iOS: continuous?, motion?(sweep\|hand), duration?(0-10), profile?(continuous\|fade\|default), band?(fast\|medium\|slow\|any), orientation?(portrait\|landscape-right\|portrait-upside-down\|landscape-left), set? | Set a foldable's hinge. Android: as the console's fold, unfold and posture do (the hinge sensor, the posture and, folded, the outer screen). iOS: an iPhone Duo's (0-180°, inward only: closed, half-opened is the 100° book posture, laptop the book turned hinge-level, tent 70° hinge-level, on the cover screen when it comes from closed and the inner one from open, opened), which SpringBoard moves to, moving the content to the inner screen when it opens past its swap boundary. motion sweep (default) is SpringBoard's synthetic sweep: duration in seconds (default: SpringBoard's median hand fold per direction, faster opening than closing; 0 is the instant swap, only from closed) and profile (default continuous, as the real device: the inner screen lights mid-fold; fade cross-fades; default is SpringBoard's selected one). motion hand replays one whole sweep of SpringBoard's 100 Hz hand recording of the real device to closed or opened, of a band's speed (default medium, about 0.6 s). orientation (iOS) names what the screen the fold leaves in use shows, as rotate's does (laptop and tent stand hinge-level, the hinge on top: landscape-right on the inner screen, landscape-left on the cover, where a tent from closed stands; the other landscape makes either the book). Returns angle (where SpringBoard left the hinge when it says, named in angle_source, else the target), target, posture (Android: closed, half-opened, opened, flipped or tent, or unknown when the guest reports none of them; iOS: closed, half-opened, opened, and laptop and tent by name unless an orientation other than the hinge-level one turns them into the book, half-opened; iOS posture by angle is SpringBoard's own boundaries: closed below 5°, opened from 176°, half-opened between; iOS only: springboard_posture, SpringBoard's own name for the angle), folded, the size the guest lays out for (iOS: of the screen in use, named in display), and on iOS motion, profile, band, duration, orientation and seconds (the fold's time). iOS: a new set of fold options first parses SpringBoard's settings, about 4 s once before the hinge moves and not in seconds; the 32 most recent sets are kept. iOS continuous (with angle alone, iOS 27.2) moves the hinge as Xcode's hinge slider does, through the runtime's device-state relay, which takes it there over 0.3 s while SpringBoard's continuous fold follows; it returns once the angle is sent, with angle (the whole degrees sent, 0-180), target and posture. Send angles as a slider moves, every 1/30 s or so: SpringBoard settles a hinge held mid-way to one screen. The first call starts the device's relay program, kept until shutdown, erase or delete |
| `xr` | Android | no: it drives the emulator console, which a physical device doesn't have | device, action(recenter \| rotate\|move: x, y, z \| options: environment(day\|night), passthrough(0-1) \| input: mode(mouse\|hand\|eye) \| viewport: mode(pan\|zoom\|rotate) \| pointer: x, y, phase?(move\|down\|up\|click) \| hand\|eye: x, y, press?(aim\|press) \| gesture: gesture(left-pinch\|left-grab\|left-poke\|right-pinch\|right-grab\|right-poke)) | Android XR: turn (radians) or move (meters) the head, recenter, set the room and passthrough, the input mode, aim or pinch the hand ray and look or select with gaze at pixels (stock's gRPC hand and eye events), a hand gesture, or point the dual-mode mouse |
| `select` | Android, iOS | yes | device, extent?(all\|left\|right\|up\|down\|word_left\|word_right\|line_start\|line_end), count?; iOS: set?, repair?, backend?(auto\|native\|stock) | Select text in the focused field with key presses, `count` steps (default 1, at most 1000). Android: Ctrl+A for all, else Shift (and Ctrl for words) with the arrow, Home or End keys (before API 34, with no Ctrl, Alt forms). iOS (#2435): Cmd+A for all, Shift with the arrow keys, Option+Shift for words, Cmd+Shift+Left or Right for the line's start or end; backend: stock answers unsupported (simctl sends no keys). `type` with `clear` empties the field first |
| `touchpad` | Android | no: it drives the emulator console, which a physical device doesn't have | device, x, y, phase?(down\|move\|up\|tap) \| x, y, to_x, to_y, duration_ms? (a swipe) | Touch or swipe the touchpad beside the screen, in touchpad units (Android XR display glasses: `hw.touchpad0`) |
| `stylus` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, x, y, phase?(tap\|hover\|down\|move\|up\|leave), pressure?(1-255), button?, eraser? \| x, y, to_x, to_y, duration_ms? (a stroke); iOS: set? | A stylus on the touch screen at the screenshot's pixels. Android: what the stock emulator's gRPC pen events send: hover over it, touch, move, lift or leave, with the barrel button or the eraser end; or draw a stroke. iPad: the Apple Pencil (UITouch type .pencil): tap, down, move, up or a stroke; hover, pressure, button and eraser are refused (the simulator's touch screen has none) |
| `car_start` | Android | no: it drives the emulator console, which a physical device doesn't have | device, input?(touch\|rotary\|hybrid), resolution?(800x480\|1280x720\|1920x1080), dpi?(160), headless?(false) | Android Auto projection: run Google's Desktop Head Unit (installed by `emu -provision-dhu`) against a booted phone and supervise it (its PID is kept in the AVD's simee directory). Needs Android Auto on the phone (6.0 or newer) with its head unit server running (developer mode, then "Start head unit server"); each phone gets its own host port, a redirect on that phone's console (`redir add`) to port 5277, and its own head unit; only a console that refuses `redir` falls back to `adb forward`, and then `redir_fallback` says why. Then tap/swipe/screenshot with display=car, and `vehicle` sets speed, gear, night and parking-brake. Returns pid, serial, forward_port, forward (console_redir or adb_forward), resolution, dpi, input and headless. It then waits up to 15 s for the handshake (`handshake`: connected, pending or unchecked); one that stalls restarts the phone's head unit server and connects once more (`server_restarted`, `steps`), and a second stall is an error. On Linux, `headless` with no DISPLAY or WAYLAND_DISPLAY runs the head unit under a private Xvfb with software rendering (stopped by car_stop), or refuses and names the package to install when Xvfb is missing |
| `car_prepare` | Android | yes | device, dir, abi?, locales?, density?, backend?(auto\|native\|stock) | Android Auto's APKs onto a phone, from a directory you supply (nothing is downloaded): picks base.apk and the ABI, language and density splits the phone needs (`locales` default to en-US; abi and density default to the phone's own; missing ones are listed in `missing`, and a missing base or ABI split is an error), checks that the installed Android Auto's key (a stub's, on a Play image) signed them all and refuses otherwise, naming both certificate digests, then installs them together. `steps` lists each step as applied or already-done, so a second run changes nothing. Android only; developer mode and the head unit server are still set on the phone |
| `car_stop` | Android | no: it drives the emulator console, which a physical device doesn't have | device | Stop the phone's Desktop Head Unit (and its private Xvfb) and remove its console redirect (or the adb forward that stood in for it); a head unit that already exited just has its record cleared |
| `rotary` | Android, iOS | no: it drives the emulator console, which a physical device doesn't have | device, ticks \| delta (Digital Crown units; iOS); iOS: set? | Turn a watch's rotary input: the Wear OS crown or bezel, the Apple Watch Digital Crown |
| `vehicle` | Android | no: it drives the emulator console, which a physical device doesn't have | device, property?(VHAL name or id: GEAR_SELECTION, gear, speed, 0x11600207, ...), area_id?, value? | Android Automotive's vehicle HAL: list every property's value, read one, or set one when `value` is given (typed by the property: drive, 12.5, true); through the emulator console's `car` command (simee) |
| `watch_gesture` | iOS |  | device, gesture(double-tap\|wrist-flick), set? | An Apple Watch hand gesture |
| `remote_swipe` | iOS |  | device, direction(up\|down\|left\|right), duration_ms?, set? | Swipe on the Siri Remote's touch surface (Apple TV) |
| `pointer` | iOS |  | device, x, y, action?(move\|click\|down\|up), button?(primary\|secondary), hold_ms? \| x, y, to_x, to_y, button? (a drag), set? | The iPad's pointer (a mouse, as Simulator.app's pointer capture connects): move it to the screenshot's pixels and hover there, click, press or release a button there, or drag to to_x, to_y. Exact on iOS 26.5, within ~20 pt on 27.2. A button held by `down` keeps the pointer's place for the next calls on a server (`simee serve`, or `simee mcp`) until a reboot; `down` without one, `up` with nothing held, and `move`/`up` after a failed call lost the held button are refused |
| `vision` | iOS |  | device, action(gaze\|pinch: x, y, phase?(click\|down\|move\|up) \| look: yaw, pitch \| move: dx, dy, dz \| recenter), set? | Apple Vision Pro only (visionOS 26.5 and 27.2): rest the gaze on the screenshot's pixels (gaze), look and pinch there (pinch: a click, or down, move and up for a drag, which holds the pinch on a server, `simee serve` or `simee mcp`), turn the head by yaw (positive turns left) and pitch (positive looks up) degrees (look; pitch stops at ±89), move it by meters in its level frame, x right, y up, z back (move), or put it back (recenter). The head is held per device and boot in the process that runs the call, so on a server or `simee mcp` turns and moves add up; a CLI call without a server starts from recentered. Returns the head: yaw, pitch, position [x, y, z] and pinching |
| `carplay` | iOS |  | device, on, set? | Attach (or detach) the CarPlay display to a booted iPhone (iOS 27 through a CarPlayApp shim); then tap/swipe/screenshot with display=carplay. On iOS 27 `on` fails (CarPlay left off) if CarPlayApp isn't running afterwards, and `off` fails if CarPlayApp survives its kill; `shutdown` runs `off` first while CarPlayApp is running, so the shutdown writes no crash report |
<!-- /generated -->

`rotate` returns `{orientation}` on iOS. On an iPhone Duo it also returns `via` (`relay` or
`sweep`, the path that turned it), `seconds`, `shown` (the orientation the lit screen shows
after, where it can be read), `fallback_reason` (why `auto` passed the relay over, where it did)
and `note` (the device turned but the app in front kept its own orientation; a bare rotate then
steps on past the one it refused); see docs/ios-versions.md for the two paths. Android's
`lock` and `user_rotation` (the locked side, quarter turns clockwise) read back as
`{locked, user_rotation}`. On Android `rotate` otherwise returns `{rotation, note?}`:

- **When it returns.** Once the guest has turned, or at most 3 s after the turn when it hasn't.
  When the guest can't turn at all, it returns after one read: the app in front pins its
  orientation (portrait, landscape, nosensor, their reverses, locked), or auto-rotate is off and
  the app doesn't ask for the sensor (sensor, full sensor, sensor landscape or portrait). A locked
  guest whose app's orientation can't be read counts as one that may turn, and polls the full 3 s.
  The guest's rotation is display 0's (`mDisplayId=0`), not another display's.
- **`rotation`** is the degrees the display is at. It is `null` without adb, or when the guest's
  window manager doesn't answer in time.
- **`note`** says why the guest stayed, or that it may only have been slow.

## Typing text (`type`)

Both platforms type US ASCII and the control keys (Return, Tab, Escape, Backspace) as key events and paste
other text (accents, other scripts, emoji).

- Android sets the guest clipboard through emu's clipboard pipe, waits until the pipe reports the clip delivered to the
  guest, and presses Paste (KEYCODE_PASTE, injected with `adb shell input keyevent 279`, which returns once the app
  has handled it: the next clip can't replace this one first, and later keys can't overtake it). It needs simee's
  emu (a stock emulator refuses) and adb. Images before API 34 have no Ctrl or Paste key in their layout, so a
  Ctrl+V there would type `v` (#1410).
- Android's `mode` picks the way in: `keys` presses every character (one with no US key is an error before anything
  is sent), `paste` pastes all of it (ASCII too, in one paste), `auto` (the default) presses text the US layout types
  whole, and pastes text with any other character whole, pressing only its control keys (Return, Tab, Escape,
  Backspace): Gboard commits a typed key asynchronously, so a key just before a paste could land after it (#1410).
  iOS is always `auto`, by word; it refuses `mode` other than `auto` and `clear`.
- `text` is at most 5,000 characters per call (`sim_core::paste::MAX_TYPE_CHARS`, `maxLength` in the schema); a longer
  one is an error naming the cap, before anything is sent. Android's keys cost a console round trip and 5 ms each, so
  a call can run for tens of seconds, and over MCP `type` is a task (#1420). Send longer text in several calls.
- Android types one key stroke every 5 ms: a burst with no gap lost stretches of text in Gboard on API 34 to 36.
- Android's `clear: true` empties the focused field first (Ctrl+A, then Delete). `select` extends a selection with
  key presses (`all`, or Shift with the arrows, Ctrl+Shift for words, Shift+Home/End for a line) so a later `type`
  replaces it. The API level is the image's, else the running guest's `ro.build.version.sdk` over adb; with neither known, `clear` and
  `select` take the Alt forms (they work on every image; a Ctrl chord on one without Ctrl types its letter). Images before API 34 map no Ctrl key (their `qwerty2.idc` picks `qwerty.kl`, under stock's
  emulator too), so there `all` is Alt+Right, Alt+Down, Shift+Alt+Up, Shift+Alt+Left with Alt and Shift each pressed once
  and held (a modifier released and pressed again can lock instead, and then nothing is selected, #2213), `clear` is that then
  Backspace, a line end (a screen line: wrapped text has several) is Shift+Alt+Left or Right, and word steps are
  refused. A field with a dropdown (AutoCompleteTextView) keeps Up and Down while its popup shows, so the Left and
  Right steps are what select a one-line field's text there; a multi-line field whose popup shows gets only the
  caret's screen line (#1831, `sim_core::textedit::ALL_WITHOUT_CTRL`). Some fields keep no key-extended selection
  at all (Google Messages' Start chat, a chips/recipient field, on API 33), so no select-then-delete chord clears
  them: Alt+Backspace (`sim_core::textedit::LINE_DELETE`) does, one screen line per press, but a press on an empty
  chips field deletes the previous chip, so it is only safe while the field can be read back. So below API 34
  `clear` reads the focused field back after the chord (a uiautomator dump, and the input method's EditorInfo for
  its hint, since an empty field's dump text is its hint; `sim_core::textedit::focused_text`) and presses
  Alt+Backspace while it isn't empty, reading before every press, at most 16 times, stopping when a press changes
  nothing. Each read costs about 2 s on API 33: a field the chord empties costs one, a recipient wrapped to 4
  screen lines five (about 10 s). A field that still holds text makes `type` answer
  `{"warning": "the field kept N characters..."}`, and one it can't read (no adb, no dump, a password field)
  `{"warning": "...may have kept its text..."}`, instead of null. A field holding exactly its hint reads as empty.
- The app sees a paste: no IME composing events and no per-character `TextWatcher` calls.
- iOS sets the device pasteboard (`simctl pbcopy`), reads it back to confirm, sends Cmd+V and pastes whole grapheme
  clusters within whole words (UIKit's smart insert spaces a paste inside a word; a decomposed accent, a keycap or an
  emoji sequence is never split).
- On iOS `clipboard_settle_ms` (default 500) is also the wait after every Cmd+V, the last included, before the next
  key, the next paste or the return, so a `key` or `type` that follows can't overtake the paste. Raising it slows every
  paste; lowering it risks the paste landing after later keys.
- The clipboard then holds the pasted text, unless `restore_clipboard` is true. That puts the previous contents back
  `clipboard_settle_ms` after the last paste and answers `{clipboard_restored: true, ...}`.
- Nothing says when the app read the clip, so a slow app can still paste the old text: raise the wait. Nor does
  anything say whether a paste landed: with no focused field, or a field that refuses paste, `type` still succeeds on
  both platforms (check the screen or the field).

### What iOS's `restore_clipboard` puts back

Only plain text is restored. Before the first paste `type` reads the pasteboard's text (`simctl pbpaste`) and its item
types (`simctl pbinfo`: `Item <n>: <type>: Promised`, one line per item and type). The answer then says what is left:

- `not_restored` lists the types that were not put back: an image item (`public.png`), or the image of a mixed item that
  held an image and text (`public.png` beside `public.utf8-plain-text`; the text comes back, the image doesn't).
  `note` says so.
- If `pbinfo` fails, or prints something simee doesn't recognize, `type` still types and still restores the text. What
  else the pasteboard held is unknown, so `not_restored` is `["unknown"]` and `reason` carries the error.
- If the old text can't be read (`pbpaste` fails, or it isn't UTF-8), `type` is an error before the first key: pasting
  would lose the clipboard.
- A failure to put the text back is an error, as before.

## Android images this host can't run

Android `create` refuses a system image this host can't boot, and `boot` refuses an AVD made from one
before it starts `emu` (#2366): x86_64 images on Apple silicon, arm64 images on x86_64, API 28 and
older. The error says why and gives the `emu -provision <api> -tag <tag> -abi <abi>` that fetches one
that runs here. `SIMEE_ANY_GUEST=1` in simee's environment turns both refusals off.

## Android console ports

Android boots pick their console/adb pair from 5554-5682 by default, or from `SIMEE_EMU_PORTS=<first>-<last>`
(`5700-5798`, an even first port) when it is set in the environment of simee, the desktop or `emu`
(#658). `boot` (and the desktop's Boot button) takes the lowest free even port of the range;
`boot_many`'s `first_port` defaults to the range's first and must lie inside it; a full range is an
error naming it, and an unusable value is refused with a message. An explicit `emu -port N` still wins.
The farm guide's "Console-port range" has the reasoning for the default.

## Android settings

`appearance`, `privacy` and `content_size` take iOS's parameters on Android devices too (#159), and
`display_density` is Android's own. Each runs over adb's shell, reads back what it set, and returns
that reading with the commands it ran (`appearance` returns null, as on iOS, and its `mode` is a
plain string in the schema, so its tool in the MCP server's core list stays within its size budget);
a reading that isn't what was set is an error, as
is output that says a command failed. On iOS the three return null, as before. `set` is iOS's device
set and Android ignores it. The mappings live in `crates/sim-core/src/android_settings.rs`.

`appearance`:

| iOS `mode` | Android |
| --- | --- |
| `light` | `cmd uimode night no` |
| `dark` | `cmd uimode night yes` |
| (none) | `auto`: `cmd uimode night auto`, light or dark by the time of day (iOS refuses it) |

`cmd uimode night` is read after the change and must say the mode that was set.

`privacy` maps an iOS service to the runtime permissions an app asks for (its actions on both
platforms are below the Android details). Only the permissions the
app's manifest requests are changed (`dumpsys package` says which); a service none of whose
permissions the app requests is an error. A permission's full name (`android.permission.CAMERA`, or
an app's own) is taken as it is.

| iOS `service` | Android permissions |
| --- | --- |
| `camera` | `CAMERA` |
| `microphone` | `RECORD_AUDIO` |
| `location` | `ACCESS_FINE_LOCATION`, `ACCESS_COARSE_LOCATION` |
| `location-always` | those, and from API 29 `ACCESS_BACKGROUND_LOCATION` (granted after them, revoked before them) |
| `contacts` | `READ_CONTACTS`, `WRITE_CONTACTS` |
| `calendar` | `READ_CALENDAR`, `WRITE_CALENDAR` |
| `photos` | `READ_EXTERNAL_STORAGE` before API 33; `READ_MEDIA_IMAGES`, `READ_MEDIA_VIDEO` from 33; and `READ_MEDIA_VISUAL_USER_SELECTED` from 34 |
| `notifications` | `POST_NOTIFICATIONS`, API 33 and later (before 33 notifications aren't a permission, and the call says so) |
| `all` | every row above that the device's API level has |

Other iOS services (`motion`, `reminders`, `siri`, `media-library`, `photos-add`, ...) have no
Android equivalent and are refused with the list above. A grant runs `pm grant <package>
<permission>` for each, a revoke `pm revoke` (Android stops the app when a permission it holds is
revoked); the framework keeps each permission's app-op in step. An app that targets an API before 23
holds its permissions from install, so `pm` can't change them: for it `privacy` sets the app-ops
instead (`appops set <package> <op> allow|ignore`; `CAMERA`, `RECORD_AUDIO`, `FINE_LOCATION`,
`COARSE_LOCATION`, `READ_CONTACTS`, `WRITE_CONTACTS`, `READ_CALENDAR`, `WRITE_CALENDAR`,
`READ_EXTERNAL_STORAGE`, `READ_MEDIA_IMAGES`, `READ_MEDIA_VIDEO`, `POST_NOTIFICATION`). The result
is `{bundle_id, service, action, granted, target_sdk, permissions: {name: granted}, states: {name:
{state, granted, flags}}, app_ops: {op: mode}, commands}`: each requested permission's `granted=`,
its state and its runtime flags, and each app-op's mode in force (the uid's where one is set, else
the package's; `default` with no entry) after the change.

`privacy`'s actions (#2470), on both platforms:

| `action` | Android | iOS | Reads back as |
| --- | --- | --- | --- |
| `grant` | `pm grant` | CoreSimulator's `setPrivacyAccessForService:` | `granted` |
| `revoke` | `pm revoke` | the same call, not granted | iOS `denied`; Android `not_determined` unless the user had decided |
| `deny` | `pm revoke`, then `pm set-permission-flags <pkg> <perm> user-set user-fixed` (no dialog; only Settings can grant it) | the same as `revoke` (TCC's `denied`: the app sees `.denied`, no alert) | `denied` |
| `reset` | `pm revoke`, then `pm clear-permission-flags <pkg> <perm> user-set user-fixed` (the next request shows the dialog) | CoreSimulator's `resetPrivacyAccessForService:` (the next request shows the alert) | `not_determined` |
| `read` | `dumpsys package` and `appops get` only | the stores below only | as it is |

`service` is required but for `read`, which reads `all` without one. On Android `read` and a
`reset` of `all` cover every runtime permission the app has in `dumpsys package`, its own included.
A legacy app's `deny` sets its app-ops `ignore` and `reset` sets them `default`. A runtime
permission is `granted` when `granted=true`, `denied` when not granted with `USER_SET`,
`USER_FIXED`, `POLICY_FIXED` or `SYSTEM_FIXED` in its flags, and `not_determined` otherwise.

On iOS each result is `{bundle_id, service, action, granted, states}`, the states read in process
(no `sqlite3` or `plutil`): TCC services from the device's `Library/TCC/TCC.db` `access` rows for
the app (`auth_value` 0 `denied`, 2 `granted`, 3 `limited`, no row `not_determined`), keyed by
simee's names, with a row simee has no name for keyed by its `kTCCService…` identifier (`grant all`
writes one `kTCCServiceAll` row, which stands for every service without a row of its own: those
read its state with `via: "kTCCServiceAll"`); `location`
and `location-always` from locationd's `Library/Caches/locationd/clients.plist` (`authorization`
1 `denied`, 2 when in use, 4 always, none `not_determined`; `location-always` held only when in use
reads `limited`). A change to one service that doesn't read back as the table says within 3 seconds
is an error.

`content_size` sets `settings put system font_scale`. iOS's default size, `large`, is Android's
1.0; Android's own steps follow, and the three largest accessibility sizes share 2.0, the most
Android's settings offer:

| iOS `size` (index) | `font_scale` |
| --- | --- |
| `extra-small` (0) | 0.8 |
| `small` (1) | 0.85 (Android's Small) |
| `medium` (2) | 0.9 |
| `large` (3) | 1.0 (the default) |
| `extra-large` (4) | 1.15 (Android's Large) |
| `extra-extra-large` (5) | 1.3 (Android's Largest before API 34) |
| `extra-extra-extra-large` (6) | 1.5 |
| `accessibility-medium` (7) | 1.8 |
| `accessibility-large` (8) to `accessibility-extra-extra-extra-large` (11) | 2.0 |

`size: "reset"` (Android only) runs `settings delete system font_scale`, the system's default. The
result is `{size, font_scale, commands}`: the scale as read back (null when none is set) and the
smallest iOS size with that scale.

`display_density` has no iOS counterpart (a simulator's screen is its device type's). `dpi`
(72-1000) runs `wm density <dpi>`, `resolution` (`<width>x<height>`, each side 100-8192) runs `wm
size <resolution>`, and `reset: true` runs `wm density reset` and `wm size reset`; with none of them
it only reads. The result is `{dpi, physical_dpi, override_dpi, resolution, physical_resolution,
override_resolution, commands}` from `wm density` and `wm size`: `dpi` and `resolution` are what is
in force, the override where there is one.

`connectivity` (#2445) is Android's own too. Each toggle is `true` or `false`: `svc wifi|data|
bluetooth|nfc enable|disable`, `cmd connectivity airplane-mode enable|disable` (before API 30 the
`airplane_mode_on` setting and its broadcast) and `cmd location set-location-enabled` (before API 30
the `location_mode` setting). Airplane mode goes first, so a radio asked for beside it is set
after it and wins. All six are then read back (`settings get global wifi_on|mobile_data|
bluetooth_on|airplane_mode_on`, `dumpsys nfc`, `cmd location is-location-enabled`), waiting up to 5 s
for a radio asked for to read as asked; one that never does is an error, such as NFC on an AVD with
no NFC service. A radio not asked for that has no reading is `null`. `airplane` is the setting
`network_state` reads as `offline`, so the two agree. Both backends (#2428) run the same commands:
`native` over simee's own adb client (no `adb` binary or server; only a device simee's emu runs),
`stock` through the `adb` binary, and `auto` takes native and falls back to stock before anything
ran on the device. `simee connectivity <device> [--wifi true|false] [--data ..] [--bluetooth ..]
[--nfc ..] [--airplane ..] [--location ..] [--backend ..]` calls it.

`jobs` and `alarms` (#2513) list what an app has scheduled, on Android. `jobs` parses `dumpsys
jobscheduler` (API 29 to 36; lines are matched by label, as their order varies by release) into
each job's id, user, package, service, `work_manager` (WorkManager's `SystemJobService`; the worker
class isn't in the dump), periodic `interval_ms` and `flex_ms`, required and unsatisfied
constraints, network type, `earliest_run_in_ms` and `latest_run_in_ms` (relative to the dump:
negative is already eligible or overdue), and `pending` and `running` from the queues. `bundle_id`
limits it to one app. `jobs {bundle_id, run: <id>}` runs one now with `cmd jobscheduler run`, which
returns once the job started, not finished. `cmd` exits 0 when it refuses, so the output is read:
unmet constraints are an error naming `force: true` (`-f`), which runs the job anyway; an unknown
package or job id is an error too. `alarms` parses `dumpsys alarm`, which has no package filter
(simee applies `bundle_id`), into each pending alarm's package, type, `wakeup`, tag,
`trigger_in_ms`, window, repeat interval, flags and the PendingIntent or listener that fires.
Android has no shell command that fires a pending alarm, so `alarms` has no `fire`; AutoMobile's
`backgroundWork` doesn't either. The native path, the app_process server's `JobScheduler` and
`AlarmManager` reads, doesn't exist yet: `backend: native` is refused and `auto` runs stock.
`simee jobs <device> [--bundle-id ..] [--run <id> [--force]]` and `simee alarms <device>
[--bundle-id ..]` call them.
`display_profile` (#2484) is Android's too: the display-cutout emulation overlay (`none`, `corner`,
`double`, `hole`, `tall`, `waterfall`), the navigation-bar mode overlay (`default`, the image's own,
`gesture`, `threebutton`, `twobutton`) and force dark. `cmd overlay enable-exclusive --category
<package>` switches a group atomically and `cmd overlay disable` clears the rest, so exactly one
value is in force. `nav_mode: default` puts back the overlays that were in force before simee's first
change to the navigation bar (recorded in `<avd>/simee/display_profile.json` and removed once restored),
not the framework's base, which on stock images is three-button; where simee hasn't changed it, it does
nothing. `previous` returns each value as read before the call. `cmd overlay list android` is read back (a gestural back-sensitivity variant reads
as `gesture`), waiting up to 5 s, and a value that doesn't read as asked is an error. `available`
lists the values the image ships: asking for one it lacks is an error naming them. `oem` names a
persona (`pixel-baseline`, `samsung-oneui`, `xiaomi-hyperos`, `oneplus-oxygenos`, `oppo-coloros` and
the other vendors, `sim_core::display_profile::PERSONAS`) whose display facets apply: a punch-hole
cutout for the vendors that ship one, and One UI's three-button bar. A persona is the whole display: a
facet it doesn't set is put back (no cutout, `nav_mode: default`), so applying `pixel-baseline` after
`samsung-oneui` undoes it. `cutout` and `nav_mode` given beside it win. A persona is the display an app sees, not the vendor's firmware: no `Build` props,
SystemUI, keyboard or background-kill policy. Overlay categories and force dark are API 29+; on an
older guest the fields read `null` and asking for one is an error. `rotate` with `lock` (true turns
auto-rotate off: `accelerometer_rotation 0`) or `user_rotation` (0 upright, 1 90°, 2 180°, 3 270°
clockwise: the side a locked display holds) sets those settings over adb instead of turning, and
returns `{locked, user_rotation}` as read back. Only the stock path exists (#2428): `native`,
the same over the guest channel, is missing, so `auto` runs stock. `simee display-profile <device>
[--cutout ..] [--nav-mode ..] [--oem ..] [--force-dark true|false] [--backend ..]` and `simee rotate
<device> [--lock true|false] [--user-rotation 0-3]` call them.

## Installing only a changed build (`install {if_changed, reset_data}`)

`if_changed: true` answers `{skipped: true, reason}` when the device already has the identical
build (#3051). On iOS the installed bundle is compared with the one given: a signed bundle by its
`Info.plist`, executable and `_CodeSignature/CodeResources` (the seal hashes every other file), an
unsigned bundle by every file it holds. On Android the host keeps a record of what simee installed
on each device, trusted only while `dumpsys package` still shows user 0 with the app installed and
the same `codePath` and `lastUpdateTime`. Android refuses `user` with either option: both act on
user 0. A skip changes nothing on the device, so `grant_all`, `downgrade` and `test` don't apply
to it. `reset_data: true` clears the app's data too, on a skip or after the install: `pm clear`
on Android; on iOS the app is terminated and its data container emptied (its directories and
metadata kept). The iOS reset leaves App Group containers and the keychain alone, and `cfprefsd`
may still hold the app's preferences in memory, so `UserDefaults` written before the reset can
survive it until `cfprefsd` drops its cache.

## App bundles (`app_export`, `app_import`)

One app, not a whole device (#174): the portable bundle of `export` (a manifest, content-addressed
LZ4 chunks, a directory or one `.tar`) with `app` set in its manifest, so `import` refuses it
and `app_import` refuses a device's. An app goes to a device of its own platform; the platform is
the bundle's `platform`.

- **Parts.** `include` is a list of `binary`, `data`, `prefs` and `external` (Android only); the
  default is binary and data. `data` has the preferences, so `prefs` beside it is the same part;
  `prefs` alone is just `shared_prefs` (Android) or `Library/Preferences` (iOS). `keychain` is
  refused on both: iOS keeps keychain items as rows in the device's keychain database, which only a
  whole-device `export` carries; Android has none per app.
- **Secrets.** Sign-in state is app data, so the default carries it (that is what makes the app
  launch signed in). The manifest's `secrets` names each part that can hold it, each `excludable`
  by leaving it out of `include`; `app_export`'s answer repeats the list.
- **Android.** Each file part is a tar (`parts/data.tar`, `parts/prefs.tar`, `parts/external.tar`)
  with every file's owner ids and mode in its headers; the APK set is `parts/apk/<name>.apk`. Files
  are read with `run-as` (a debuggable app), else as root (adbd's, `su 0`, or `adb root` only with
  `root: true`); a release app on a Play Store image has neither, and the call says so (the
  `userdata` disk is encrypted on the host, so there is no offline path). Every tar, on the way out
  and on the way in, passes one filter (`sim_bundle::app::filter`): caches (`cache`, `code_cache`)
  and the `lib` link stay out, and a path with `..` or a character a bundle can't hold, an entry
  under a symlink the archive made, a symlink to an absolute path or out of the app's files, a hard
  link, a device node and a path named twice are dropped and listed (`dropped` on export, `skipped`
  on import). An import stops the app, installs the APKs with `adb install-multiple -r` (Android's
  signature check stands), empties the data directory but for `lib`, uploads the tar into it
  through the checked `write` path (a hash is compared on the device) and unpacks it as `run-as`
  or root. As root, every file is then given the owner of the destination's own data directory
  (the uid differs per device, so the export's is never reused; `uid` in the answer) and `restorecon
  -R` gives each its policy's SELinux label; under `run-as` the files are the app's own as they are
  made. An import refuses a device whose API level is lower than the export's, and an app that is
  neither in the bundle nor installed. A part is at most 512 MiB (it crosses adb in memory).
- **iOS.** The bundle keeps the containers as the device lays them out (`data/Containers/Data/...`),
  with the whole-device export's tree rules: the same symlinks refused, `Library/Caches` and `tmp`
  left empty. A container's UUID belongs to its device, so an import finds the destination's own
  containers by the identifier in their metadata files (never by a path in the bundle), starts the
  app once when it has no data container yet, replaces what is in each and keeps the device's metadata
  files. The binary is installed with `simctl install` (the device must be booted); a system app's
  binary lives in the runtime, so it has none to export. A group container the destination doesn't
  have yet is skipped and said. Stop the app before exporting: a file that changes while it is read
  fails the export.
- **CLI.** `simee app-export <device> <bundle id> <to> [--include binary,data] [--root]` and
  `simee app-import <device> <from> [--root]`.

## Accessibility

`accessibility` sets and reads the display and text accommodations by one set of field names on both
platforms (#674); `accessibility_reset` puts every field back. `content_size` and
`increase_contrast` stay as they are. Each field of the answer is `{supported, needs_relaunch,
rendered_in_captures, note, value?}`: `supported` is `true`, `"partial"` (an app must relaunch) or
`false` (no `value`, and setting it is an error that says why). Every change is read back from the
device, and a reading that isn't what was set is an error. A call that names no field only reads.
The mappings live in `crates/sim-core/src/accessibility.rs`.

| Field | Android | iOS |
| --- | --- | --- |
| `text_size` | `settings put system font_scale` (`content_size`'s sizes, or `reset`) | not here: `content_size` |
| `bold_text` | `secure font_weight_adjustment` 300 or 0 (API 31+) | unavailable |
| `increase_contrast` | `secure high_text_contrast_enabled`, and `contrast_level` from API 34 | not here: `increase_contrast` |
| `reduce_motion` | `global transition_animation_scale` and `animator_duration_scale` 0 or 1.0 (`partial`: apps read them when they start) | unavailable |
| `reduce_transparency` | none: `supported: false` | unavailable |
| `color_filter` | `secure accessibility_display_daltonizer_enabled` and `accessibility_display_daltonizer` (protanomaly 11, deuteranomaly 12, tritanomaly 13, grayscale 0); `off` | unavailable |
| `invert` | `secure accessibility_display_inversion_enabled` | `defaults write com.apple.Accessibility InvertColorsEnabled -bool`: the framebuffer inverts at once |
| `magnification` | `secure accessibility_display_magnification_enabled` | unavailable |
| `extra_dim` | `secure reduce_bright_colors_activated` (API 31+) | none |

`rendered_in_captures` says whether the change shows in a captured frame. On the emulator the
system applies `invert`, `color_filter` and `extra_dim` (SurfaceFlinger holds the color matrix), but
the captured frames and the display don't include it, so they are `false`: the settings read back,
and a screenshot comparison won't see them. `bold_text`, `increase_contrast` and `text_size` are
visible. `reduce_motion` and `magnification` are `null`: the effect wasn't checked. Not compared with
the stock emulator. On iOS only `InvertColorsEnabled` is known to work; `ReduceMotionEnabled` reads
back but its effect isn't verified, `EnhancedTextLegibilityEnabled` showed no clear effect, and the
simulator's color filter keys aren't known (#677), so those fields answer unavailable with that reason.
`accessibility_reset` deletes the Android settings above (API-gated ones only where the API has them)
and writes `InvertColorsEnabled` false on iOS.

## Details the tool descriptions leave out

The MCP `tools/list` is read by every agent on every turn, so a method's description in `METHODS`
says what an agent needs to choose and call it. The rest is here.

- `boot` on iOS: `env` is the device launchd's environment, `shaped` injects the network shaper, and `profile` turns off a named
  set of daemons. With `settle` it waits up to `settle_timeout_s` (600) until the device's processes use under `settle_cpu_pct`
  (10) % of a core for `settle_window_s` (10) s. `settle_foreground` (the default) counts only foreground-QoS CPU. The result
  has the timings with `cpu_pct`, `foreground_cpu_pct`, `background_cpu_pct` and `cpu_s` (CPU-seconds the tree used since the
  boot; for a device already booted, since the first sample), and `settled` is false if it ran out of time. The wait samples
  the device from the boot call on, every 0.5 s once its `launchd_sim` is up, so the window fills while the device boots and
  the profile runs; it answers once both are done, at the first sample whose whole window is quiet, and `settle_timeout_s`
  runs from then. A burst during the boot is still in the window when it may answer. `settle_trace` adds the samples and
  their replay (`trace`, as `settle` returns it): `samples` are `[t, cpu_pct, background_cpu_pct]` over the interval
  each ends (t from the boot call; on Android `settle`, the guest's uptime), `open_s` is when the wait could first answer
  (the boot and profile done; 0 for `settle`), and `replay` gives, for a 3, 5 and 10 s window and the rule's own,
  `settled_s` (where a wait with that window would have answered: its first quiet sample from `open_s` on) and
  `unsettled_s` (when a whole window of that length read busy again after that: a late burst it would have let through). That is how a shorter window is judged against late
  bursts before it becomes a default (#2184). `profile` writes
  its daemon list before the boot of a shut-down device, so they never start; it names them as the `profile` method does
  (`automobile`: what AutoMobile turns off in every simulator it creates).
- `boot` on Android starts `emu` and waits for `sys.boot_completed`; it is silent unless `audio`. Once booted it looks
  once for an "Application Not Responding" dialog in the window list, shown or about to show (System UI's, after a first
  boot on a CPU-starved host, #2403, is often listed before it takes the focus), which takes every tap and key: it waits up to 60 s (at most what is left of `timeout_s`) for the dialog to clear
  and then says so in `note` ("System UI ANR after boot: waited it out; ..."), or fails with "System UI ANR after boot:
  host was CPU-starved; ..." while the device keeps running. Nothing dismisses the dialog. `boot_many` puts the same
  `note` in a device's entry and the same error in its `error`. `camera_back` and
  `camera_front` link a camera source as `camera_link` does, saved for later boots too. The device's console port is the
  lowest free pair of `SIMEE_EMU_PORTS`, else of 5554-5682 ([Android console ports](#android-console-ports)).
- `boot` with `companions`: it also boots the device's linked devices (kept links, iOS watch pairs), phone first, each as
  `boot` with the same timeout. `refuse` and `wait` admit the group as one (all or none, [Admission](#admission)'s linked
  groups), and a canceled boot shuts its device down. `companions` in the result lists each with `booted` or `error`: a
  failed companion doesn't fail the boot, and none boots after a device fails.
- `boot` and `admission`: `ignore` (the default) only reports the verdict as `admission` (also `admission_check`; nothing for
  a device already booted); `refuse` fails fast unless it is admit; `wait` waits until it is (at most `admission_timeout_s`,
  600) and returns `pacing`.
- `logs` on Android is the guest's console and logcat, for any running device by name, in the same shape (a list of lines, oldest
  first: the console's critical lines, at most a quarter of `lines`, then logcat's). With `stream` the first call starts one `adb
  logcat -v threadtime *:I` for the device in this process (`-T 500`: the device's last 500 lines first) and later calls answer the
  newest `lines` of the window `last` from what it has read (a ring of 4 MiB, each line timed when it arrives), so every window or
  client polling its own device reads its own stream over its own connection, and two devices stream independently. A stream nobody
  has read for 30 s stops (its `adb logcat` is killed), and the next call starts another; one for an earlier boot of the device ends
  when it boots again. Without `stream`, and with it when adb can't read the device (it isn't running, the host has no adb, adb
  refuses it, or the stream hasn't printed yet), the answer is what emu wrote to the AVD's `simee/` directory (`console.log` and `logcat.txt`, the last boot's too;
  `last` has no times to cut at there). A stream that has printed nothing (adb waiting for a device it doesn't know) is answered
  that way on every call, however often a window polls, and stops after 10 s (its `adb logcat` is killed): no new one starts for 30 s. `predicate` is refused: an Android log has none.
- `logs` on Android with a filter (`bundle_id`, `tag`, or a `min_level` other than `I`; names such as `warn` work too) skips the
  stream: a running device answers from one `logcat -d -v threadtime` over adb for the window `last`, filtered in the guest (an
  app by its uid, `logcat --uid`, from API 30; before that by its running processes' pids, so an app with no running process
  is an error saying so, not an empty list, as it is when the app has just crashed; a tag and level as a logcat filter spec),
  the newest `lines` of it. A dump past 16 MiB is an error asking for a shorter `last` or a narrower filter (logcat prints
  oldest first, so the cut would drop the newest lines). A device that isn't running, or a running one with no adb to reach it
  (as the unfiltered answer falls back), answers from emu's logcat file, filtered by tag and level. Two filters are refused
  there, with the reason: `bundle_id`, as the file's pids are another boot's, and a `min_level` below `I`, as emu writes the
  file at `*:I` and never had those lines.
- `crash_reports` on Android reads the device's DropBox (`dumpsys dropbox --print`): `data_app_crash`, `data_app_anr`,
  `data_app_native_crash`, the `system_app_` ones and `SYSTEM_TOMBSTONE`. Each report is one string whose first line is
  `<time> <tag> <process> pid <pid>: <summary>` (the exception, the ANR's subject or the fatal signal) and the rest the report:
  Android entries are report text, where iOS entries are host file paths. Each tag is its own `dumpsys` call, read up to
  16 MiB; a tag whose dump reached that (DropBox prints oldest first, so its newest reports are missing) puts one line
  starting `incomplete:` first in the list, naming the tag. An ANR's summary is its `Subject:` (else `Reason:`) line found in the
  first 4 KiB of the entry, because Android 16 starts an entry with the `/proc/pressure/*` dumps, before the subject.
- `failures_watch` (#2469) is `crash_reports` as a feed, a long poll that keeps nothing on the host. Its cursor is the time
  of the newest DropBox entry the caller has seen and how many entries of each tag were seen at that time (`tag:n`), so
  failures in one second, even of one tag, are each delivered once, whichever order they arrive in. A call without a cursor answers `{cursor, failures: []}` (where the feed stands; the past is in
  `crash_reports`); with one, the failures after it, oldest first, waiting up to `wait_ms` (at most 60000, one DropBox read
  every 2 s; each read is one `dumpsys` per tag). A cursor belongs to one `bundle_id` (or none): reused with another, it can report `missed_possible` when nothing rotated. A cursor older than every entry DropBox holds adds `missed_possible: true`; a cut tag
  adds `incomplete`, whose newest failures the feed can't see: read `logs` for them. A cursor ahead of every entry (DropBox rotated them out) stays where it is. It is Android only: iOS crash
  reports are files, and its feed is still to do, as are the perf and logs feeds (`logs {stream}` already is one for logs)
  and the `device_incident` record of an emulator's loss, which stay open on #2469.
- `hang_watch` (#184) is iOS's hang watcher. Android has no watcher: the system's own ANR (5 s) reaches `crash_reports` with
  the blocking thread's stack. A stack below 5 s needs `debuggerd -b <pid>`, which answers only as root (userdebug images,
  `adb root`; a `user` image such as Play Store's has no root), and no in-app agent is shipped for it. Owner default, deferred:
  not built yet. On iOS the watcher reads the app's main thread (lowest thread handle) through libproc each poll, and calls a
  stall when it has run at 50% of a core or more for `threshold_ms` (default 2000, at least 250); it then runs the host's
  `sample <pid> 1 10` (the main thread's block of its report is the event's `stack`; about 1.3 s, a cold symbol cache can take
  10 s, and the thread polls again after). One event per stall. It sees CPU-bound stalls only (a thread blocked on a lock or in
  I/O looks idle), and it can't yet tell a busy thread that is animating from a hung one. The events live in the process that
  started the watch and aren't yet listed in `crash_reports` or `perf_records`.
- `logs` with `backend`, `since` or (Android) `buffer` or `clear` (#2477) reads the running device's log once through one of its two
  paths and answers an object, `{lines, buffers, cleared, backend_used, fallback_reason?}` (`buffers` and `cleared` on Android
  only), where a call without them keeps its list. `since` is a Unix time in milliseconds (a session's start) and replaces
  `last`'s window; `regex` keeps the lines it matches on every read. Android: `buffer` is `main`, `system`, `crash`, `events`
  or `radio`, comma-separated, or `default` (main, system, crash, logcat's own, also what a routed read takes without one) or
  `all`; `clear: true` empties those buffers and reads nothing (it takes no filter, `since` or `regex`). Native is simee's
  guest agent (the app_process server behind `settings`) reading logd's `logdr` socket and clearing through `logd` as logcat
  does, from API 30, the agent's floor; its entries are printed as `logcat -v threadtime` prints them (an events entry's tag
  name and values too). Stock is one `adb logcat -d -v threadtime -b ..` (`-t` from `since` or the window, `--uid` for an app
  from API 30, its pids before), or `logcat -c -b ..`. The tag, level, regex and `lines` cut apply alike to both. iOS: native
  is `log show --style compact` spawned through CoreSimulator, stock `xcrun simctl spawn <udid> log show` with the same
  arguments (`--start` from `since`, to the second, else `--last`; `predicate`); `buffer` and `clear` are refused. `stream`
  takes none of these.
- `logs` on iOS with `stream`: the first call starts one in-device `log stream` for the device's boot and later calls answer the window
  from it without spawning; `stop_stream: true` stops the device's kept stream now and answers `{stream_stopped: true, lines}` (lines from `log show`); it stops after 5 idle minutes, a reboot, or when the process keeping it (`simee serve`, `simee mcp`) shuts
  down. A window is cut at each line's own timestamp, as `log show` cuts it: a line delivered late is in the window of when it was
  logged, and a multi-line message's continuation lines go with its first line. The device's clock is read off the lines (the host's
  time less the quickest delivery seen, about a millisecond). The stream keeps 16 MiB of lines, each line's bookkeeping counted, not only
  its text. When every reader of the device's stream in the last 5 minutes asks
  for the same `predicate` (or the first does), the stream carries it (`log stream --predicate`), so the device filters before the
  pipe; when readers differ, the stream reads everything and a read with a predicate goes to `log show`. Changing what the stream
  carries restarts it, so its first windows go to `log show` again. `log show` also answers a window reaching back before the stream
  started (or past what its ring still holds), and a `last` other than <n>s|m|h|d. The stream omits launchd_sim's lines, signpost state dumps and `Last log repeated` lines (iOS 27.2: 12% of a
  settled device's lines, 1% of a just-booted one's), and its timestamps are often 1 ms later than `log show`'s.
- `swipe`: on iOS the samples are sent on schedule, so a busy host doesn't stretch `duration_ms`. `edge` is a drag from
  Simulator.app's bezel: home and the app switcher from the bottom, Notification Center and Control Center from the top; Android's edge gestures need only the start point.
- `scroll` (#1243): planned in `sim_core::scroll`. A stroke moves 2 pixels per millisecond (60 to 400 ms), rests 150 ms where it
  lifts so the velocity at the lift is zero, and the next one touches down 40 ms later; at most 32 strokes a call (a longer scroll is
  refused, not cut short). A stroke stays 8% in from each side of the screen and within a quarter of the side of (x, y);
  one that would leave that span lifts and comes down again on the span's far side of the axis it ran out of, on the content
  the first stroke touched, not a navigation or tab bar. No stroke but a whole scroll's one is shorter than 40 pixels (past
  every platform's touch slop): a shorter leftover joins the stroke before it. A delta under a pixel plans nothing. Stream
  `wheel` events behind a scroll still waiting add to it. Android drags through its touch path: its display-socket wheel is the rotary encoder, which
  goes to the focused view and only vertically. Each stroke loses the platform's touch slop
  (about 10 points) before the content moves. Stream input's `wheel` and the desktop's wheel and trackpad call it.
  An iPad's main screen scrolls through the pointer service as a trackpad does (`via: wheel`, iOS 26.5 and 27.2): the pointer moves to
  (x, y) as `pointer` moves it, then `sim_core::scroll::wheel` sends a phased scroll (may-begin, began, changes of at most 16 points
  16 ms apart, 8 still changes, ended), each event an `IOHIDEvent` scroll turned into Simulator.app's message by SimulatorKit's
  `IndigoHIDMessageForScrollEventFromHIDEventRef`. The content moves about one point per point of delta, less about 13 points of
  slop; ending while still moving would fling, so it rests first. An iPhone takes the same message (mouse or pointer service) and
  scrolls nothing, so it drags; so does an iPad while `pointer` holds a button (`down`, on any simee process: the pointer mark says so, #2192; a `click` or a drag elsewhere only makes it wait), with `panel` or another `display`, or on a runtime
  without the builder or IOKit's scroll events (checked before the pointer moves, so such a device never homes the pointer for a
  scroll). A failure after the scroll began still sends its end, so the scroll view isn't left tracking. The pointer's place is
  shared between simee processes as `pointer`'s is (below): a scroll from the desktop between two of a server's homes the next one
  (iOS 27.2, 2026-12-06: two servers and a CLI call taking turns, 8 scrolls, each pointer landed on its point; a scroll after
  another process's takes about 1.9 s with the homing, one after this process's own about 0.4 s). `dy` scrolls the upright
  screen's content in landscape-left and landscape-right too. The pointer stays drawn where the scroll left it (a screenshot shows
  it, 10 s later too) until the next touch hides it. Horizontal wheel scrolling is unverified.
- `pinch`, `multi_touch`, `drag_path` (#1176): planned in `sim_core::multitouch` on AutoMobile's `pinchOn`, `multiTouch` and
  `dragPath`, with their limits and messages (parameter names in snake_case; `multi_touch` also takes `longPress`). `pinch` needs
  `direction`, `scale`, or both distances; the distances are kept from max(10, a tenth of the screen's smaller side) to 0.9 of
  it, and a finger that would leave the screen refuses the call. The fingers start on the horizontal axis and turn clockwise
  (y down) by `rotation_degrees`, radius and angle changing together, so `scale: 1` turns without zooming. It answers the
  distances, scale and turn it played. `multi_touch` lays the fingers in a row (`finger_spacing` 10-400, default a tenth of the
  width within 40-160), shifted to stay on screen; a swipe's `distance` (default 0.3 of the screen) is shortened to the room
  left, with a `warning`, and refused under 20 pixels. `drag_path` moves at most 50 ms apart along each segment
  (`duration_ms` 1-5000), at most 20 s down in all. Android sends every finger in one report a frame over the display socket's
  `touches` line, which an emu advertises with `display.input=2` in its running-instance file: an older emu is refused before
  any input (boot it with this build's emu). iOS sends two fingers through the HID message builder's second point, and 3-5 as that
  message with a finger event added for each (one digitizer collection, as UIKit reports it).
- `drag_and_drop` (#1176): AutoMobile's `dragAndDrop` as a two-point `drag_path`: down at `from`, held `hold_ms` (600-3000,
  default 600, past Android's 400-500 ms `ViewConfiguration` long-press timeout and iOS's ~500 ms `UIDragInteraction` lift), to
  `to` in moves at most 50 ms apart over `duration_ms` (300-2000, default 500), held `release_hold_ms` (100-3000, default 200)
  on the target, lifted there. Refused before any input when `from` and `to` are under 1 pixel apart or off the screen. It
  answers each phase's time and the distance.
  A home-screen icon (#1841): on iOS 26.5 the defaults move it, as does a hold of 2000 ms (the longest measured); a first move between
  about 740 and 1,770 ms after the press (while the icon's context menu is presenting) doesn't. On iOS 27.2 no hold moves
  one, and XCUITest's `press(forDuration:thenDragTo:)` doesn't either: SpringBoard pauses every icon view and refuses to
  start a drag from a paused one, whatever touch arrives. In-app drags work on both. `drag_and_drop` takes an opt-in for
  27.2 (iOS only, not `drag_path`): `icon_drags: true` (CLI `--icon-drags true`) installs a small library in SpringBoard
  that clears that pause, after which icons drag (measured on an iPhone 17: Calendar dropped on Settings made a folder).
  The first call that installs it restarts SpringBoard and waits for it, about 13 s (12.7 s measured, the MCP task allows
  up to 33 s); later drags take about 2 s. `icon_drags: false` removes it and restarts SpringBoard; without the
  parameter nothing changes, and the device's shutdown ends it. Every process started while it is installed loads it, and
  it does nothing outside SpringBoard. Not run on the iPhone Duo runtime. The measurements are in docs/research/icon-lift.md.
- `screen`: `display` car is Android Auto's head unit (`car_start`); carplay is an iPhone's CarPlay screen. A folded Android foldable reports the size its guest lays out for (a Pixel Fold's 1080x2092, as uiautomator's
  bounds). `main` is the screen in use (an unfolded iPhone Duo's inner one); `outer` and `inner` are an iPhone Duo's two.
- `screenshot`: a folded Android foldable gives its outer screen as the scanout shows it (a Pixel Fold's 949x1840).
  - iOS: upright, the way the interface faces, as `simctl io screenshot` gives it (#913, #899): an iPhone turned to
    landscape gives 2622x1206 (an iPhone 17), one held upside down keeps the interface's last orientation, and an
    iPhone Duo's inner screen is 2853x2007 in portrait and 2007x2853 in landscape (its framebuffer holds it 2007x2853 in
    portrait). The turn is the screen's own interface orientation (`uiOrientation`, what `simctl io enumerate` prints);
    `contrast_check` reads the same picture (its `region` and finding boxes are in these pixels).
  - iOS coordinates are upright everywhere (#943): `screen` reports the upright size, and `tap`, `swipe`, `touch`,
    `stylus` and `pointer` take points (and `edge`) of the upright screen, mapped onto the framebuffer through the same
    turn, so a point read off a screenshot is tapped where it shows. `panel: true` on `screen`, `tap`, `swipe` and `touch`
    takes the framebuffer's own unturned pixels instead, for a client that shows the framebuffer as stored (a stream's
    viewer: `stream_start` sends it unturned). The `fold` result's `width` and `height` are upright too.
  - Agent-sized (#200): `scale` (a factor over 0, at most 1) or `max_size` (the longest side's cap in pixels; 0 is full size, as
    in `stream_start`; an image that already fits is left as it is) shrinks the image by area averaging, and `format: "jpeg"`
    with `quality` (1-100, default 80; chroma is subsampled below 90) encodes it as a baseline JPEG, its bytes in `jpeg`
    instead of `png` (the binary reply carries either). WebP isn't offered yet: there is no pure-Rust lossy WebP encoder.
  - `width` and `height` are the screenshot's own full-size dimensions, and a resized image adds `image_width` and
    `image_height`. A point at (x, y) in the image is (x * width / image_width, y * height / image_height) in the full
    screenshot. `tap` and `swipe` take the units of `screen`: the same as `width` and `height` except on a folded Android
    foldable, where the screenshot is the scanout (949x1840) and `screen` the guest's layout (1080x2092), so convert
    through the two sizes.
  - Without these parameters nothing changes: the full-size PNG, from the iOS screenshot cache or the emulator's own file.
    With them, iOS captures the frame and shapes it per call (the cache holds full-size PNGs), and Android decodes the
    emulator's PNG, shrinks and re-encodes it. Sizes and timings on devices: `docs/benchmarks.md` once measured.
- `tap`: held `hold_ms` (default: iOS 10, Android 8). `display` other than `main` is iOS only (an iPhone Duo's outer or inner screen, an iPhone's CarPlay screen).
- `button`: on Apple TV the Siri Remote's buttons are menu/back, home, select, play-pause and the arrows.
- `rotate` on iOS without an orientation turns one step from the orientation the device reports now (so a turn made
  elsewhere counts), and from simee's last turn only when that can't be read. An iPhone Duo's orientation goes with a
  sweep to where the hinge rests, so the hinge stays and both screens turn. That pose is, in order: where simee left it
  (unless the lit screen or a newer logged pose disagrees), else SpringBoard's last pose in the hour (about 3.5 s), else
  in its whole log (about 6 s a day of uptime), else the lit screen, else refused. Log reads try the hour first. A new
  angle and orientation pair first parses SpringBoard's settings (about 4 s, once).
- `type`: on iOS the hardware keyboard sends a key report every 3 ms. Android's `mode` and `clear` chords are under
  [Typing text](#typing-text-type). Both platforms type US ASCII and control keys (Return, Tab, Escape, Backspace) as key events and paste other text (accents, other scripts, emoji). Android sets the guest clipboard through emu's clipboard pipe, waits until the pipe reports the clip delivered to the guest, and presses Paste through adb (KEYCODE_PASTE); it needs simee's emu (a stock emulator refuses) and adb. iOS sets the device pasteboard (`simctl pbcopy`), reads it back to confirm, sends Cmd+V and pastes whole grapheme clusters within whole words (UIKit's smart insert spaces a paste inside a word; a decomposed accent, a keycap or an emoji sequence is never split). On iOS `clipboard_settle_ms` (default 500) is also the wait after every Cmd+V, the last included, before the next key, the next paste or the return, so a `key` or `type` that follows can't overtake the paste: raising it slows every paste, lowering it risks the paste landing after later keys. The clipboard then holds the pasted text, unless `restore_clipboard` is true, which puts the previous contents back `clipboard_settle_ms` after the last paste and answers `{clipboard_restored: true, …}`. Nothing says when the app read the clip, so a slow app can still paste the old text: raise the wait. Nor does anything say whether a paste landed: with no focused field, or a field that refuses paste, `type` still succeeds on both platforms (check the screen or the field). iOS restores only plain text: a pasteboard that held something else (an image) is left holding the old text or empty, and the answer says so (`not_restored`)
- `carplay`: the `off` that `shutdown` runs first also clears the shim for the next boot; a shutdown through `simctl` or Simulator.app keeps the CarPlay setup and still writes the report. `network_shape` `inject:"boot"`'s reboot, deleting a parked device and the desktop's Shut Down go through the same step. `on` can take over 30 s (two 12 s waits for CarPlayApp after the attach), so MCP runs it as a task
- `launch`: `restart` false brings a running app to the front (Android: `am start -S` otherwise); it returns the pid, and on
  Android the `activity` it started. On iOS `args` and `env` are passed to the app, `shaped` injects the network shaper; `malloc_stack_logging` sets `MallocStackLogging=1` for the stacks
  `mem_leaks` and `mem_history` read (on Android it sets `wrap.<package>` to `LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper` as root before `am start -S`, for `mem_leaks`' stacks, and puts the previous value back after, refusing to set anything when it can't read it; if simee is killed between setting and restoring, its value stays and the next plain `launch` clears it, so the original value is lost: see [Android memory tools](#android-memory-tools)); `ui_trace` inserts the SwiftUI tracer `ui_updates` asks for its counts
  ([UI updates on iOS](#ui-updates-on-ios)).
- `host`, the fuller account the table row used to carry: Host health, sampled without forking (`simee-host`): load averages and CPU count; memory pressure (macOS: the kernel's `kern.memorystatus_vm_pressure_level` and `kern.memorystatus_level`; Linux: MemAvailable and PSI, `psi` null when the kernel has it off) and swap; free disk on the data volume; thermal (macOS: `NSProcessInfo.thermalState`; Linux: thermal zones with trip margins, the cpufreq cap, Intel throttle counters; `available: false` and null fields when a host has none); power (source, battery charge, charging, time remaining, Low Power Mode or the ACPI platform profile, cpufreq governor; the macOS energy mode is unavailable because only `pmset` reads it); 1/5/15-minute averages from a 1 s ring (including samples spent in each thermal state and throttle events); the load trend; and a verdict (`admit`, `hold`, `backoff`) with `reason` (the deciding signal) and `reasons` (every signal, each prefixed `load:`, `memory:`, `thermal:` or `power:`). Thermal `serious` holds and `critical` backs off; on battery or Low Power Mode holds, and under 20% charge on battery backs off; thresholds (load 1.5 per CPU, 8 GiB hold, 4 GiB backoff) are spectra's, with memory judged by the kernel's level on macOS. A CLI call has one sample; a server (`simee serve`) keeps the history while something reads it: the sampler runs only while `host`, `devices_usage`, an admission check or the desktop's panel read it, and parks 60 s after the last read (an idle server samples nothing). A read on a parked sampler takes one sample at once (two, 250 ms apart, on a Linux host that counts throttle events, so a throttled host holds on its first check) and starts the history over, so the averages cover only the time since, and `history_note` says so (set while under 15 minutes of history; the verdict then rests on the newest sample and the kernel's own load average)
- `devices_usage`, the fuller account the table row used to carry: Which running devices load the host, from the same 1 s sampler as `host` and without forking (`simee-host`'s `usage`; one libproc pass over the process table per sample, about 0.7 ms with ~1300 host processes): each device's processes are an iOS simulator's `launchd_sim` tree (its UDID from the `launchd_bootstrap.plist` path), a simee `emu` started for an AVD with its children, or a stock emulator's `qemu-system-*` that names an AVD, runs from the SDK's `emulator/qemu/` or has an `emulator` launcher above it (with its children and launchers; a bare qemu from colima or lima is not a device). Each row has `id` (UDID or AVD name), `name`, `platform`, `form_factor`, `sub_platform`, `kind` (`simulator`, `emu`, `emulator`), `pid` (the root), `pids`, `cpu_pct` (percent of one core, `{"1s", "1m"}`, from cumulative CPU-time deltas: a call never sleeps to measure), `resident_bytes` (null for a simulator: RSS counts the shared dyld cache in every process, 43 to 47 GB for a 3 GB device, so it is left out of `host.devices_resident_bytes` too), `footprint_bytes` (Activity Monitor's Memory: compressed and swapped pages included; libproc has no per-process compressed size; an `emu` row counts its guest RAM once, since macOS counts a resident guest page for the host's mapping and again for the VM's: it is the footprint less `guest_ram_resident_bytes`, which emu's console `memory resident` measures, and `host.devices_footprint_bytes` follows; `guest_ram_resident_bytes` is null when unmeasured, and then `footprint_bytes` is as read; a simulator's is the sum of its processes' physical footprint, which adds up across devices; the clean file-backed pages they share (the dyld shared cache, about 0.25 GB saved across two devices) are not in it, and once the macOS sampler reads them (#1101: not yet, a seam) a row also has `private_bytes` and `shared_bytes`), `disk_read_bytes_per_s` and `disk_write_bytes_per_s`, `links` (the ids of the links the device is in, as `devices` lists them), and `energy_w` (watts from the kernel's per-process energy counter; null where it has none, and 0 in a macOS VM, whose counters stay at zero); rows are costliest first (1-minute CPU, then footprint). `simee` is simee's own processes (`simee` serve/CLI/MCP, `simee-desktop`, an `emu` that runs no AVD, and what they started that isn't a device); `host` has `cpus`, `cpu_pct` (busy, percent of one core), `memory_total_bytes`, the devices' totals and `devices_share_pct` / `simee_share_pct` of the busy CPU. A pid is one process only with its start time: a reused pid is a new process, and one that started since the last sample counts whole. An iOS row has `apps` (omitted when it has none, #666): the apps running on it, costliest first, each with the row's fields for the app's own processes (`id` is the bundle id, `pid` the app's, `cpu_pct`, `footprint_bytes`, `energy_w`); the device's totals still count them. An Android device has none here: reading its apps takes a guest call, so they are in the perf store only. A device younger than a minute is rated over its life; `window_s` says what the windows span. The first call after the sampler starts (a CLI call, the first read of a `simee serve`, or the first after it parked) waits for the second sample; macOS only (`available: false` elsewhere)
- `tooling_inventory`, the fuller account the table row used to carry: What the host's tools take, changing nothing (#859, #865, part of [#834](https://github.com/auto-mobile-oss/simee/issues/834)). Android first; Apple's tools follow. Items, each with `kind`, `id` (an SDK package path such as `system-images;android-36;google_apis;arm64-v8a`, an AVD's name, a golden's directory), `path`, `revision`, `bytes` (allocated, so a sparse image counts what it takes, but not de-duplicated across APFS clones: a golden and the AVDs cloned from it each count the shared blocks in full, so `bytes` and `totals` overstate what deleting frees; skipped with `sizes: false`), `last_used_unix`, `referenced_by` (`{kind, id, home}` of the AVDs and goldens that name it, and of running emulators whose AVD sits in no scanned home, as `running_avd`), `in_use` (a running emulator uses it, or for `platform_tools` an adb, server or client, runs from it, found by the executable's path, symlinks resolved (`proc_pidpath` on macOS, `/proc/<pid>/exe` on Linux; an adb server's argv[0] is the bare word `adb`); `null` when simee can't tell: the host's processes can't be listed, or an adb's path can't be read), `in_use_by` (adb serials, or the lock file held), `installed_by` (`sdkmanager` when the package has `package.xml`, `simee` when it has only the archive's `source.properties`) and `managed` (whether later `tooling_*` methods may change it). Kinds: `system_image`; `renderer` (each revision under `<sdk>/simee/renderer/`, with `loaded`; all count as in use while a simee emu runs, since emu doesn't yet record which it loaded); `sdk_emulator` (the SDK's own `emulator` package, with `loaded`: emu prefers its `lib64`; listed, never managed); `platform_tools`; `ffmpeg` (always one item, id `ffmpeg`: the host's own install that recordings are transcoded with, found at `SIMEE_FFMPEG` or on `PATH`; `found`, `usable`, `path`, `revision` (its version), `origin` (`env` or `path`) and `encoders` (`libvpx-vp9` and `audio`: `libopus`, else `opus`, else `null`); a missing or short one has a `note` with the host's install command, and recording works without it, kept as H.264; never managed, simee neither downloads nor updates it; it is the host's, so `platform: ios` lists it too, and `kind: ffmpeg` with `platform: ios` answers on any host); `downloads` (`<sdk>/.downloads`, with `entries` and `partial` archives); and in every known AVD home, `avd` (with `home` and `image`; the user's own, so never `managed`), `orphan_avd_dir` (a `.avd` directory no `.ini` points at, with `empty`) and `golden` (with `image` and `image_installed`; in use while its build lock is held; nothing marks a clone from it in progress, though the AVD being cloned into reads as in use). Known homes are this process's (`ANDROID_AVD_HOME` or the default) and those in the registry (`avd_homes`, each with `sources` and `exists`): `<state dir>/tooling/registry.json`, to which `create`, `clone` and `import` add the AVD home (or the iOS device set they named); the inventory only reads it. A registry file that doesn't parse is reported as `registry_note` and its homes aren't scanned; the next write keeps it as `registry.json.corrupt-<unix time>` before starting a new one (only a parse error does that: an I/O error is returned and the file is left alone), and any such kept files are listed in `registry_note` too, to merge back. A stock emulator 36.x writes no `pid_<pid>.ini` (37.x writes one only while its gRPC service runs, #927), so one running from a home no scan covers can't be seen: while a process named `qemu-system-*` or `emulator` runs that didn't advertise itself in a `pid_<pid>.ini` (simee's own emu, run as `emulator` through `scripts/sdk-shim.sh`, does), or where the host's processes can't be listed (Windows, no `ps`; `stock_emulators_running` is then `null`), a system image that would read idle reads `in_use: null` with a note. A cleanup must re-check for running emulators right before it deletes, never trust an earlier `in_use: false`. Also `sdk_root`, `renderer_lib64` (the `lib64` emu loads without a bad override), `renderer_override_error` (why `SIMEE_RENDERER` or `-renderer` is invalid, with the fix: unset it or point it at a valid renderer directory; `null` when there is no override or it is fine; emu refuses to boot with a bad one), `running`, `totals` per kind and `bytes` **Apple** (macOS only): with no `platform` the reply carries it as `apple` (or `apple.error`), with `platform: ios` it is the whole reply, and `platform: android` leaves it out; elsewhere `platform: ios` is an error. It runs read-only commands only: `xcrun simctl runtime list -j`, `simctl runtime match list -j` once with each installed Xcode's `DEVELOPER_DIR`, and `simctl list devices -j` in every known device set (the default `~/Library/Developer/CoreSimulator/Devices`, the process's or `SIMEE_IOS_DEVICE_SET`, the registry's `device_sets`, and Xcode's own `~/Library/Developer/XCTestDevices` and `~/Library/Developer/Xcode/UserData/Previews/Simulator Devices` when they exist, as sources `xctest` and `previews`; a set that doesn't exist isn't listed, since simctl would create it). Items: `xcode` (every `Xcode*.app` in `/Applications` and `~/Applications`, and simee's developer directory; `id` `Xcode 27.2.0 (27B52)`, `revision` its version, `build`, `selected` by `xcode-select`, `simee` when it is simee's developer directory (then `in_use`; otherwise `null`), and `sdks`: each SDK with its pairing `status`); `sim_runtime` (each runtime disk image: `id` the runtime identifier devices name, `revision` its build, `version`, `platform`, `image_id` (what `simctl runtime delete` takes), `state`, `devices` (how many devices in the known sets run it), `bytes` (simctl's `sizeBytes`), `referenced_by` its devices `{kind: sim_device, id, set}` and the SDKs paired with it `{kind: sdk, id, xcode}`, `in_use` while one of its devices is booted, `null` when a set couldn't be listed, `managed` when simctl may delete it); `sim_device` (`id` the UDID, `name`, `set`, `runtime`, `runtime_installed`, `device_type`, `state`, `bytes` (data and logs), `last_used_unix`, `in_use` when booted; the user's own, so never `managed`; `note` carries CoreSimulator's `availabilityError`). Also `device_sets` (`path`, `sources`, `exists`, `devices`, `booted`, `error`), `mismatches` (every SDK whose paired runtime isn't its own build: `status` `missing` when the build `simctl runtime match list` chose isn't installed, `substitute` when another installed build stands in; with `installed` builds of that OS, `reason`, and a `fix` simee doesn't run: `xcrun simctl runtime match set <sdk> <build>` when a runtime of the SDK's version is installed, else `xcodebuild -downloadPlatform`), `developer_dir` (`dir`, `source`, `reason`), `xcode_select`, `totals`, `bytes` and `errors`
- `tooling_check`, the fuller account the table row used to carry: Which installed Android packages have a newer revision in Google's SDK manifests (#860, part of [#834](https://github.com/auto-mobile-oss/simee/issues/834)): system images, `platform-tools` and simee's renderer (compared with the `emulator` package's newest revision; the SDK's own `emulator` package is sdkmanager's and isn't checked). Each item has `installed`, `status` (`update`, `up_to_date`, `ahead` or `unknown`), `channel` and `channel_from`, `newest` (`revision`, `channel`, `archive_bytes`), the `license` id, a `reason` when it can't say, and `pinned`. A package is compared with the newest revision in the channel it was installed from and the more conservative ones: simee records the channel in `.simee-install.json` inside a package it stages, and a package without that record (sdkmanager's, or older) follows `channel` (default `stable`). An install newer than anything in its channels is `ahead`, never an update to a lower revision. A package no cached or fetched manifest lists, or whose installed revision can't be read, is `unknown`, never up to date. It reads the manifest cache (a day) and fetches a manifest older than that, never an archive; `refresh` fetches them all again, `offline` reads the cache only and never touches the network. `manifests` give each source's cache age, `errors` what couldn't be read, `stale` and `stale_reason` that the answer rests on old or missing manifests. The result's updates are kept in `<state dir>/tooling/last-check.json` for the CLI's hint (`simee tooling list` prints a line to stderr when the last check found updates not pinned). `simee serve` (only it: not `simee mcp`, and not a server a test starts) starts one checker per process, which runs once a day from the manifest cache alone (`offline`, no network) and only reports (`SIMEE_TOOLING_CHECK=off` stops it). `simee tooling check` prints each package's channel and whether it came from the install record or `--channel`. The method can fetch, so MCP runs it as a task. It is read-only and open-world (it fetches Google's manifests). **Apple** (#865, macOS only; `apple` in the reply with no `platform`, the whole reply with `platform: ios`): `items` are each installed Xcode, against the newest release `xcodes list` names (a prerelease Xcode, one xcodes lists with a Beta, Release Candidate or GM Seed label or whose app name says beta, follows prereleases too, ranked by version, then Beta n, Release Candidate, GM Seed, release, so 27.3 Beta is an `update` to 27.3 Beta 2 and to the 27.3 release; `channel`), and per OS the newest installed runtime against the newest release `xcodes runtimes` names, each `update`, `up_to_date`, `ahead` (never a downgrade) or `unknown`, with `newest`, and for a runtime update a `fix` (`xcodebuild -downloadPlatform <OS>`). xcodes is asked only when it is installed and the call isn't `offline` (it fetches Apple's and xcodereleases.com's lists); otherwise every item is `unknown` with the reason in `note` (`brew install xcodes`). `matches` judges every SDK of every Xcode against the installed runtimes as `tooling_inventory`'s `mismatches` do (`match`, `substitute`, `missing`); `updates` and `mismatches` count updates and `missing` pairings; a `missing` pairing's `fix` names the general runtime of the SDK's version, never a device-specific one (`iOS-27-2-iPhone19-4`). With no `platform`, an Apple `kind` off macOS answers `apple.error`: "only on macOS". Apple's updates don't feed the CLI hint yet
- `tooling_policy`, the fuller account the table row used to carry: The approval policy for simee's tooling updates and cleanup (#863, part of [#834](https://github.com/auto-mobile-oss/simee/issues/834)), kept in `<state dir>/tooling.json`. Three action classes, each `ask` (a person says yes: the CLI prompt or `--yes`, the MCP confirmation, `confirm: true`; the default), `auto` (no prompt) or `never` (refused, with what would have happened). `auto` is conservative: it takes effect only for a package a **lock file** names at exactly the revision in question, so with no usable lock file (`<state dir>/tooling/simee-tooling.lock`, or the `lock` path) a class set to `auto` still asks, and `effective` says so. An `apply` is auto only while no device uses its target, or inside `window` (`HH:MM-HH:MM`, local time, may wrap midnight; `none` clears it); a `delete` only for what nothing references or uses and the lock doesn't name; a pinned package is never downloaded, applied or deleted, in any mode. The lock is JSON, `{"version": 1, "packages": [{"id", "revision", "sha1"?}]}` with exact revisions (no ranges, no `latest`) and the ids `tooling_inventory` reports for system images, `platform-tools` and `simee-renderer`; `snapshot_lock: true` writes one from what is installed and never overwrites an existing file, even one written between the check and the write (a lock records what the hosts agreed on); naming a `lock` that doesn't parse is refused. With no parameters it only reads: `policy`, `effective` (what each class does now), `lock` (`path`, `packages`, `error`, and `drift`: each locked package that is `missing`, `different` or `unknown` against what is installed, which `tooling_check` will report too), `pins`. A `tooling.json` that doesn't parse is reported as `state_error`, never overwritten, and everything asks. `lock` must be an absolute path (the CLI makes it one). The MCP server confirms every call that may loosen the policy (a class set to anything but `never`, a window other than `none`, a `lock`, `snapshot_lock`, and `tooling_pin` with `unpin`), and a read-only client can set nothing. `tooling_stage` and `tooling_apply` (#862) consult it; a download byte budget isn't built yet (a stage is refused only for lack of disk space), and delete rules by age come with `tooling_cleanup` (#864)
- `tooling_pin`, the fuller account the table row used to carry: Hold an installed package back from updates and cleanup (#863): a system image's id, `platform-tools` or `simee-renderer` (the renderer's package, not one revision). The SDK's own `emulator` package isn't managed, so isn't pinned. `unpin` releases it (also when it is no longer installed); with no `item` it lists the pins. Returns `pins`, and for a change `item`, `pinned` and `changed`
- `tooling_stage`, the fuller account the table row used to carry: Download, verify and unpack the newest revision of installed packages that `tooling_check` finds an update for (#862, part of [#834](https://github.com/auto-mobile-oss/simee/issues/834)), into `<sdk>/.downloads/staged/<package>/<revision>/`, on the SDK's own volume so the later switch is a rename; the installed package isn't touched. `items` names packages by the ids `tooling_inventory` gives (default: every one with an update); the SDK's own `emulator` package can't be named. Goes through the policy's `download` class: a pin or `never` refuses even with a yes, `ask` (the default) returns `needs_confirmation` and does nothing until the call repeats with `confirm: true` (the CLI prompt or `--yes`; MCP's confirmation, after which the tool runs with it set), `auto` runs only for a revision the lock file names. It refuses, with the numbers, when the SDK's volume lacks room: the archive, its unpacked copy (estimated at twice the archive; system images are mostly holes on disk) and 512 MiB of margin (`sim_core::tooling_apply::space_needed`). A complete stage of the same archive is reused and a partial download resumes. Result: `results`, one per package with `status` (`staged`, `needs_confirmation`, `refused`, `skipped`, `failed`, `canceled`) and `reason`; `needs_confirmation` at the top says whether anything waits for a yes. `simee-renderer` has no staged form (it keeps its revisions side by side): `tooling_apply` fetches it. A long call: progress per step, and a cancel kills the download in flight (the partial file stays). Open-world (it fetches Google's archives). With `platform: ios` (#867, macOS) it stages simulator runtimes instead: `items` names builds as `<os>:<build>` (`tvos:24K122`, `ios:24B8118`; ios, tvos, watchos, visionos), by default every SDK pairing `tooling_inventory {platform: ios}` reports `missing` whose fix is a download (one an installed runtime of the same version can serve is a `simctl runtime match set`, left to the user). Each is downloaded with `xcrun xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath <state dir>/apple-staged/<os>-<build>/` (no Apple ID needed), retried once with `-architectureVariant arm64` on Apple silicon, and a failure reports xcodebuild's own output and removes the partial directory; the finished stage keeps its `.dmg` and a `staged.json` manifest and is reused. The `download` class gates it (the policy id is the item, `tvos:24K122`, its revision the build) and the volume must hold the largest installed runtime of that OS (11 GB when none) and the margin (`sim_core::tooling_apply::runtime_space_needed`). Xcode itself is never staged: it needs an Apple ID, which simee never handles (`tooling_setup_plan` prints the `xcodes` command for a terminal)
- `tooling_apply`, the fuller account the table row used to carry: Switch staged packages in (#862): the installed copy moves to `<sdk>/simee/previous/<package>/` as the package's one rollback copy (kept until the next good apply of the package, or 7 days), the stage moves into place, both by rename with every move undone if one fails, and the switch is recorded in `<state dir>/tooling/history.jsonl` (`who`: `api`, or `policy` when `auto` ran it). `items` defaults to every staged package. Never a downgrade: a stage whose revision isn't newer than the installed one, or one that can't be compared, is `skipped` (`tooling_rollback` is the way back). Goes through the policy's `apply` class (a pin or `never` refuses; `auto` only while no device uses the target or inside the maintenance window, and only for a revision the lock names). A target a running device uses is `busy` with `in_use_by`, never touched, though a rename would let it succeed: a device that reboots mid-run must boot the image it booted before. `when: "idle"` waits instead, for up to `wait_secs` (default 3600, at most 86400), polling the inventory, and a cancel ends the wait; a person is asked before a wait starts, not after it. A target nothing can be said about (`in_use: null`, as `platform-tools`) is `unknown_use` for `when: "idle"` and switches under `now` once the policy or a person said yes. In-use is read right before the switch; a device that boots in the instant between that read and the rename isn't seen. Naming `simee-renderer` fetches the newest renderer revision and switches `current` in one step, through both the `download` and `apply` classes, any running emu counting as in use. Results say what a system image switch means: the AVDs on it keep their userdata and the next boot runs Android's post-upgrade work (its cost under emu is not yet measured), and the golden is rebuilt on the next `create`; the result's `golden` field (#869) lists the goldens of the replaced revision as `stale` and the `rebuild` command (`ANDROID_AVD_HOME=… ANDROID_SDK_ROOT=… emu -create-avd golden-rebuild-<hex> -sysdir <image path> -require-golden && … emu -delete-avd golden-rebuild-<hex>`, the AVD home and SDK the call used, a new name per call, and `-require-golden` failing the command when no golden is built: only `emu -create-avd` builds a golden, `simee create` writes the config and builds none, and a throwaway one touches no farm device; `null` when a golden of the installed revision exists, as after a rollback and re-apply), which apply doesn't run since it boots a device. `shape` says the command covers the default shape only (a golden keeps just a hash of its AVD's shape): a farm on another profile adds its own `-create-avd` flags. The build removes the stale goldens of the package when it publishes; `tooling_cleanup` offers a golden only once its image is gone. With `platform: ios` (#867, macOS) it adds staged runtimes (`items` as in `tooling_stage`, default every stage) with `xcrun simctl runtime add <dmg> --move`, through the `apply` class, after checking `/Library/Developer/CoreSimulator`'s volume holds the image and the margin. A booted device on an installed runtime of the same OS and version (any of that OS when the stage doesn't know its version) makes it `busy`, as Android's in-use rule does, and `when: "idle"` waits; the add never removes an installed runtime, so there is no rollback copy and `tooling_rollback` refuses iOS (`tooling_cleanup {platform: ios}` deletes a runtime nothing uses). A build already installed is `skipped`. Then it runs `simctl runtime dyld_shared_cache update <runtime id>` for the new runtime (`prewarm` in the result: `done`, `failed`, `canceled`, or `skipped` with `prewarm: false` or when simctl doesn't list the runtime yet), so its first boot doesn't build the cache (the time it saves is not yet measured); its failure leaves the add in place. An SDK made with the new build that an earlier `simctl runtime match set` still pairs with another runtime comes back under `match` (`status: not_run`, `pairings` with `sdk`, `xcode`, `uses` and the `fix`, `xcrun simctl runtime match set <sdk> <build>`): simee doesn't run it, since the pairing is CoreSimulator's setting for Xcode and every other tool. `tooling_cleanup`'s runtime delete lists the runtimes and every known device set again right before `simctl runtime delete` and refuses while a device on that runtime is booted or a set can't be listed, since simctl would shut those devices down
- `tooling_rollback`, the fuller account the table row used to carry: Restore a package's rollback copy (#862): the replaced revision comes back, the installed one becomes the rollback copy in turn (so a rollback can be undone), recorded in the history. The same `apply` class, pin, in-use and `when: "idle"` rules as `tooling_apply`; `auto` runs it only when the lock names the revision restored. `simee-renderer` repoints the renderer's `current` at its rollback copy. `no_rollback_copy` when nothing was replaced, or the copy is past its 7 days: it is then refused (`aged_out`) and pruned, even if no prune has run since. Open-world is `tooling_stage` and `tooling_apply` (naming the renderer fetches its archive)
- `tooling_cleanup`, the fuller account the table row used to carry: Clean up the SDK in two steps (#864, part of [#834](https://github.com/auto-mobile-oss/simee/issues/834); iOS: `platform: ios`, below). The default is a **dry run**: it returns the plan and deletes nothing. `candidates` (least destructive first): `partial_download`s and unapplied `staged` packages older than `older_than_days` (default 14), `previous` rollback copies past their 7 days, empty `orphan_avd_dir`s, `golden`s whose image isn't installed, `renderer` revisions retention lets go of (`emu_sdk::renderer::expired`: never the current one or its rollback copy), and `system_image`s no AVD or golden in any scanned home references; each with `path`, `bytes`, `reason`. `kept` lists the rest and why (in use, `in_use` unknown, referenced by an AVD or golden, pinned, named by the lock file, the current renderer); the SDK's `emulator` and `platform-tools` are never offered. `compact: true` adds a compaction per idle image: the zero runs (at least 64 KiB) of its `*.img` files are punched out, the contents stay byte-identical, and `compactable_bytes` estimates what comes back (the dry run reads every image once). `include_devices: true` adds the user's AVDs (size, `last_used_unix`) and orphan directories with files in them, as `device: true` candidates. `plan_token` is a hash of the options and of each candidate's step, kind, id and path (not sizes or ages). **Running it** takes `dry_run: false` and that token: the call runs the candidates of that reviewed plan, which the dry run saved under `<state dir>/tooling/plans/` (the last 16, a day), never one that appeared since (`new_since_plan` lists them) and never more than was reviewed; a reviewed candidate a fresh plan no longer offers and that still exists (a partial download that resumed, a stage replaced, a golden whose image came back) is `skipped` as changed since the plan. What an earlier call of the same run already did (an `auto` class runs without asking, then the call repeats with `confirm: true`) is `already_done`, not a changed plan. A token that isn't saved any more and no fresh plan hashes to, or different options, run nothing and return the new plan with `status: replanned`; without a token it is an error. A run executes every candidate but the devices, or those in `only` (ids or paths from the plan; a name not in the plan is an error). Devices are never run by default: `devices` names the AVDs to delete, by name or by path (each is its own confirmation; a name two AVD homes share is an error, name the path), `all_devices` deletes every device the plan lists and also needs `confirm_all_devices: true`. Each candidate is checked again right before it is touched: an image or device whose `in_use` isn't `false` is `busy` or `unknown_use`, an image an AVD references now is `skipped`, a pin or lock entry `refused`, a stage, rollback copy, system image, renderer or compaction whose package lock is held by a stage, apply or rollback `busy`; its path must be a plain (non-symlink) entry inside the directory its kind lives in. Then the policy: `delete` class for deletions (`ask` needs `confirm: true`, which the CLI prompt or `--yes` and the MCP confirmation supply; `auto` only for what nothing references or uses and the lock doesn't name, never for a device), `apply` class for a compaction. Result: `results` per candidate with `status` (`deleted`, `compacted`, `needs_confirmation`, `refused`, `busy`, `unknown_use`, `skipped`, `gone`, `already_done`, `failed`, `canceled`), `done`, `freed_bytes`. An AVD is deleted the way `delete` does it (refused while a device runs it). The MCP server asks before any call with `dry_run: false`; a plan is a read-only call. **iOS** (`platform: ios`, macOS only): the same plan and run over Apple's inventory (`tooling_inventory {platform: ios}`): `sim_cache` candidates, one per device that isn't running (a booted or unknown one is kept), empty `Library/Caches` and `tmp` in each of the device's app, plugin and app-group containers (the directories stay; documents, preferences and everything else do too; symlinks are never followed), status `cleared`; and `sim_runtime` candidates, a runtime disk image (`path` is its image id) that no device in any listed set runs, no installed Xcode's SDK is paired with (`simctl runtime match list`) and that `simctl` calls deletable, removed with `simctl runtime delete`. Anything the inventory can't settle (a device set that couldn't be listed, a pairing that couldn't be read, no Xcode installed) is kept with the reason. Before each candidate the inventory is read again (a device that booted is `busy`, a runtime a device now uses `skipped`), then the policy's `delete` class. `older_than_days` keeps what was used more recently; the Android-only options are refused. The token binds the platform.
- `admission_check`, the fuller account the table row used to carry: Whether the host can take `count` more devices of a platform and form factor now: each one's predicted cost while booting and idle (CPU % of a core and memory: docs/benchmarks.md's numbers until this process has seen idle devices of the kind running, then this host's), what they would do to memory used and the 1-minute load, and an admit/hold/backoff verdict (on an idle sampler the check takes one sample, or two 250 ms apart where Linux counts throttle events, and judges that with the kernel's own load average; `host_basis` says so) (the `host` verdict, which still applies, and the prediction: hold at 85% memory used or the host's load limit, back off at 95%) with every reason and how many of them are admissible now. `boot`, `boot_many`, `create` and `clone` return the same as `admission`. See [Admission](#admission)
- `farm_status`, the fuller account the table row used to carry: The farm on this host, shared by every simee process of this user (#207): `ceiling` (null: none), `running` and `devices` (every simulator and emulator running, as `devices_usage` labels them, with `cpu_pct` and `footprint_bytes`), `queue` (the boots waiting with admission wait, in order: `position`, `pid`, `method`, `subject`, `devices`, `state` `waiting` or `booting`, `waited_s`, `booting_s`), `headroom` (per platform: how many more phones the host admits now, booting one at a time, ceiling included, and the verdict and reasons for one more), `dir` and `recordings` (what `recordings/` takes: `bytes`, `kept_bytes`, `quota`, and the `backlog` waiting for the transcode with its `ceiling`; null when unreadable). See [Admission](#admission)
- `farm_ceiling`, the fuller account the table row used to carry: Read or set the farm's ceiling: at most `ceiling` devices running on this host, for every simee process of this user (0 clears it; none by default, and then admission is unchanged). Every admission applies it: a boot past it is held with a `ceiling:` reason (wait waits, refuse fails, ignore reports). Returns `ceiling`
- `profile`, the fuller account the table row used to carry: Turn a named set of daemons off on a booted device (iOS: disabled in its launchd database and stopped; Android: packages disabled for user 0, `pm disable-user`; both stay off across reboots), or with undo back on (iOS: from the next boot, except the jobs another applied profile holds or that were disabled before, returned as `kept`; a shut-down device's `create` preset is undone in its overrides file; Android: at once); returns how many changed, those that failed and those that weren't loaded (Android: not on this image); Android returns once the guest has written the package state, about 10 s after the change (`persist` is `deadline` or `blind` when that wasn't verified). Android's slim: Device Health Services, Digital Wellbeing, Data Restore Tool, Google Partner Setup (saves CPU after a boot, not settle time). iOS's automobile: what AutoMobile turns off in every simulator it creates (PosterBoard, chronod, liveactivitiesd)
- `rename`, the fuller account the table row used to carry: Rename a device, running or not (iOS: `simctl rename`; Android: the AVD's display name, its id staying). The name is trimmed, at most 100 characters, with no control, format or invisible character (a zero-width space, a bidi override), not `booted` or a UDID's shape or any device's id (either platform), and unique among the platform's devices ignoring case. Returns `{device, name, previous}` (`note` when an Android device was running)
- `frames`, the fuller account the table row used to carry: The always-on frame monitor (#665), host-side: nothing runs in the device. fps (frames presented in the last second), and over the last window_s (at most 10): frames, interval_p50_ms, interval_p95_ms and interval_p99_ms (frame intervals within animations), long (frames over 1.5 vsync intervals while the screen kept changing: an interval of at most 1 s between two of at most 50 ms; a still screen's lone frames, a blinking caret, are idle), idle_s, idle (no animation in the last second: nothing presented, or only slow ticks) and jank (none; some: 1 or more long frames; bad: 5 or more, the framerate HUD's colors), with vsync_hz, total, since_s and source. Android: every frame the guest posts, stamped on the host by emu and read over its console (`frames stats [window_s]`; simee's emu only). iOS: the framebuffer's frame callback, monitored in this process from the first call for the device (which waits 1 s for frames to count) while it stays booted; on iOS 26.5 the callback ticks 10 times a second on a still screen, so a still screen there reads about 10 fps but idle, with no long frames. Android's console clamps a window over 10 s to 10 s (`window_s` in the answer says what it covered). iOS vsync is taken as 60 Hz
- `frame_stats`, the fuller account the table row used to carry: An app's own frame report (#665 Tier B), read only when asked. Android: at most every 5 s per app (calls within that share the last read; age_ms says how old it is): `dumpsys gfxinfo` for the foreground app or bundle_id: total_frames, janky_frames, janky_pct, p50/p90/p95/p99_ms, missed_vsync, high_input_latency, slow_ui_thread, slow_bitmap_uploads, slow_draw_commands, deadline_missed, since the app's stats were last reset (percentiles and janky_pct are null when no frame was drawn since; `reset: true` zeroes the stats after the read, bypassing the 5 s share). iOS (#676): Core Animation `Commit` signposts from one in-device `log stream --signpost`, for `bundle_id` or `pid` (no foreground default); the same fields except `high_input_latency`, `slow_bitmap_uploads`, `slow_draw_commands` and `deadline_missed`, which are absent and named with their reasons in `unavailable`, plus `hitch_ms`, `worst_ms`, `idle_gaps`, `covered_s` and `streaming_s`; `window_s` (10 s by default) and `refresh_hz` (60 by default); no `reset`. docs/research/ios-app-frames.md
- `record_start`, the fuller account the table row used to carry: Record the screen into `recordings/<device>/<id>/` (under the perf store's directory), `video` being {fps?(30), max_size?(1280; 0: full size), bitrate?(2500000), transcode?(`size`|`fast`|`off`)}: H.264 in 2 s fMP4 segments (`video/init.mp4`, `seg-N.m4s`, `index.jsonl`) with a manifest kept current while it runs. A recording shares the device's one encode with any stream (and other recordings) in this process: it takes the encoder's fps and max_size unless `video` asks for others, which is refused (stop what uses it, or record at what is in force). Returns once the first init segment is written: id, lease_token, state, shared_encoder, fps and max_size in force. lease_s (default 120; 0: none) is how long it lives without record_status {id, lease_token}, the only call that renews it; keep (default true) pins it against pruning; logs (default true) reads the device's log sources into `logs/<source>.jsonl` on the recording clock (Android: `adb logcat` stamped on the guest's monotonic clock, mapped through an adb clock pair read at start and checked again at stop; iOS: `log stream --style ndjson`). audio (default false) records the device's audio output into `audio/` (s16le PCM segments placed by the host time of their first sample, gaps left as gaps; the transcode muxes them into the WebM as Opus), beside any audio_capture_start: iOS through a process tap of its own, macOS 14.2 or later, as the audio tools; Android through a hold on emu's audio tee (simee's emu only), each buffer stamped with the host time the sound card plays it. Living in the device's recorder owner process (the one that started the first take: `simee serve`, the desktop, the CLI, `simee mcp`; other processes' calls go to it); ended with record_stop, its lease or its owner's exit. Encoded on macOS by VideoToolbox (iOS and Android devices) and on Linux by OpenH264 in a build with `--features openh264` (Android devices only)
- `recording_frame`, the fuller account the table row used to carry: The screen at a time in a recording, as screenshot returns it (written to path, else base64 in `png`; MCP offers no `path` and returns an image block), with `t_ns` of the frame actually shown: the last one at or before the time (the first for an earlier time, the last for a later one), `requested_t_ns` and `source` (segments or webm). H.264 segments decode with OpenH264 (a Linux build with the openh264 feature) or the host's ffmpeg; a WebM needs the host's ffmpeg; without one the answer is `unsupported` and says what to install. The last 8 decoded frames are kept in this process
- `perf_series`, the fuller account the table row used to carry: A device's recorded metrics over `[from, to]` (Unix ms; default the last `last_s`, 900, seconds to now) at `step_s` seconds a point (default: about 600 points), from the tier that step picks, and the records that overlap the window. With `app` (a bundle id or package), each metric is that app's series (`cpu.pct`, `mem.footprint`, `energy.w`; the sampler's, see "Performance store"). See "Performance store"
- `perf_metrics`, the fuller account the table row used to carry: Each device's recorded metrics (or one device's), with what each tier holds (`from`, `to`, `points`), its record count, the store's root and the retention
- `perf_records`, the fuller account the table row used to carry: Performance records, oldest first: each manifest with its `dir` and `artifact` paths; `from`/`to` keep records overlapping that window
- `perf_record`, the fuller account the table row used to carry: One record's manifest, `dir` and `artifact`
- `perf_record_open`, the fuller account the table row used to carry: Open a record's artifact on the host that runs the call: Instruments, Xcode or Android Studio by `open_with`, the Perfetto UI with the trace revealed beside it (the UI can't be handed a local file), else the host's default app; returns the commands run
- `perf_record_delete`, the fuller account the table row used to carry: Delete a record's directory and its index entry; returns `deleted` and `bytes`
- `perf_check`, the fuller account the table row used to carry: Hold a window (default the last 900 s) of a device's recorded metrics to a budget (TOML or JSON: inline, a list of rules, or a `.toml`/`.json` path the server reads) and/or a saved baseline (alone, it checks each metric's p50 within `tolerance`, default 0.1, of the baseline's). Returns each rule's `value`, `limit`, `baseline`, `delta`, `delta_pct`, `noise`, `score` and `verdict` (`pass`, `warn`, `fail`, `not_evaluated` with a `reason`), `counts`, and an overall `verdict` and `passed`; a failed check is kept as a `budget_breach` record over the window (`record`). See "Budgets and regression checks"
- `perf_baseline`, the fuller account the table row used to carry: Save a window's statistics per metric (every metric recorded, or `metrics`), with each level's noise, whether they are exact and the host's load, as baseline `name` of the device; with `weight` in (0, 1] folds the window into an unexpired one, and without it refuses to replace one unless `replace: true`; trusted for `ttl_d` days. Returns the baseline, `merged` and `replaced`
- `perf_baselines`, the fuller account the table row used to carry: Saved baselines (one device's): name, window, `created`, `updated`, `expires`, `expired`, `runs`, metric names; with `device` and `name`, that baseline with every statistic
- `perf_retention`, the fuller account the table row used to carry: How long each tier and the records are kept; any parameter sets it (saved in `retention.json`) and deletes what is now too old or over `records_gb` (`records_gb: 0` deletes every record, and no record can be added), returning `pruned`
- `launch`, the fuller account the table row used to carry: Launch an app (iOS: args, env, shaped, ui_trace); malloc_stack_logging: mem_leaks stacks (Android: root); restart (default true) first terminates a running app, false fronts it; returns pid (Android: and the `activity`)
- `mem_leaks`, the fuller account the table row used to carry: Leaked memory of a running app (iOS: the host's `leaks`; Android: libmemunreachable's scan, debuggable or shell-profileable apps, at most the 100 largest leaks, timeout_s ignored): totals, and the leaks grouped by type and allocation stack, most bytes first, each with its instances and stack (innermost frame first; launch with malloc_stack_logging for stacks). raw adds the report as printed. See [Memory tools](#memory-tools-mem_)
- `prefs_batch`, the fuller account the table row used to carry: Set and remove several keys of one store, all or nothing: every op is checked first (each key once), then the store is written once or not at all (iOS: a batch refused up front changes nothing, but cfprefsd applies an accepted one key by key, so a reader at that moment can see part of it; if the final synchronize fails after the keys were handed over, the error names them and says some may already be live in the running app)
- `network_har`, the fuller account the table row used to carry: Write the device's proxy log to path as a HAR 1.2 file (mode 0600; Windows has no modes) a browser's network panel imports: one entry per request network_inspect decoded, tunnels left out and counted. Bodies only with bodies: true and credential headers and secret query values as sent only with reveal: true (in MCP either is confirmed, and refused to a read-only client). Returns entries, bytes and what the log (500 flows, 64 MiB of bodies and headers) had already dropped (flows_dropped, bodies_dropped, headers_dropped), which the file's log.comment says too
- `stylus`, the fuller account the table row used to carry: A stylus on the touch screen at the screenshot's pixels. Android: what the stock emulator's gRPC pen events send: hover over it, touch, move, lift or leave, with the barrel button or the eraser end; or draw a stroke. iPad: the Apple Pencil (UITouch type .pencil): tap (hold_ms?), down, move, up or a stroke; hover, leave, pressure, button and eraser are refused with the reason (the simulator's touch screen has none)
- `pointer`, the fuller account the table row used to carry: The iPad's pointer (a mouse, as Simulator.app's pointer capture connects): move it to the screenshot's pixels and hover there, click, press or release a button there, or drag to to_x, to_y. Exact on iOS 26.5, within ~20 pt on 27.2. A button held by `down` keeps the pointer's place for the next calls on a server (`simee serve`, or `simee mcp`) until a reboot. A process moves on from where it left the pointer only while no other simee process (the desktop, another server, a CLI call, a `scroll` on an iPad) has moved it since: each writes its mark in `<device data>/simee/pointer-mark` before it moves the pointer and holds the lock of `pointer-mark.lock` beside it until its call ends (two files: a Windows lock is mandatory, so a locked mark couldn't be read), and a process that finds another's mark homes first (about 1.4 s). A server holding a button (`down`) says so in its mark and keeps that lock until it lets go (`up`, a failed call, a reboot, `shutdown`, `erase`, `delete`, its idle worker letting go after five minutes, or its exit), so no other process homes through the held button, which would drag: their `scroll` drags with touches instead and their `pointer` is refused at once; a `click` or a drag only makes them wait the few milliseconds it takes, as a move does. A process that let go of the lock with a button down (it exited or crashed holding one or mid-click, or a call failed) leaves the next call, from any process, to let go of the buttons before homing (#2192). Refused: `down` without one (a CLI call's process ends with the call: use `click` or a drag), `up` with nothing held, and `move`/`up` after a failed call lost the held button (`click`, `down` or a drag lets go and starts over)

## Trusted certificate authorities (`certs`, `cert_install`, `cert_remove`)

`certs {device}` (#685) lists the CAs a device trusts, each marked `store: "system"` (the image's
or runtime's own, and on Android what simee added over them) or `"user"`, with its SHA-256,
subject, issuer and expiry, `removable` (it was added to the device) and `simee` (a simee
inspection CA). `inspection_ca.present` says whether this host's simee CA is in the device's stores; on
Android, where a store is trust, `inspection_ca.trusted` is the same. iOS keeps trust settings per
root that simee doesn't read, so there `trusted` is null and a listed root is in the trust store,
not necessarily trusted for TLS.
`cert_install {device, pem, scope?}` adds a CA (PEM, or base64 DER; a certificate that isn't a CA
is refused); `cert_remove {device, fingerprint}` takes away one that was added, by its SHA-256 in
any spelling. A CA the image or runtime ships is listed and never removed.

| | iOS | Android |
| --- | --- | --- |
| System CAs | the runtime's `Certificates.bundle/certsTable.data`, read-only | the store apps read: Conscrypt's APEX store on Android 14+, `/system/etc/security/cacerts` before and on 14+ when `dalvik.vm.extra-opts` sets `-Dsystem.certs.enabled=true` (a CA declared through the image, listed with `declared: true`; a note names a declaration the guest hasn't booted with yet); readable without root |
| Added CAs | rows of the device's `TrustStore.sqlite3` | `scope: system` (the default): a tmpfs over the system store, bind-mounted over the APEX store in zygote's and every app's mount namespace on 14+, gone at reboot; `scope: user`: `/data/misc/user/0/cacerts-added` |
| Install | `simctl keychain add-root-cert` (device booted) | as root (`su`, a google_apis image) |
| Remove | the `tsettings` row deleted, trustd restarted (`simctl keychain` can't remove one) | the file deleted; simee's tmpfs and its binds go with the last CA simee added, and another tool's mount over a store stays (the answer's `note` says so); when another mount covers one of simee's (over either store, in any namespace) the removal is refused before anything changes, so the CA stays listed and a retry once that mount goes removes it |

**Why Android's default is the system store.** Apps targeting API 24 and later trust user CAs only
when their network security config says `<certificates src="user"/>`, so a CA meant for every
app (a proxy's, simee's own) goes in the system store. Changing it needs root, so a google_play
image (no `su`) lists its system CAs but takes no CA. HTTPS inspection uses the same tmpfs:
simee lists the names it added in `/data/local/tmp/simee-ca.added`, so turning inspection off
removes only its own CA and leaves one `cert_install` added.
The list is stamped with the guest's `/proc/sys/kernel/random/boot_id` (as is the inspection
record). A reboot drops the tmpfs but not the list, so a list or record from an earlier boot is
stale: simee clears it and unmounts nothing, because a tmpfs over the store now is another tool's.
The user store survives a reboot and is still cleaned by its SHA-checked removal.

## HTTPS inspection (`network_inspect`)

`network_inspect {device, on: true}` (#182) makes the device's proxy decrypt its HTTPS, so
`network_flows` lists each request with its status, URL, headers and bodies; `on: false` undoes it.
It is off by default and per device, on iOS and Android alike. It needs the `inspect`
feature, which is on in the default build of the CLI, the MCP server and the desktop (#714): it
uses rustls and rcgen on the aws-lc-rs provider, the same crypto as `simee mcp --http`'s TLS, and
builds aws-lc's C (a C compiler, plus cmake or NASM on some targets). A build with
`--no-default-features` (what the Linux cross-clippy from macOS runs, having no cross C compiler)
answers `network_inspect {on: true}` with that.

**The CA.** One per host install, made on first use in simee's state directory (`inspect/` under
`$SIMEE_STATE_DIR`, `~/Library/Application Support/simee` on macOS, `~/.local/state/simee`
elsewhere): `ca.pem` and `ca.key`, the key mode 0600 in a 0700 directory (a key file others can
read is refused). It is an ECDSA P-256 CA named `simee inspection CA <id>`, valid 397 days and
made again on its first use in its last 30 (a long-running process reloads it then too), so a
leaked key is good for about 13 months at most. Every simee process reads and makes it under an
exclusive lock (`inspect/ca.lock`), each file is written to a temporary name of its own and renamed
into place, and a pair whose key isn't the certificate's is replaced, so two processes starting at
once share one CA. The key never leaves the host and is never logged or returned: results carry
the certificate's subject, SHA-256, expiry and file. Each host the device asks for gets a leaf
certificate signed by it (397 days, the most Apple's clients accept, and never past the CA's
expiry), made once and cached.

**The record, and cleaning up after a crash.** Before a device is changed, `network_inspect` writes
`inspect/devices/<device>.json`: the SHA-256 of the certificate it gives the device (read back from
the very file `simctl` installs, or the text Android's store gets: the CA this process signs with),
the Android store files inspection writes (system and user store, each only when that store didn't
already hold the CA), the proxy port and setting, and the process's pid. Off and `network_clear`
undo what it says from any simee process, a build without `inspect` included: every recorded CA
leaves the device's trust store (on Android, each recorded file while it still holds a simee CA, so
a CA `cert_install` or a person put there stays), Android's bind mounts and global
`http_proxy` go, and an iOS proxy setting inspection made is cleared even though this process
never held that proxy. The record goes once all of it is undone; what failed stays recorded.
`network_state` reports a record whose process has exited as `stale` (with `trusted`: whether the
device's store still has one of its CAs; on Android the system store or the user store, which a
reboot doesn't clear) and one held by another live simee process as
`inspected_by: <pid>`. A pid alone isn't trusted: the record also holds the process's start time,
so a reused pid reads as stale. The start times may differ by up to 10 seconds (a clock step
moves what `ps` derives them from) and still be one process. Off clears an Android guest proxy only when it still reads as the
one the record (or this process) set, so a person's own proxy at `10.0.2.2:8888` stays, and
`network_clear` with no record leaves it. The desktop offers **Clean up** for a stale record.

**The host's view.** `inspect_ca` names no device: it reads `inspect/ca.pem` and every record,
and answers the CA (its label, subject, SHA-256, dates and file; `null` before the first
`network_inspect {on: true}`, as it never makes one) and one row per recorded device: its
platform and id, the proxy port it was pointed at, whether the simee process that turned
inspection on still runs (`inspecting`; `false` is a leftover to clean up), and whether it was
given the current CA or only an older one (`current`). The desktop's Settings window shows it on
its Network page (docs/desktop.md "Settings window").

**What the device trusts, and only while inspection is on.**

- **iOS:** the CA as a trusted root through `simctl keychain <udid> add-root-cert` (in the device's
  own set; the device must be booted). Off deletes its row from the device's trust store
  (`TrustStore.sqlite3`, which `simctl` can't remove from) and restarts the device's trustd. The
  device's proxy is the shaping proxy (`configd_sim`), started for inspection if shaping hadn't
  started it, and stopped again on off; shaping keeps applying.
- **Android** (#873; `docs/research/ca-trust.md`): no client reads every store, so the CA goes in
  each one the guest's API level has (`sim_core::ca_trust::android_plan`), as root (`su`, which
  google_apis images have). Apps targeting API 24 and later ignore user CAs, so the system store:
  a tmpfs over `/system/etc/security/cacerts` holding the image's CAs and simee's
  (`<subject_hash_old>.<n>`), and on Android 14 and later that store bind-mounted over Conscrypt's
  `/apex/com.android.conscrypt/cacerts` in zygote's and each app's mount namespace. Chrome reads
  neither (since Chrome 115 it verifies against the Chrome Root Store plus the user store's roots),
  so the CA also goes in user 0's store, `/data/misc/user/0/cacerts-added/<subject_hash_old>.<n>`,
  and `android.security.action.TRUST_STORE_CHANGED` tells a running Chrome to read it again. Each
  file takes a name no other CA in that store has, and a store that already holds the CA (from
  `cert_install`, or Settings) isn't written: the record lists only inspection's files, and off
  removes only those. The answer's `trust` names the stores. The image's disks don't change.
  A Play Store image has no root, and `network_inspect {on: true}` is refused with what to do instead,
  unless `trust: "manual"` (refused on an image with a root shell: "this image has a root shell; simee
  installs the CA itself; omit trust"): then the CA is left at `/sdcard/Download/simee-inspection-ca.crt`,
  inspection turns on, and `trust_note` (in the answer and in `network_state` while on) says how to
  install it from Settings (Chrome trusts it then; other apps only if their network security config
  trusts user CAs). Turn inspection off and on after installing: a host that refused the CA is
  tunneled undecrypted until then. Off removes only that file, answers `ca_removed: false` and
  says in `note` that a CA installed from Settings stays trusted until the person removes it
  (Trusted credentials > User). The guest's global HTTP proxy (`settings put global http_proxy`)
  points at a proxy on the host's loopback that the guest reaches at 10.0.2.2. That proxy doesn't
  shape: the emulator's NAT still does (`network_shape`). Off clears the guest's proxy, unmounts the
  stores once simee added nothing else to them, deletes inspection's user-store file and stops the
  proxy. A guest reboot drops the system and APEX stores (its proxy setting and the user-store file
  stay): call `network_inspect {on: true}` again after one.
- **Android on emu, through the image** (#713, `docs/research/ca-system-image.md`): emu owns the
  guest's disks, so it can give a Play Store image the CA without root, on every boot. simee
  declares the CA in `<avd>/simee/system-ca/<sha256>.pem`. At each boot, a guest reboot included,
  emu adds it to the system store of its in-memory copy of the system partition, which is ext4 on
  `google_apis` images and EROFS on Play Store images from API 34 (#2279: new blocks go in the
  zeros between the partition's AVB vbmeta and its footer). On API 34 and
  later it also adds an init script that sets `-Dsystem.certs.enabled=true`, so Conscrypt reads
  that store instead of the APEX store. That replaces the device's trust store, it doesn't add to
  it: on `google_play` images Play system updates keep the APEX store current, so while the CA is
  declared, CAs Google has since distrusted are trusted again and newer ones are missing. It turns dm-verity off in that copy's vbmeta and reports
  the boot as unlocked (`verifiedbootstate orange`). Nothing on disk changes, neither the SDK's
  image nor the stock emulator's files. Taking the declaration back makes the next boot the
  image's own. The CA is trusted from the guest's next boot. `network_inspect` plans the patch
  before it declares anything, and refuses an image that can't take it (software mode's x86_64
  images, a filesystem with no room), naming `trust: "manual"`. Checked on an API 36
  `google_apis_playstore` AVD (user build, no root): after `on` and a guest reboot, a stock app's
  `HttpsURLConnection` request to `https://example.com/` is decrypted (`inspect: "decrypted"`,
  status 200), still after a second reboot, and the CA is gone after `off` and a reboot. Google
  Play services' own connections to some Google hosts refuse the CA (they pin), and Chrome, which
  reads only the user store, isn't covered.
- An app already running may keep the trust it loaded until it restarts.

**What is decrypted.** Every `CONNECT` tunnel through the proxy while it is on, with this order of
fallbacks, none of which weakens what the device checks:

1. Traffic that isn't TLS, or a TLS hello whose ALPN isn't HTTP (`h2`, `http/1.1`), passes
   through as it is (`inspect: "passthrough"`, `inspect_note` says why).
2. simee connects to the origin itself, offering the device's ALPNs and checking the origin's
   certificate against the Mozilla roots. When that fails (a private CA, an expired certificate),
   the tunnel passes through untouched, so the device sees the origin's real certificate and
   decides for itself.
3. The device gets simee's leaf and the origin's ALPN choice. When it refuses the certificate
   with a TLS alert (a pinned host), or three connections in 60 s close within 2 s of the
   handshake with no request and no request is decrypted in between (OkHttp's pinner checks after
   the handshake and closes), the flow is `inspect: "pinned"` and that host's tunnels pass through
   from then on (`network_state` lists it under `pinned`). The app's first connections fail; its
   retry goes through. One early close alone, or one followed by a request, pins nothing (a
   browser's speculative preconnect closes like that).
4. Otherwise each HTTP/1.1 request (keep-alive and pipelined ones each their own) or HTTP/2
   stream is a flow of its own, `inspect: "decrypted"`, shaped as the tunnel was. Plain HTTP
   requests through the proxy are logged the same way while inspection is on (`inspect: "plain"`).

**What simee's check of the origin doesn't cover.** simee checks the origin's chain and name with
rustls against the Mozilla roots (`webpki-roots`), and an origin that fails passes through
untouched (it fails open, to the device's own check). It doesn't check what a device would beyond
that: revocation (OCSP, CRLs), Certificate Transparency (Apple's clients require SCTs), roots Apple
distrusts but Mozilla doesn't, or the app's own pins until the app refuses simee's certificate
(then the host is `pinned` and passes through). So an origin iOS would reject for missing SCTs or
an Apple-only distrust, which Mozilla's roots accept, is re-signed by simee and accepted by the
device while inspection is on. That is inherent to inspecting: test those failures with it off.

**Turning it off ends decryption.** Off (and `network_clear`, and a proxy that stops) closes every
connection being decrypted or watched, an HTTP/2 session however long-lived included: the app
reconnects, through a plain tunnel once inspection is off. Nothing of those connections is logged
after the change, and the bodies already logged are dropped.

**Flows.** `network_flows` keeps its fields (`started`, `started_ms`, `seq`, `proxy_id`, `method`, `host`,
`port`, `outcome`, bytes each way, `millis`) and adds, only where they are known: `status`,
`scheme`, `path`, `url`, `protocol` (`http/1.1`, `h2`), `request_headers` and `response_headers`
(`[name, value]` pairs in order; HTTP/2's pseudo-headers are the method, path and status),
`request_body_size` and `response_body_size`, `content_type`, `ttfb_ms` (to the response head),
`inspect` and `inspect_note`. On iOS each flow also carries `client_port` (the app's own end of its connection to the proxy) and, when known, `pid` and `process`. The proxy keeps a table of its open connections by client port; each `network_flows` joins the unnamed ones to the device's open TCP `connections` (the socket whose local port is that port and whose remote is the proxy), while the tunnel is still open, and the flow copies the owner from its connection when it is logged, so recordings and HAR exports (`_simee.process`) carry it too. A connection that opened and closed between two listings is never named, and a client port shared by sockets of two processes isn't guessed. A reader that predates them, or a proxy with inspection off, sees
none of them. `since: <seq>` lists only newer flows.

**WebSocket frames (#3202).** A `101 Switching Protocols` that answers `Upgrade: websocket` makes the
flow of the upgrade request carry the frames that follow, over `ws://` and `wss://` alike (the relay
passes every byte through unchanged; decoding only observes). The flow is logged at the upgrade, as
any request is, and stays in the log with `ws_open: true` while the socket is open: a socket that never closes
is listed all the same. Its `ws_frames` grow as frames end (the byte totals and `millis` too), `ws_open` goes
away at the close, and the log keeps what it holds after. Read the new frames with `seq: <flow>` and
`frames_after: <n>`: frames are numbered from 0 per flow, a listing's `ws_next` is the number to pass next
time (`ws_dropped` plus the frames listed before the cut), and `ws_frames` then holds only the frames
numbered `n` or more. A `frames_after` below `ws_dropped` starts at the oldest the log still has:
`ws_dropped` greater than your cursor means frames were lost between your reads. A listing with `since`
reports the flow once, at its upgrade, like any flow. One entry per message (fragments joined, a ping interleaved in one is its
own entry) or control frame, in the order they ended, each `{at_ms, dir: up|down, opcode: text|binary|ping|pong|close|invalid,
size, fragments, compressed?, close_code?, error?, body?}`. Masked frames are unmasked, and
permessage-deflate is inflated when the `101` response accepted it (`Sec-WebSocket-Extensions`;
context takeover per direction as negotiated). `body` is the payload as a flow body (`utf8` or
`base64`), only with `reveal` as any body is; a listing keeps the entries without it. Each message
keeps at most `body_limit` bytes (its `size` counts all), the flow the newest 1000 entries and
`body_limit` bytes of payload together, open or closed (`ws_dropped` counts the older ones). A frame the decoder can't
follow (a reserved bit, a control frame over 125 bytes or fragmented, a continuation with nothing to
continue, bad deflate data, a message inflating past 32 MiB) ends the decoding of the connection
with one `invalid` entry saying why; the relay goes on. An entry's `error` also notes a text frame that isn't UTF-8, a frame masked the
wrong way for its direction (a client's must be, a server's must not), an invalid close code and a
close reason that isn't UTF-8; the frame is still decoded. Payloads are charged to the proxy's
memory budget as bodies are: when it has no room the payload is cut or missing and the entry has
`payload_dropped: true`; a limit of 0 keeps the entries and no payloads. WebSocket over HTTP/2 (RFC 8441) isn't decoded.

**Secrets are redacted unless revealed.** A listing replaces the value of every credential header
with `[redacted]` (the name stays): `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`,
`Authentication-Info`, `X-Amz-Security-Token`, `DPoP`, and any header whose name has `auth`
(`X-Authorization`, `X-Auth`), `token`, `secret`, `password`, `session`, `credential`,
`signature`, `jwt`, `appcheck` (`X-Firebase-AppCheck`) or an API key (`apikey`, `api-key`) in it
(`X-Goog-AuthUser`, an account index, is shown), and any header whose value is a JWT (three
base64url parts). The values of secret query parameters, in `url`, `path`, a fragment and the
`Location`, `Referer` and `Content-Location` headers, read `[redacted]` too: `key`, `api_key`,
`access_token`, `token`, `signature`, `sig`, `secret`, `password`, `auth`, `sid`, `session_id`,
`ticket`, names holding `token`, `credential`, `session`, `ticket` or `signature` (which covers
presigned S3 and GCS URLs: `X-Amz-Signature`, `X-Amz-Credential`, `X-Goog-Signature`), names ending
in `_key` (except sort, page, cache and similar lookups: `sort_key`, `next_page_key`) and `code`
(shown only when it reads as a country, locale or status such as `US`, `404` or `en-US` and the
query has no OAuth parameter such as `state` or `scope`); `author`, `authority` and `authuser`
aren't `auth`. A query value that is a JWT is redacted whatever its name.
Bodies are left out. `reveal: true` returns the headers as sent and, with `seq` (one flow) or
`bodies: true` (a listing; refused without `reveal`), the bodies (`request_body`, `response_body`:
`content_type`, `size`, `truncated`, `encoding` `utf8` or `base64`, `data`, and `decoded` when a
gzip or deflate `Content-Encoding` was undone). Only `reveal: true` shows URLs as sent.
In MCP a `reveal` call isn't a read: a read-only client is refused it and any other confirms it
([mcp-safety.md](mcp-safety.md)). The desktop passes it: the person at it sees their own app's.

**Bounds.** Each body keeps at most `body_limit` bytes (default 1 MiB, 1 KiB to 16 MiB). One 64
MiB budget covers every body and every decoded header list the proxy holds (a list counts as
HTTP/2 counts it: name and value lengths plus 32 per field), the log's and those still arriving
(an HTTP/2 connection's open streams included): a body that finds it spent takes room from the
log's oldest bodies, then from its oldest flows' header lists, and when none are left it stops
keeping bytes (`truncated`) but still counts its `size`; a header list keeps the fields that fit
and the flow's `inspect_note` says it was cut.
The log keeps 500 flows. A connection watches at most 256 open HTTP/2 streams (more aren't
logged) and 64 pipelined HTTP/1.1 requests, and buffers no frame over 1 MiB (past either the
watching stops and the relay goes on). Bodies may hold secrets: they stay in the proxy's memory,
never on disk, and go when inspection goes off or the proxy stops. Turning inspection off also
redacts what the log kept of each decrypted flow (credential headers and secret query values), so
`reveal` can't read them afterwards, and a request that finishes after off isn't logged. Each
decoded HTTP/2 header block is limited to 256 KiB (by HTTP/2's header list size count: name and
value lengths plus 32 per field) and the HPACK table to 64 KiB; a peer past either stops the
watching, and the relay goes on.

**HAR export.** `network_har {device, path}` (#710) writes the log as a HAR 1.2 file, the format a
browser's network panel imports, at `path`, made only its owner can read (0600, through a new file
renamed into place, so a file already there is replaced rather than written through). Each request
inspection decoded is an entry with every field HAR 1.2 requires: `startedDateTime` (UTC, from
`started_ms`), `time` and `timings` (`wait` up to the response head, `receive` the rest, `send` 0,
so `time` is the flow's `millis`; `blocked`, `dns`, `connect` and `ssl` are `-1`, not known),
method, URL, `httpVersion` (`HTTP/1.1`, `HTTP/2`), headers, query, cookies (with `reveal`), status
and reason, `content` (`size` decoded where a gzip or deflate body was kept whole, `compression`
what it saved, `mimeType`), `bodySize` from the body sizes, and `-1` for header sizes. A failed
exchange is status 0 with `_error` (its outcome). Tunnels, which have no request, are left out and
counted. The file is as safe as a listing by default: credential headers and secret query values
read `[redacted]` and bodies are left out (their sizes stay). `bodies: true` writes the bodies the
log kept (`postData.text`, `content.text`, `encoding: "base64"` for one that isn't UTF-8; HAR has
no encoding field for a request body, so it is `_encoding`), and `reveal: true` the credentials as
sent; in MCP either one makes the call confirm, and a read-only client can't write the file at all.
This is the one place bodies reach the disk.

The log is bounded (500 flows, 64 MiB), so an export can be missing what came before it. The result
counts what the log had already dropped (`flows_dropped`, `bodies_dropped`, `headers_dropped`,
since the proxy started) and a cut body (`bodies_truncated`), and `note` says it in a sentence;
the file carries the same sentence as `log.comment`, which HAR viewers show, and the counts under
`log._simee` (each entry's flow `seq`, `inspect`, outcome and `mocked` rule are under its `_simee`). simee's
fields start with `_`, as HAR requires of custom fields.

**Replay.** `network_replay {device, flow}` (#648) sends the request flow `flow` (its `seq`)
captured again, from the host, through the device's own proxy: the device's shaping profile
(offline, loss, latency, rates, per-host rules) applies to the replay as it did to the original,
and with inspection on the proxy decrypts and logs it as a new flow (the replay's TLS client trusts
the simee CA as well as the public roots). It always speaks HTTP/1.1: an HTTP/2 request's
pseudo-headers become the request line and `Host`; hop-by-hop headers (`Connection`, `Keep-Alive`,
`TE`, `Transfer-Encoding`, `Upgrade`, `Proxy-*`) and the captured `Content-Length` go; the body is
sent whole with its own `Content-Length` and `Connection: close`, decoded (without its
`Content-Encoding`) when inspection undid a gzip or deflate. Only a request captured whole can be
sent: a tunnel inspection didn't decode, a body cut at `body_limit` (raise it with
`network_inspect`), or a body or headers the log freed past its budget is refused with the reason.

The answer: `status` and `status_text`, `outcome` (`ok`, or `failed: ...` with `error`), `millis`
and `ttfb_ms` from the host, `response_headers` (credentials and secret query values in `url`
`[redacted]` unless `reveal: true`), `content_type`, `response_body_size` and, only with
`reveal: true` (as `network_flows` keeps bodies), `response_body` (cut at `body_limit`, default 1
MiB, its gzip or deflate undone; the same shape as a flow's body). HTTP/2 cookies split across
fields go out as one `Cookie` line joined with `; ` (RFC 9113 §8.2.3); trailers the original sent
after its body are left out and counted (`trailers_dropped`), and a gRPC call is refused (it needs
HTTP/2).
A profile that is offline, or drops the connection, reads as `failed` with the proxy closing it.
It waits up to `timeout_s` (default 30, at most 300). It goes out from the host's address with the
captured headers (cookies and tokens included), so a server that checks the client's address, or
a request that depends on state only the device has, may answer differently. In MCP it is confirmed
every time (a POST sent twice may act twice) and refused to a read-only client.

**Which devices.** The API has no list of devices it won't inspect: `network_inspect` acts on any
booted simulator or rooted AVD it is given. Through MCP, a client's `devices` policy limits it
like any other tool ([mcp-safety.md](mcp-safety.md)), and it always confirms; give an agent a
policy that names only the devices it may inspect.

**Where it runs.** Like `network_shape`, the proxy is a thread of the process that called it
(`network_inspect` is never forwarded to `simee serve`): the desktop or `simee mcp` keeps it for as
long as they run. A one-shot `simee call network_inspect` (or a process that crashes) leaves the
device pointed at a proxy that ended with it; `network_state` says so (`stale`), and
`network_inspect {on: false}` (or `network_clear`) from any process undoes it from the record. In
MCP it is destructive (it changes what the device trusts), so every client confirms it, on or off,
and it is in the `network` toolset, not `core`.

## Mock rules (`network_mock`)

`network_mock {device, rules}` (#708) gives the device's inspecting proxy rules that answer,
delay or rewrite matching requests: a test app shows a mocked error, an empty list or a slow
backend without a server change. Rules act on what `network_inspect` decrypts or watches (HTTPS
in a decrypted tunnel, plain HTTP), over HTTP/1.1 and HTTP/2, on iOS and Android alike: it is the
same proxy. A pinned host passes through undecrypted, so its requests can't be mocked.

```json
[
  {"id": "login-down", "match": {"method": "POST", "host": "api.example.com", "path": "/v1/login"},
   "respond": {"status": 503, "headers": [["retry-after", "30"]], "body": {"error": "maintenance"}}},
  {"id": "slow-feed", "match": {"path": "/v1/feed", "query": [["page", "*"]]}, "delay_ms": 3000,
   "rewrite_response": {"set_headers": [["cache-control", "no-store"]]}},
  {"id": "beta", "match": {"host": "*.example.com", "headers": [["x-client", "ios*"]]},
   "rewrite_request": {"set_headers": [["x-beta", "1"]]}}
]
```

- **Matching.** The first rule whose `match` fits decides a request; one no rule fits goes to the
  origin untouched. `method` and `host` (no port) compare without case, `path` is the path without
  its query, and `*` in a pattern matches any run of characters. `query` and `headers` are
  `[name, pattern]` pairs that must all be there (a header name compares without case). An empty
  `match` takes every request.
- **Answering.** `respond` answers instead of the origin, which never sees the request (on HTTP/2
  the stream is never opened there): `status` (200 by default, 200 to 599), `headers`, and `body`
  (a string as it is; any other JSON value as JSON, with `content-type: application/json` unless
  `headers` give one) or `body_file` (read each time the rule answers, at most 16 MiB; a file that
  can't be read answers 500 saying why). simee sets the length. A `HEAD` request gets the head
  only; a request that waits for `100 Continue` gets one, and its body is read and dropped.
- **Delaying.** `delay_ms` (up to 120000) waits before the rule acts: before its answer, or
  before the request goes on. An answer's delay holds only its own HTTP/2 stream; a forwarded
  request's delay holds the device's frames to the origin on that connection (a later stream
  can't be opened first). On HTTP/1.1 answers keep request order: a pipelined mock waits for the
  origin's answers before it.
- **Rewriting.** `rewrite_request` changes the `path` (and query) or the headers
  (`set_headers`, replacing fields of the same name, and `remove_headers`) before the origin gets
  the request. `rewrite_response` changes the origin's `status` or headers, or replaces its body
  (`body` or `body_file`): the new body goes with its own length and no content encoding, and the
  origin's is read and dropped. Neither touches what frames a message (`content-length`,
  `transfer-encoding`, `host`, `connection`, `upgrade`).
- **The file.** `rules` are checked (unknown fields, header names, line breaks in values,
  statuses and duplicate ids are refused with the reason) and written to
  `<state>/inspect/mocks/<device>.json`; `rules: []` clears them. `file` instead names a JSON
  array of rules a person keeps: the proxy re-reads it at most every 250 ms when it changes, a
  relative `body_file` is found beside it, and an edit that doesn't parse keeps the rules before
  it while `network_mocks` reports `error`. Inline rules need an absolute `body_file`. simee's own
  rules file is written owner-only (0600; answers can carry credentials). A rules file and each
  `body_file` must be a regular file of at most 16 MiB: a device such as `/dev/zero`, a pipe or a
  directory is refused (a body file that is refused answers 500, saying why).
- **What it shows.** Each flow a rule decided carries `mocked: <id>` in `network_flows`, and its
  log shows what the app got (the canned or rewritten answer). Setting rules closes the proxy's
  open inspected connections, so the app's next requests, on new connections, meet them.
- **Limits.** The proxy still connects (and, for HTTPS, does TLS) to the origin before it reads a
  request, so a mocked host must be reachable. `network_inspect {on: false}` and `network_clear`
  drop the rules (the file simee wrote stays until the next `network_mock`).
  A mock's answer is paced by the shaping profile's rate; its latency is the rule's `delay_ms`.
  On HTTP/2, simee re-encodes every header block on a connection opened while there are rules
  (each field a literal), and it assumes the device's connection window has room for the
  origin's data in flight plus a mock's (apps' HTTP/2 stacks open it to megabytes).

## Breakpoints (`network_breakpoints`)

`network_breakpoints {device, rules}` (#709) makes the device's inspecting proxy hold a request, or
the origin's response to it, until a caller edits and releases it: a test app shows what it does
with a payment that came back 402, or what the server does with a header the app didn't send,
without a server or app change. Like mock rules, breakpoints act on what `network_inspect`
decrypts or watches, over HTTP/1.1 and HTTP/2, on iOS and Android alike.

```json
[
  {"id": "pay", "match": {"method": "POST", "path": "/v1/pay"}},
  {"id": "me-back", "match": {"path": "/v1/me"}, "on": "response", "timeout_ms": 10000}
]
```

- **Matching.** A breakpoint's `match` is a mock rule's (method, host, path, query, headers of the
  *request*), and `on` says which message it holds: the `request` (the default) before the origin
  hears of it, or the `response` before the app does. The first breakpoint of each stage that fits
  holds the exchange; a request can be held at both stages, one after the other.
- **Every hold ends.** `timeout_ms` (30000 unless given, 1 to 120000) bounds a hold: when it runs
  out the exchange goes on exactly as it was, whether or not anyone is looking, so a forgotten
  breakpoint can't hang an app past that. At most 64 exchanges are held at once; past that they
  go on unheld, and their flows say so.
- **Seeing what is held.** `network_paused {device}` lists the holds, oldest first: `id` (`p1`,
  `p2`, …), `breakpoint`, `stage`, `method`, `host`, `path`, `request_headers` (and `status` and
  `response_headers` at the response stage; credential headers read `[redacted]`), `held_ms`,
  `timeout_ms` and `remaining_ms`, with the breakpoints themselves. Bodies are not listed:
  `network_flows` (with `reveal`) shows a finished exchange's.
- **Releasing.** `network_release {device, id, edit?}` lets a hold go. Without `edit` it goes on as
  it was. A held request takes `{"respond": {status?, headers?, body?}}` (the app gets that, and
  the origin never hears of the request) or `{"rewrite_request": {path?, set_headers?,
  remove_headers?}}` (the origin gets the changed request); a held response takes
  `{"rewrite_response": {status?, set_headers?, remove_headers?, body?}}`. These are the mock
  rules' own actions, and their checks apply (statuses 200 to 599, no header the framing
  depends on). Bodies are given inline; a request's own body can't be edited. An edit for the
  wrong stage is refused and the hold stays held. A hold that already timed out, or was
  released, is refused too.
- **When the app goes away.** A hold whose app gives up on it leaves `network_paused` at once
  (#1824): an HTTP/2 stream the app resets, or a connection it closes (over HTTP/1.1 too, for
  decrypted HTTPS). Nothing of it goes on: a held request never reaches the origin. Its flow's
  `breakpoint` says the app went away while it was held, and `network_release` on its id
  answers that the app is gone instead of `released`. A GOAWAY from the app ends no hold: its
  last-stream-id is about streams the origin would open (RFC 9113 §6.8), so the app's own open
  streams still wait for their answers, and the GOAWAY reaches the origin behind a held request.
  A release that came before the app's reset wins: the request goes to the origin and the reset
  follows it. Over HTTP/1.1 a held request whose app closed the connection is answered `499` by
  the proxy, to nobody, so the origin never hears of it: its flow carries status 499 and
  `mocked: "bp:<id>:app-gone"`, which is that local answer, not an edit. Over plain HTTP the
  proxy can't tell a client that half-closes (shuts its write side, then waits for the answer)
  from one that left, so a half-close while a request is held ends the hold the same way: that
  client gets no answer from the origin. Outside a hold a half-close is relayed as before and
  the client still gets its responses. A hold whose connection the proxy itself ended (a relay
  failed, or it refused a request) says `the proxy ended its connection` instead.
- **What it shows.** A flow an edit changed carries `mocked: "bp:<id>"` (its answer or edited
  request), and every flow a breakpoint held carries `breakpoint`: how long it was held and how
  it let go (edited, released as it was, timed out, or let go because the breakpoints changed).
  The log shows what the app got.
- **How it holds.** On HTTP/1.1 the connection's direction waits (one request at a time on it,
  as with a mock rule's delay), and the app's own timeout still applies: a hold longer than it
  makes the app give up and the connection close. On HTTP/2 a held *response* holds its stream
  only; the connection's other streams go on. A held *request* holds the connection's later
  requests (stream ids only go up, so none can be opened first) but not the responses coming
  for earlier ones, though the device's window updates wait behind it. Interim `1xx` responses
  are not held.
- **Limits.** Breakpoints are kept in memory: they end with the proxy (`network_inspect
  {on: false}`, `network_clear`), and setting them (any call of `network_breakpoints`, `[]`
  included) lets go of what is held, as it was. Open inspected connections read the rules afresh,
  so clearing or replacing them reaches those already open; setting a non-empty list also closes
  the proxy's open inspected connections (one opened while there were no rules has nothing
  to hold with), so the app's next requests meet it. The device closing a connection
  while its request is held on HTTP/1.1 ends the hold at its timeout, not sooner. In MCP,
  `network_breakpoints` and `network_release` are destructive (they pause traffic and change what
  the app receives), so they confirm like `network_mock`; `network_paused` is a read.

## Parking (`park`, `unpark`)

`park` stops a settled iOS spare so it costs the host about no CPU, and `unpark` gives it back in
seconds instead of a boot (#653; measured in [#474's research](https://github.com/auto-mobile-oss/simee/issues/474), the
farm's view in [farm.md](farm.md#parking-spares)). It returns no memory on a host without memory
pressure: a stopped process keeps its pages until macOS needs them (#1102).

- **What stops.** Every descendant of the device's `launchd_sim`, by SIGSTOP. `launchd_sim` itself
  keeps running, so CoreSimulatorService still answers (`simctl list`, `getenv`, boot status) for
  this device and every other. A park reads a fresh process table per pass and repeats until a
  pass finds nothing new (at most 10).
- **The record.** Each process is written to `<simee state>/parked/<UDID>.json` (pid and start
  time, from `proc_pidinfo`) before it is signaled: `$SIMEE_STATE_DIR`, else
  `~/Library/Application Support/simee`. Any simee process can unpark from it, the next server
  included.
- **Safety.** Only a process that a fresh read, made just before its signal, shows with the
  recorded start time and a parent inside the device's tree is signaled. A pid reused by another
  process is never signaled. Nothing is signaled by name.
- **The sweeper.** `launchd_sim` still starts on-demand jobs while the tree is stopped (2 in 60
  minutes on iOS 27.2). A `simee serve` or `simee mcp` stops them every 5 s while any device is
  parked, and starts doing so for parks it finds when it starts. A park run in a CLI process with
  no server gets its own passes only, and its `note` says so. A sweep trusts a ledger only while
  its root is still the device's `launchd_sim` (the same start time, the name `launchd_sim`, a
  command line naming the UDID); any other ledger (the device shut down or rebooted, or a file
  that names another process) is dropped and nothing is signaled.
- **Refusals.** `park` refuses a device that isn't booted. Without `force` it also waits up to 30 s
  for the device to settle (`settle`'s rule: foreground CPU under 10 % of a core for 10 s) and
  refuses one that doesn't. A device parked already isn't checked again. The result has
  `settle_check_s`.
- **Never mid-call.** Every call in this process that needs its device running is tracked while
  it runs, and `park` (and `boot_many`'s `park_spare`) refuses a device one is using, `busy:`
  naming the methods. A call that starts while a park runs waits for it (at most 60 s), then
  finds the record and unparks. Calls from another process aren't seen: park through the
  server the farm's clients use.
- **A park that fails midway** (a full disk on a later save, the device shutting down) continues
  what it stopped before it returns the error and keeps no record of it; an earlier park's
  processes stay parked and recorded.
- **`unpark`** continues each recorded process whose start time still matches, then any
  descendant of the running `launchd_sim` still in state T, which covers a lost record. It removes
  the record. `gone` counts recorded processes that have exited, `skipped` those no longer in the
  tree (left alone), `recovered` the strays it found stopped. A record whose root isn't the
  device's running `launchd_sim` is not trusted (`stale_record: true`): only the running tree is
  continued.
- **Readiness.** SIGCONT takes about 70-90 ms, but the device isn't ready then: simee's own
  screenshot answers from the host even while the device is stopped, and an app launch took about
  5 s after a resume against 1 s unparked. With `ready` (the default) `unpark` checks that no
  process of the tree is still in state T (a SIGCONT that failed), waits for an in-device answer
  (the app list, on a service connection of its own) and then for the resume burst to end: the
  tree's foreground CPU under 25 % of a core for 2 s, with nothing in T. `answer_ms` and
  `ready_ms` time each from the SIGCONT. When `ready_timeout_s` (30) runs out, the result has
  `ready: false` and `ready_error`, and the device is continued all the same. The in-device call
  can't be canceled: one that times out goes on, and the next readiness check on that device
  joins it rather than starting another.
- **What a call on a parked device does first** (`sim_core::park::before`):
  - **Unparks and waits for readiness:** every method that needs the device's processes (launch,
    terminate, input, exec, install, uninstall, apps, logs, settle, the preference and storage
    methods, and the rest), then runs. Its result gains `unparked: true` (`{"unparked": true}`
    for one that returns nothing). `shutdown` and `erase` unpark without waiting; `delete`
    unparks, shuts the device down, then deletes it.
  - **Answers parked:** `info`, `processes`, `screen` and `screenshot`, which the host answers
    (CoreSimulatorService, libproc, the display's last frame), leave it parked. An object result
    (`info`, `screen`, `screenshot`) gains `parked: true`; `processes` answers a list, which
    carries no flag (`devices` says whether a device is parked). A record whose root isn't the
    device's running `launchd_sim` (it shut down or rebooted outside simee, and no server swept
    the record) is stale: the read removes it and doesn't say `parked`.
  - **Never looks:** `devices`, `devices_usage`, the listings, `park`, `unpark`, `boot_many`, and
    the methods named by a stream's or a capture's id (`stream_status`, `stream_stop`,
    `audio_capture_stop`).
  - When no device is parked, the check is one directory read.
- **Passive calls.** A call with `"_passive": true` (`sim_api::PASSIVE`) never unparks: the reads
  above still answer, and a method that needs the device is refused, saying it is parked. The MCP
  server's resource reads and subscriptions, its confirmations' and device policies' lookups send
  it, so nothing the agent didn't ask for unparks a device, and a declined confirmation leaves it
  parked.
- **`devices`** gives every simulator `parked`, read from its processes (most of its tree in state
  T), not from the record alone, and `parked_since` (ISO 8601 UTC) when a record says when. The
  process table is read only when some record exists; with none, every simulator is `parked:
  false`.
- **`boot_many {park_spare: n}`** parks the last `n` devices of the list as soon as they settle
  (it needs `settle`). Each entry gets `parked` (what `park` returns) or `park_error`, and the
  result counts `parked`. Parking at settle is deliberate: `boot_many` returns with its spares at
  about 0 CPU, and the post-boot deferred burst (about 10 minutes after boot) lands in the first
  lease's unpark instead, inside its readiness wait. To keep it out of the lease, boot without
  `park_spare` and `park` the spares about 10 minutes later.
- **Outside simee, a parked device hangs.** `simctl io`, `simctl launch`, `xcodebuild test`, and
  AutoMobile talk to the device's own services and wait until it is unparked. Unpark before a
  lease hands the device to them.

### Android (#2717)

An Android device parks by its guest clock, not its processes: `park` sends emu's console
`clock freeze` (simee's extension, [android.md](android.md#guest-clock)), which holds every vCPU
out of the guest, and `unpark` sends `clock resume`. Measured on one API 36 device (2026-12-08, a
loaded host, so not in [benchmarks.md](benchmarks.md)): emu fell from about 4.1 % to 0.5 % of a
core over 120 s, and `adb shell echo ok` answered 29-62 ms after the resume. It frees no memory.

- **What it needs.** A device booted by simee's emu on Hypervisor.framework. The stock emulator has
  no `clock` command and is refused; on KVM and in software mode emu answers `KO` (its clock is
  unbound, #2571) and nothing is frozen.
- **The record.** `<simee state>/parked/android/<avd>.json`: emu's PID, the park time, and the
  clock's `lead_ns` right after the freeze, and the guest's wall clock minus the host's
  (`wall_skew_s`, when adb answered). A record whose PID isn't the emu running the AVD now
  (it shut down or rebooted) is stale: dropped, and nothing is resumed. A record that can't be
  parsed is never ignored: `park` and the reads that can't unpark refuse naming the file, and an
  `unpark` (or a method that unparks first) continues the guest if it is frozen, drops the file and
  says `record_error`.
- **Refusals.** As on iOS: not booted, or (without `force`) not settled within 30 s by Android's
  `settle`, or busy with a call in this process (one that names the device by its AVD name, display
  name, adb serial, or `booted` while it is the running device). A device parked already is left as
  it is, checked again under the record's lock.
- **The wall clock.** Frozen, the guest's wall clock falls behind by the time it stood still and
  nothing in the guest corrects it (`auto_time=1` included). `unpark` reads the clock's lead from
  `clock resume`, says `frozen_ms`, and once adb's shell answers sets the wall clock to the host's
  time plus the skew recorded at the park (to the second; a freeze under 1 s is left alone), so a
  guest whose clock Android corrected meanwhile isn't carried ahead; a record with no skew adds
  `frozen_ms` as `clock {offset_ms}` does. `clock_stepped_ms`, or `clock_error` when it couldn't.
  A method that unparks first puts the same failures (a clock not stepped, a readiness wait that
  ran out) in a `warning` on its own result, as the record is gone by then.
- **Readiness.** `ready` waits until adb's shell answers `echo ok` (each try limited to 2 s, as a
  frozen guest holds a shell open), then steps the clock; `answer_ms` and `ready_ms` time it from
  the resume.
- **What a call on a parked device does first.** `info` and `thumbnail` answer parked; everything
  else that reaches the device (`screen`, `screenshot` and `processes` included, which go through
  adb or the guest) unparks first, as on iOS. While parked, adb keeps the device listed as
  `device` but `adb shell` hangs: anything outside simee that polls a parked device must skip it.
- **`devices`** gives a booted AVD `parked` and `parked_since` from its record when any record
  exists. There is no sweeper: a frozen guest starts nothing.
- **The balloon.** `park {balloon_mib}` on a device booted with `balloon` inflates it to that
  target before the freeze (waiting up to 30 s for the guest to fill it), records the target it
  had, and `unpark` sets that target again, so the guest gets the memory back to work in (#2719).
  A device booted without the balloon is refused. The guest fills the balloon while it still
  runs, so a large target evicts cached apps then, as a large `boot` target does
  (docs/farm-android.md).
- **`boot_many {park_spare: n}`** works on Android too. An Android boot returns at
  `sys.boot_completed`, before the device settles, so each of the last `n` devices that booted is
  settled (`settle`'s defaults, all of them at once) and then frozen as `park` does; each entry
  gets `settled` and `settle_s` (or `settle_error`), then `parked` or `park_error`.

## Device leases and ordering (`device_lease`)

`device_lease {device, action, owner, ttl_s}` (#2461) says who may change a device, on Android and iOS. It is
simee's own state, shared by every process through a file under the state directory ("One table per host"): no stock tool does this, so `backend` doesn't apply.

- **Taking it.** `acquire` gives `owner` the device for `ttl_s` seconds (default 60, at most 3600); the holder
  acquiring again renews. `renew` extends it to `ttl_s` from now, `release` gives it up, `force` takes it from
  another holder (the result's `previous` names who lost it), `status` (the default) reads it. A lease ends at its
  ttl whether or not anyone is watching: it is judged when the next call arrives, with no timer.
- **What it refuses.** A lease only refuses other owners. A device with no lease refuses nobody, so the CLI, MCP and
  the desktop work as before until someone takes one. While a lease is held, a call that isn't read-only
  (`catalog::call_effect`: anything but `Read`, and any method nobody has classified) fails with
  `device_owned_by_other: <device> is leased by `<owner>` (expires in <n>s)...`. Reads (`screenshot`, `info`,
  `observe`, `logs`, `device_lease status`) are never refused. Calls that name no `device`, and `create` and `import`
  (whose `device` is a new name), are not gated.
- **Acting as the holder.** Every method takes `owner`: a call that names the lease's owner acts as the holder from
  any client (`simee --owner <name>` or `SIMEE_LEASE_OWNER` sends it with every call; an MCP client passes it as an
  argument; the gate reads it and the method never sees it). On a socket connection (`simee serve`, the desktop), the connection that took the lease is also the
  holder for its own calls with no `owner`.
- **When it ends besides the ttl.** A lease taken on a socket connection ends when that connection closes, unless
  `persist: true` (the CLI sends it: each command is its own connection). A session with no connection of its own
  (`simee --in-process`, MCP) holds by `owner` only, so its lease lasts until its ttl or a release.
- **One table per host.** The table is the user's, not a process's (#3334): it lives in `<state dir>/leases/`
  (`leases.json`, read and written under an exclusive file lock in `leases.lock`: flock on unix, `LockFileEx` on
  Windows), so the desktop, a separate `simee serve`, the CLI, an in-process MCP server and every socket client of
  each read and change the same leases. A second process's `acquire` is refused naming the holder; `renew`,
  `release` and `force` behave as within one process. Times in it are the wall clock, so expiry stays
  clock-based with no timer (a clock stepped by hours moves expiry by as much; a ttl is at most an hour). With no
  lease held anywhere the table is no file, and a gated call costs one `stat`. A lease bound to a connection
  also ends when its process dies: every process that binds a connection holds a lock on `leases/procs/<id>.lock` for as long as it
  runs (the first removes the files of processes that are gone), and the kernel drops it however the process exits, so the next access finds the lock free and ends
  that process's connection leases and observations (the lock can't be fooled by a reused pid). A lease with no
  connection (`persist`, or taken by owner from the CLI or MCP) lasts to its ttl. A stale `procs/` lock never blocks, and a table that doesn't parse is moved to `leases.json.corrupt-<ms>` (noted on stderr)
  and started empty. A table that can't be written back fails the call with `lease_table_unavailable`, never
  reporting a change another process wouldn't see. With no state directory, or when the table can't be read or written, a
  process keeps a table of its own. The per-device order queue below is still per process. The lease daemon
  (#2421) is not built yet: when it is, it will own the table while it runs and this file stays the fallback.
- **Observers.** `observe` attaches the socket connection as a read-only observer of the device (at most 32 per
  device); while the device is leased, its mutating calls fail with `device_observer_read_only`, naming the holder.
  `unobserve` or closing the connection detaches it. Observers need a socket connection, so MCP has none.
- **Ordering.** Only the short input calls queue: tap, swipe, scroll, touch, button, type, key, select, rotate, fold, touchpad, stylus, rotary, remote_swipe, pointer, pinch, multi_touch, drag_path, drag_and_drop, act, global_action and clipboard_set. On one device they run one at a
  time, in arrival order, with or without a lease: a call takes a turn on its device and holds it until it ends
  (`device_queue.rs`, `lease::ORDERED`). Nothing else is ordered: long-running methods (`install`, `startup_time`,
  `scene_play`, `db_exec`, `app_import`), `exec` and `spawn`, streams, windowed reads (`ui_updates`, `method_trace`)
  and settings never hold a turn, so one can't park the rest. (`type` is in the MCP long-running list too; it
  queues because its keystrokes must not interleave with a tap.) A lease still refuses other owners' mutating
  calls whether or not the method queues. A call made from inside a running call (a method that calls another through
  the dispatcher, or a route's player thread) passes through, so a call never waits for itself. A call waits at most
  10 minutes for the calls ahead, then fails with `device_busy` and gives its place up. Reads don't wait.
  The queue is keyed by the device as the call names it (its resolved id once any lease exists; an iOS simulator's
  name or `booted` is looked up then), and covers one process; the iOS pointer's file lock (`pointer-mark.lock`)
  still keeps processes apart.
- **Not a security boundary.** A lease coordinates cooperating clients: any client can name the holder's `owner`, or
  `force` the lease. It stops two well-behaved tools from driving one device at once, nothing more. State lives in
  one server process; the desktop and an in-process MCP server keep their own tables, so a lease taken in one is
  not seen by the other.

## Admission

`boot`, `boot_many`, `create` and `clone` say what the new devices would do to the host before they
start (#275), from `simee-host`'s `admission`. `admission_check` asks the same question on its own (here on a 32 GiB host with 42% of its memory in use):

```text
→ {"id": 1, "method": "admission_check", "params": {"platform": "android", "count": 4}}
← {"id": 1, "ok": true, "result": {"verdict": "hold", "reasons": ["memory: 4 more Android phone devices would take memory used
   from 42% to 86% (3.8 GB each while booting), at or above the hold limit 85%"], "predicted": {"devices": 4, "admissible": 3, ...}}}
```

- **Cost per device**, by platform and form factor: CPU (percent of one core) and memory while it
  boots and once it is idle. Until this process has seen idle devices of the kind (three
  observations at least), the numbers are docs/benchmarks.md's, except iOS memory: Android (emu, API 36) boots at 250% of a core and 3764 MB and idles at 5.9%
  and 2.8 GB; iOS (iPhone 17, default profile) boots at 280% and idles at 10% (the settle limit,
  not a measurement), 2900 MB idle and 3500 MB booting (smoke numbers from `footprint` on a loaded host, reported on #1101; not in docs/benchmarks.md until measured on a quiet host). Only phones are measured: other form factors take their
  platform's phone numbers, and `source` says so. A device under 50% of a core over a minute in
  `devices_usage` refines its kind's idle CPU and memory: a rolling average that starts at the
  published numbers and moves a fifth of the way to each observation (kept in memory), so one
  slim device doesn't replace them; booting memory keeps the measured ratio to idle. A server (`simee serve`) learns across calls; a CLI
  call runs alone, so it uses the published numbers. An iOS observation is the device's counted
  footprint (#1101: the regions its processes share with other devices, such as the dyld shared
  cache, counted once across the host and split among the devices using them), so a farm of
  simulators isn't priced as if each paid for the cache; until the macOS sampler lands (it needs
  a Mac) it is the footprint as read.
- **The verdict** is the worse of the `host` verdict now (thermal, power, memory pressure, load)
  and the prediction: hold when memory used would reach 85%, available memory (Linux) would drop
  under 8 GiB, or the 1-minute load plus the booting CPU would reach the load limit (1.5 per CPU);
  back off at 95% used or under 4 GiB. `predicted` has the numbers (`memory_used_pct`,
  `memory_available_bytes`, `load` now and after), each kind's cost and `admissible`, how many
  of the devices (in order) the host takes now. A device that is already booted costs nothing.
  At most `concurrency` (`boot_many`'s, `-j`) devices boot at once, so the prediction counts that
  many at their booting cost and the rest at their idle cost, not every device booting together
  (`admission_check` has no concurrency: all `count` boot together, the worst case).
- **`admission`**: `ignore` (the default) only reports it; nothing waits on it. `refuse` fails
  fast, doing nothing, when the verdict isn't admit, with every reason. `wait` (`boot`,
  `boot_many`) waits until the host admits the devices, asking every 5 s, for at most
  `admission_timeout_s` (600): `boot_many` starts as many as are admissible at a time, each chunk
  booted as `boot_many` boots, and returns `pacing` (`waited_s`, `timed_out`, each start and each
  wait with its reason); devices not admitted in time are not started and fail with the reason.
  `admission_timeout_s` is time spent waiting for the host: the time the started chunks take to
  boot is not counted, and `waited_s` and the error say how long it actually waited. A chunk
  that fails as a whole (no ports left, a plan error) fails its own devices and leaves the chunks
  booted before it in the result. Each wait is a line on stderr and, over MCP, the task's status
  message or the progress message, with the reason; a canceled call stops waiting within a
  second and boots nothing more (`pacing.canceled`, the devices not started say so).
- **The queue and the ceiling** (#207). `wait` boots take turns in one queue shared by every
  simee process on the host: only the head starts, and it keeps its place until its boot is over,
  so the next one is judged with that storm on the host (inside its turn `boot_many` still boots
  `concurrency` at once). A ceiling set with `farm_ceiling` caps the devices running on the host
  for every admission; none is set by default. `farm_status` shows both, with headroom.
  docs/farm.md "Queued boots and the ceiling" has the details.
- **Linked groups** (#427). `boot {companions: true}` with `refuse` or `wait` judges the whole
  group (the device, its phone, its watches and headsets, those not running) once, with the
  group's size as its concurrency: `refuse` fails unless all of it is admitted, `wait` waits for
  all of it (one place in the queue) and then boots it in order with no further judgment; the
  result's `admission` and `pacing` are the group's. `boot_many` keeps the linked devices it lists
  together, phone first, and paces each such unit whole: a unit that never fits is not started,
  each member saying so. docs/design/device-links.md "Farm admission".
- **Rings** (#1049). Each always-on ring this process holds (`record_ring`) counts its byte
  budget less what it holds now as memory in use: docs/farm.md "Rings in admission".
- **Known limits.** `ignore` and `refuse` callers don't queue or reserve: each judges the host as
  it is, so several of them admitted at the same moment (parallel `simee boot` processes, several
  agents) can together go past a limit (#275). A CLI boot runs in the caller, so it always uses the published numbers
  and has no `--admission` flag; its text output doesn't show the verdict, `--json` and the API
  do.

## Memory tools (`mem_*`)

A simulator app is a host process (a child of its device's `launchd_sim`), so the host's own
`leaks`, `heap`, `vmmap` and `malloc_history` read it (`crates/sim-api/src/memtools.rs`). Each
method names the app by `bundle_id` (the running process started under the launchd label
`UIKitApplication:<bundle id>[…]`) or by `pid` (which must be one of the device's processes), runs
the tool with a deadline (`timeout_s`, default 120; past it the tool simee started is killed and
the call fails), and answers its report parsed, with `pid`, `warnings` (anything the tool printed
to stderr while answering) and, with `raw: true`, the report as printed. Android devices answer
`mem_leaks`, `mem_heap` and `mem_vmmap` too, over adb ([below](#android-memory-tools)); `mem_history` is iOS's
alone.

- **Stacks.** `launch {bundle_id, malloc_stack_logging: true}` starts the app with
  `MallocStackLogging=1`, which is "lite" mode: stacks of live allocations only, kept in memory.
  `mem_leaks` then gives each leak group its allocation stack (`{address, image, symbol,
  source?}`, innermost frame first, so frame 0 is the allocator and the app's own frame follows
  with its `file:line` when the binary has debug info); without it `stacks` is false and a `note`
  says how to get them. `mem_history` needs it: a process without stack logs is refused with that
  advice, and an address the log doesn't hold (freed, or never allocated) answers no `events`.
- **Leaks.** `leaks --list --noContent`: `leak_count`, `leaked_bytes`, `nodes`, `malloced_bytes`,
  and `leaks`, grouped by type (`type`, `language`, `binary`) and stack, each with `count`,
  `bytes` and its `instances` (`{address, size, zone}`; an address goes to `mem_history`). A plain
  `malloc` without stack logging has no type.
- **What they need.** The host's tools carry `com.apple.system-task-ports.read` and, for a
  simulator target, run the runtime's own copy (the report's `Analysis Tool`). On macOS 26.6
  (SIP disabled, Developer Mode on) an app ad-hoc signed without `get-task-allow`, and the
  device's SpringBoard, were both read as the user, without `sudo`. The tools refuse a process of
  another user (`leaks 1` as a user: `cannot examine process 1 (launchd) because you do not have
  appropriate privileges …`); a call whose tool is refused fails with that line
  (`leaks was refused pid <n>: …`). A host with SIP enabled hasn't
  been measured; a notice a tool prints while still answering comes back in `warnings`.
- **Cost** (2026-11-27, Apple M3 Max, 16 CPUs, macOS 26.6.2, iOS 26.5 iPhone 17 simulator; a small
  test app with 20 leaks, 13 k heap nodes, 1.8 MB malloced, launched with stack logging; median
  of 3 warm-server calls; wall from `/usr/bin/time` on `simee call`, CPU the server's user+sys
  including the tool it reaped, minus an idle server's): `mem_leaks` 2.30 s wall, 2.28 s CPU;
  `mem_heap` 1.75 s, 1.73 s; `mem_vmmap` 0.60 s, 0.58 s; `mem_history` 0.73 s, 0.71 s. The
  reports name a corpse of the app as their target (`Target Type: corpse`), and the app kept
  running across every call; their time grows with its heap (the same `leaks` command line on
  the device's SpringBoard, run directly: 4.9 s wall, one run).

### Android memory tools

`crates/sim-android/src/mem.rs` runs the commands over adb and `sim_core::androidmem` and
`sim_core::hprof` parse what they print (the research, sources and what each needs:
[research/android-memory-tools.md](research/android-memory-tools.md)). `bundle_id` is the package
(its main process, the one named for it) and `pid` one of `processes`' rows. Every answer has `pid`,
`process` and `package`, and with `raw: true` the report as printed (`mem_heap`'s is what `am dumpheap` printed: an hprof is binary).

- **`mem_vmmap`**: `/proc/<pid>/smaps` and `smaps_rollup`, read as root (`su 0`; directly when adbd
  is root). `regions` are the mappings summed by kind (`native heap`, `art heap`, `jit cache`,
  `stack`, `.so mmap`, `.dex mmap`, `.apk mmap`, `.oat mmap`, `.art mmap`, `ashmem/memfd`,
  `device`, `bionic`, `other file mmap`, `anonymous`, …) with iOS's `virtual_bytes`, `resident_bytes`,
  `dirty_bytes` (private plus shared dirty), `swapped_bytes` and `region_count`, and Android's
  `pss_bytes`, `private_dirty_bytes` and `private_clean_bytes`; `total` sums them; `rollup` is
  `smaps_rollup`'s `Pss_Anon`, `Pss_File`, `Pss_Shmem` and `SwapPss`. iOS's volatile, empty and
  malloc-zone columns are absent. The kinds follow the names an API 36 app's mappings have: the boot
  image's anonymous copy (`[anon:dalvik-/system/framework/boot.art]`) is `.art mmap`, as `dumpsys
  meminfo` counts it, a library's `[anon:.bss]` is `.so mmap`, the JIT's `[anon_shmem:…]` caches are
  `jit cache`, and the C library's and linker's own allocations (`linker_alloc`, `bionic_alloc_*`,
  `cfi shadow`, property nodes) are `bionic`. It reads as root where the image allows it (google_apis, userdebug); where it doesn't
  (`google_apis_playstore`, user: `/system/bin/sh: su: inaccessible or not found`) it reads a
  debuggable app's process through `run-as <package>`. When both fail it says why each did and the
  image's `ro.debuggable`; `mem_meminfo` needs neither, for any app on either image.
- **`mem_meminfo`** (Android only): `dumpsys meminfo [-d] <pid>`: `categories` (`Native Heap`,
  `Dalvik Heap`, `.so mmap` … each with `pss_bytes`, `private_dirty_bytes`, `private_clean_bytes`
  and, as the release prints them, `swapped_dirty_bytes`, `rss_bytes` and the heap size, alloc and
  free), `total`, `total_pss_bytes`, with `details` (the default) `dalvik_details`, and `objects`
  (`views`, `view_root_impl`, `app_contexts`, `activities`, `local_binders` …: the cheap check for a
  leaked Activity). Columns are read from the report's own header, since releases differ.
- **`mem_alloc_sites`** (Android only, #699): where the app's live native memory is allocated from.
  `am dumpheap -n <pid>` writes malloc_debug's `backtrace` heap dump (the app launched with
  `malloc_stack_logging`, a userdebug image; without it the call fails saying so). It answers
  `total_bytes`, `live_bytes`, `record_count` (the dump's records), `site_count` (distinct stacks),
  `sites` (`limit` of them, default 500, most bytes first; `truncated` and a `note` when more) and
  `note`. Each site is one stack: `count` live allocations, their `bytes`, `zygote_count` (made before
  the app forked from the zygote), `sizes` (`{size, count}` per allocation size) and `stack`, innermost
  first, of `{address, image?, offset?}`: the pc, the mapping it falls in from the dump's own maps and
  its offset in that image's file, which `addr2line` or `llvm-symbolizer` takes (no function names:
  the dump has none). The dump has sizes and counts per stack but no pointers, and malloc_debug's
  `record_allocs` has pointers but no stacks and can't be joined to it by address (checked on an API 35
  `google_apis` image, 2026-12-04), so this is by site, never by address: `mem_history` stays iOS-only.
  `raw` adds the dump as printed and `save` keeps it as a memory artifact.
- **`mem_leaks`**: `dumpsys meminfo --unreachable <pid>` (libmemunreachable: a mark-and-sweep of
  native memory, which pauses the app while its threads stop). It answers iOS's shape: `leak_count`
  and `leaked_bytes` from the summary (all leaks), `leaks` as groups (`count`, `bytes`,
  `instances` of `{address, size}`; no `type` or `zone`: native blocks have none), `stacks: false`
  and a `note` saying how to get them, or, when the report has backtraces, `stacks: true` and each group's `stack`
  (`{address, symbol, image?}`, innermost first; `symbol` is `""` where the report names no function) with the leaks
  of one stack in one group (`count` of them, `bytes` their sizes, an `instances` row each). Android's report names at most the 100
  largest leaks, so `truncated` is true and `listed_count` below `leak_count` when more exist. An
  app that is neither debuggable nor profileable from the shell is refused by the kernel's ptrace
  and the call fails saying which manifest flags allow it; an app the image ships (Settings) is
  refused on a google_apis image too, even with SELinux permissive, whatever the report's own
  `setenforce 0` advice says (API 36, 2026-12-03); the activity manager waits 30 s for the
  scan (`Got IoException!` after it), so a `timeout_s` is accepted and ignored, with a warning saying so. Stacks need malloc_debug
  backtraces on before the app starts: `launch {malloc_stack_logging: true}` sets `wrap.<package>` to
  `LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper` before `am start -S` (the per-app route, never
  `libc.debug.malloc.options`, whose scope is every process) and puts back what it was (clearing it) once the app has started, so a later
  start of the app is not slowed. It needs root (adbd root or `su 0`: a `google_apis` image, not
  `google_apis_playstore`) and a new process (`restart: false` is refused); without root it fails saying so and that
  `mem_leaks` still works without stacks. Android 12 and 12L (API 31, 32) can ignore `wrap.<package>`
  unless `dalvik.vm.force-java-zygote-fork-loop` is true, so there it fails saying to set it and restart the framework
  (`adb shell stop; adb shell start`: every app restarts, which simee doesn't do for you), and below Android 8 it
  isn't possible. The answer's `malloc_stack_logging` is whether one of the app's processes maps `libc_malloc_debug.so`
  (read from `/proc/<pid>/maps` as root; a pid whose maps can't be read is judged by logcat's `malloc debug enabled`,
  which bionic logs only with its `verbose` option), and a `warnings` row says so when not. malloc_debug slows allocation; the report may name fewer leaks than
  a scan without it (#697). The frame format `sim_core::androidmem` parses (`#00 pc <address> <image> (<symbol>)`) was confirmed on a device (API 36); the `+offset` after a symbol is dropped.
- **`mem_heap`**: a heap dump (`am dumpheap [-g]`, `gc_first` by default), pulled to the host, read in
  one pass without an object graph: `classes` (`class`, `count`, `bytes`, `avg_bytes`; most
  instances first, `limit` of them, 500 by default, with `class_count` the number in the dump),
  `nodes` and `bytes` over all of them, `zones` the number of heaps and `heaps` each one's (`app`,
  `zygote`, `image`). An instance counts as its class's instance size, an array as its elements'
  bytes; ART's stand-in for a class's static overhead (a byte array with the class's id, low bit set)
  is added to that class's bytes, not counted as a `byte[]`. ART freezes every thread of the app while
  it writes the dump, so a big heap pauses it for as long as that takes. `am dumpheap` returns
  before the file is written on Android 9 and older, so the device file is polled until its size
  holds still and it ends with the `HEAP DUMP END` record (tag 0x2C), and a file without it is
  refused, as is one that is truncated when pulled. The activity manager refuses an app that isn't
  debuggable on a user build (a profileable one too) with `Process not debuggable`, which the
  error turns into what to do; a userdebug image dumps any app. `retained` below has the dominators,
  the leaked Activities, Fragments, Views and ViewModels, and the path that keeps each alive.
- **`mem_heap {retained: true}`** adds `retained` (#700): what each class and each big object keeps
  alive, from the object graph of the same hprof, read in a second pass of the file. `classes`
  (`class`, `count`, `shallow_bytes`, `retained_bytes`; most retained first, `limit` of them) counts an
  object's bytes under its class once, however its objects nest, and `dominators` (`id`, `class`,
  `heap`, `shallow_bytes`, `retained_bytes`, `dominated` the objects that go with it, `percent` of the
  reachable bytes; `top` of them, 20 by default) lists the objects that keep the most alive, a class
  object as `class <name>`. An object's retained size is its own bytes plus everything only it keeps
  reachable from the GC roots (`reachable`, `reachable_bytes`; the rest is `unreachable`, which a GC
  would free and which keeps nothing). A `WeakReference`'s referent is not followed, and an instance
  doesn't reference its class. The graph is built in memory: about 88 bytes per object (each
  object's place in the file included) and 12 per reference (`peak_bytes` is the estimate), and a dump needing more than 2 GiB isn't analyzed:
  the histogram is answered with `retained_error` saying so. The time grows a little faster than the
  object count (docs/benchmarks.md "Not yet measured").
  `path_to` (an object id as `dominators` prints it, `0x…` or decimal) adds `retained.path`: `target`,
  `found` (the dump has the object), `reachable` (a GC root reaches it through strong references) and
  `root`, the kind of GC root it starts at (`sticky class`, `thread object`, `JNI global`, `Java frame`,
  ...), and `steps`, the fewest-references path from a GC root to it (`id`, `class`, `heap`,
  `shallow_bytes`, and `reference`: the field of the step before that holds it, `static <name>` for a
  class's static, `[i]` for an array slot or `superclass`, `null` on the root; the root first, the
  object last, empty unless reachable; `hops` counts the whole path). A path over 200 objects lists
  its first 100 and last 100 and `elided` counts the middle. It is a breadth-first search with a
  parent and a queue slot per object (8 bytes each, inside the estimate, freed before the
  dominators' arrays); the field names are read back from the file for the steps listed.
  `leaks` lists objects the platform is done with that a GC root still holds strongly, by their own
  fields: an `android.app.Activity` with `mDestroyed` true, an AndroidX (or platform, or support
  library) `Fragment` whose `mFragmentManager` is null, an `androidx.lifecycle.ViewModel` whose
  `impl.isCleared` (lifecycle 2.8 and later) or `mCleared` is true, and an `android.view.View` whose
  `mContext`, through `ContextWrapper.mBase`, is a destroyed Activity. Each has `kind` (`activity`,
  `fragment`, `view`, `view_model`), `id`, `class`, `reason` (the field that says so), `retained_bytes`,
  `percent`, `holds` and `path` (as above). A leak whose path runs through another leak (a leaked
  Activity's Views) isn't listed: the leak nearest the root counts it in `holds`. The biggest `top`
  are listed, and `leak_count` counts every leaked object, held ones included. A Fragment created but
  never added also has a null `mFragmentManager`, so it is listed while something holds it; a
  detached View whose Activity is alive, a destroyed Service and a cleared `Lifecycle` aren't checked.
- **Memory artifacts (#686).** What the memory tools keep, on both platforms, is one list:
  `mem_artifacts {device?, bundle_id?, kind?}` answers, newest first, each artifact's `device`,
  `app`, `kind` (`hprof`, `memgraph` or `mem_report`), `tool`, `time` (Unix ms), `bytes` and host
  `path`, with `total_bytes` against `budget_bytes`. `mem_artifact {id}` fetches one: a report as
  `text`, a dump as `base64` when it is within `max_bytes` (1 MiB by default, 16 MiB at most),
  else a `note` to read `path`; `content: false` answers the manifest alone.
  `mem_artifact_delete {id}` removes one (MCP confirms it). `save: true` on `mem_leaks`,
  `mem_vmmap`, `mem_meminfo` and, on iOS, `mem_heap` keeps the tool's report as printed (answered
  as `artifact`); iOS `mem_leaks {save}` also keeps the `.memgraph` (`leaks --outputGraph`, opens
  in Xcode) as `memgraph`. Android's `mem_heap` always keeps its hprof. Artifacts are records of
  the performance store (`records/<device>/<id>/`, 0700 directories, 0600 files, indexed by
  manifest). All devices' artifacts together take at most 4 GiB (`SIMEE_MEM_ARTIFACTS_GB`): adding
  one deletes the oldest first, never the one just added, and `artifact.evicted` names what went.
- **Records.** The dump is kept as a record of the perf store (#664, `sim_core::perf`):
  `<perf root>/records/<AVD name>/<id>/` with the hprof and a `manifest.json`, committed to the
  store's index (`kind: "hprof"`, `device`, `platform: "android"`, `app` the package, `t0` and `t1` in
  milliseconds, `tool: "am dumpheap"`, `format: "hprof"`, `bytes`, `path` the file's name,
  `open_with: "android-studio"`, and a `summary` of `pid`, `process`, `gc_first`, `hprof_version` and
  `id_size`). The perf root is `$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows). `mem_heap` answers `record`:
  the manifest with `path` the hprof's full path on this host and `file` its name; `mem_heap
  {record: <id>}` reads a kept one with no device call. `mem_artifacts` lists them (see
  **Memory artifacts** below), `perf_record_open` opens one in Android Studio and
  `perf_record_delete` or `mem_artifact_delete` removes one. The store's retention (`perf_retention`'s
  `records_gb`, all records together) prunes them after each dump and its permissions apply
  (0700 directories, 0600 manifest); the hprof is made 0600 here, as it holds the app's memory,
  tokens included. Before the pull, a dump is refused if it is bigger than `records_gb` (the store would
  delete a record that big as it added it; raise it with `perf_retention`), or unless the host keeps
  1 GiB free where the store lives, with the sizes and `SIMEE_PERF_DIR` in the error. The hprof opens in Android Studio
  after `hprof-conv`.
- **`mem_history`** has no Android counterpart: it asks who allocated one address, and
  malloc_debug records either stacks without addresses (the `backtrace` dump) or addresses without
  stacks (`record_allocs`). The call fails with that reason (#699).
- **On a device** (#698, API 36 `google_apis` and `google_apis_playstore`, 2026-12-03): the parsers
  are tested on what those images printed (sim-trace's `testdata/androidmem/README.md`), and the
  refusals above are the ones they gave; the research's "What needs a device" has each check.
- **Cost: not yet measured** under the quiet-host protocol (docs/benchmarks.md "Not yet
  measured"). `python3 -I scripts/bench/android-mem.py` measures each call's wall time, output size
  and how long the app was paused.

## UI updates (`ui_updates`)

`ui_updates {device, app, source?, duration_s?, top?, keep_trace?, skips?, causes?, dsym?, mapping?}` measures a running app for
`duration_s` seconds (5 by default, at most 300) and answers which parts of its UI updated: `frames`, `passes`
(update passes), `updates`, `skips`, `update_ms`, the `top` nodes (50) that re-ran most,
each `{name, file, line, updates, skips, total_ms, causes}`, `truncated` (nodes not listed),
`per_frame` and `limits`, what the source couldn't see. A field the source can't measure is null,
never 0. Every window is kept as a `ui_updates` record of the [performance store](#performance-store-perf_)
over the time `[t0, t1]` the window covered; `record` is its id, or null with the reason in
`limits`. The caller drives the app (`tap`, `swipe`) from another connection while the window
is open. Each platform has its own sources and its own default.

### UI updates on Android

Both sources are for Compose:

- **`inspector`** (the default; at most 300 s): simee's agent attached to the app's runtime counts
  every restartable composable's updates and skips. It needs a debuggable app (or root). A
  minified app is read through its R8 `mapping.txt`, given as `mapping`. No times or causes.
  [research/compose-inspector.md](research/compose-inspector.md).
- **`trace`** (at most 120 s): the Compose runtime's own trace sections in a Perfetto capture,
  with nothing added to the app: passes, frames, per-frame work and update time from any Compose
  app, and per-composable counts, times and causes when the app bundles `runtime-tracing`. No
  skips. The window opens when `perfetto` starts, after the app's own tracer is turned on.
  An app that bundles Compose up to 1.12's tracer without `libtracing_perfetto.so` gets it pushed:
  `SIMEE_TRACING_PERFETTO` names a copy, else the one `emu -provision-tracing <version>` fetched
  (the app's answer names the version; the result's limits say how to fetch it). [research/compose-trace.md](research/compose-trace.md).

### UI updates on iOS

`ui_updates` counts SwiftUI view body evaluations of one running app over a window: the iOS
counterpart of Compose recompositions, in the result Android's `ui_updates` answers with. How it
was found and measured is in docs/research/swiftui-updates.md.

- **`source: "trace"`** (the default). SwiftUI's dependency graph, AttributeGraph, can trace its own
  updates, but only when asked from inside the app. `launch {bundle_id, ui_trace: true}` inserts a
  small library (`crates/sim-api/native/uitrace.c`, built on first use with the device's simulator
  SDK and cached) that does nothing until asked: no thread, no timer, tracing off. `ui_updates`
  then has the app start a trace, waits `duration_s`, has it stop, reads the trace
  (`sim_core::agtrace`) and removes it. The window is the trace's own, from the app's start to its
  stop on the app's clock. `skips: true` or `causes: true` (iOS) starts the trace at level 3
  (AttributeGraph's `AG_TRACE=3`: about 2.7 times the bytes) and fills them from its input-write and
  invalidation events. A **skip** is a parent evaluation that wrote no new input for a child that
  already existed: SwiftUI counts none of its own, and a child whose body ran for another reason
  (observation) still has skips, so `updates + skips` is not the parent's evaluations. A view that
  was only skipped has a row with 0 updates. `causes` are classes, not property names, which the
  trace doesn't carry: `@self (parent V)` (the parent's evaluation wrote its input), `external
  input #id` (an input written outside any body: a state box, a publisher), `observation` and
  `initial evaluation`. Without either flag both stay null/empty and `limits` says how to ask. An
  app launched with an older tracer is told to launch again with `ui_trace`. It works on debug and release builds and on system apps, in any device
  set, and needs no Xcode tool beyond the SDK's compiler.
  - An app launched without `ui_trace` is refused with that fix; so is a process with no SwiftUI
    in it. A running app keeps its environment, so `ui_trace` restarts it. `relaunch: true` does
    that restart for you: `ui_updates` terminates an untraced app and launches it again with the
    tracer, the arguments it ran with and its inserted libraries and shaper profile (a shaped app
    stays shaped), then measures the new process. Its state is reset and the window starts right
    after launch; the result says `relaunched: true` and `limits` says so. A relaunch makes the call
    `launch`'s class (Danger), so a read-only MCP client can't make it; two relaunches of one app
    take turns, and the second measures what the first launched.
  - Counts are exact: on the research note's sample app they equal the app's own, view by view.
    `total_ms` is the time inside a view's evaluations, what they pulled included; `update_ms` is
    the time in outermost evaluations; `passes` are the view graphs' update passes that evaluated a
    body, and `per_frame` folds the passes of one frame together.
  - Names are SwiftUI's own type names, generics included and the module left out (`Row`,
    `Button<Text>`), so framework views are rows too, and two types of one name are one row
    unless the tracer lists the app's modules. Then the app's views carry `module` and `app: true`;
    other views have `app: false` and `module` null, except the framework row of a name the app also
    declares, whose `module` is the framework module that declares it (`"SwiftUI"`, or
    `"SwiftUICore"` for a type declared there). Such a name is two rows only where the app's body returns a type
    only the app declares, else one row, the app's. A type declared in an `extension` is listed as
    `Inner`, not `Outer.Inner`.
  - `frames` counts the app's Core Animation `Commit` signposts in the trace's span, from one
    `log stream --signpost` in the device that `ui_updates` attaches before the trace starts and
    stops after it ends; `per_frame` then has one entry per commit. A commit is not yet confirmed
    as a displayed frame, and commits may outnumber them (`limits` says so). When the stream
    can't start, the window still answers, with `frames` null and the reason in `limits`.
  - `file` and `line` are an app view's `var body` line, from the build's dSYM: `dsym` (a `.dSYM`
    bundle or its DWARF file on this host), else `<Executable>.dSYM` beside the executable in the
    bundle (where `swiftc -g` and `dsymutil` write it), else `<App>.app.dSYM` beside the app, else
    the one Spotlight indexed for the executable's UUID (Xcode's DerivedData), each checked for that UUID.
    Only types with a SwiftUI `View` conformance count, so a model's `var body: String` is never a
    view's line; `private` and `fileprivate` views and nested types of generic types are found by
    name. A framework's view, a stripped release build without a dSYM, a type local to a function,
    a body in a constrained extension or another module's extension, and a name two of the app's
    types share (two files' private types of one name included) stay null; `limits` says how many
    were filled and why the rest weren't. The symbols are read once per build.
  - Without `skips` or `causes`, `skips` and `causes` are null or empty: `limits` says why.
- **`source: "instruments"`** records Instruments' SwiftUI template with
  `xcrun xctrace record --template SwiftUI --device <udid> --attach <pid>` and reads the exported
  `swiftui-updates` and `swiftui-update-groups` tables. It needs no `ui_trace`, and it fills `causes`
  (the export's root causes). `xctrace` only sees the default device set, so a device of another
  set is refused; so is a pair known never to finish saving (Xcode 26.6 with an iOS 26.5
  simulator). The recording has `duration_s` (rounded up to a second) plus 180 s to stop and
  save; past that it is stopped and the call fails. Recording a simulator this way has not been
  verified on a device yet (#724).

The app's work is the caller's to drive (`tap`, `swipe`) from another connection while the window
is open. One window at a time per app, across processes (an agent through `simee mcp` and the
desktop panel each run their own server): a second call on an app whose window is open is refused
at once ("a ui_updates window is already open on this app"), not queued, since a window can last
300 s. A window holds a file lock on `<pid>.window` in the directory it shares with the app; the
kernel drops it when its holder exits. When the app doesn't answer `start` within 5 s or `stop`
within 15 s, the call fails and a `stop` command stays, so the app stops tracing once its main
thread is free.

Each window, from either source, is kept as a `ui_updates` record of the performance store
(`perf_records {kind: "ui_updates"}`; tool `simee` for the trace, `xctrace` for Instruments), and
`record` is its id. When the store can't keep it, `record` is null and `limits` says why.
With `keep_trace: true`, the trace the window was read from is kept in the record's directory
too, instead of being removed: the app's `.ag-trace` as `ui_updates.ag-trace`, or the Instruments
recording as `ui_updates.trace` (open it in Instruments). `trace_file` in the result is its path,
and the manifest's `summary.trace_file` its name; it counts toward the record's `bytes` and goes
with the record (`perf_record_delete`, retention). When it can't be moved there, `trace_file` is null
and `limits` says why.

## Method trace (`method_trace`)

`method_trace {device, app, duration_s?, top?}` (Android) traces a running app with ART's instrumentation
(`am profile start --streaming`, then `stop`) for `duration_s` seconds (3 by default, at most 8) and counts
every method entry, so the calls are exact where `ui_updates` counts restart groups. It answers `calls`,
`composable_calls`, the `top` (30) `composables` by calls, the `top` `methods` by total time, each
`{name, signature, file, calls, total_ms, self_ms, cpu_ms, threads}` (thread names, or ids the trace
never named), `composables_truncated` and `methods_truncated` (not listed), every `threads` entry's calls,
`trace_bytes`, `exact` (false when the read was cut) and `limits`. A composable is a method that takes the Compose
compiler's `Composer` and isn't the runtime's own code; a minified build lists its obfuscated names (retracing
through `mapping` is not built for this method). A call that skips is still a call.

The app must be debuggable or carry `<profileable android:shell="true"/>`: any other app makes ART write an
empty file and no error, which the call reports as what it needs. The trace is about 25 to 30 MB a second,
written on the device, read back over one `adb exec-out cat` (at most 256 MiB, parsed in memory) and removed
from both; nothing is kept. Traced code runs slower, and the times with it. Over MCP it is a task. The
format and the reader are `sim_core::art_trace`; docs/research/compose-method-trace.md has the measurements
and what is not yet measured.

## App preferences (`prefs_*`)

One typed API over Android SharedPreferences and DataStore preferences and iOS user defaults,
with no SDK in the app (`crates/sim-api/src/prefs.rs`). Both backends are implemented: iOS
(`prefs/ios.rs`, on a macOS host) and Android (`prefs/android.rs`, over adb; see "On Android"
below and [docs/android.md "App preferences"](android.md#app-preferences)).
`defaults_read` and `defaults_write` are deprecated (#177; see "Deprecated methods"): use
`prefs_read` and `prefs_write`.

**Stores.** `prefs_stores {device, bundle_id}` lists the app's stores as
`{id, kind, name, bundle_id, platform}` (`bundle_id` is the Android package name on Android); the
other methods name a store by its `id`:

| kind | Platform | id | Holds |
| --- | --- | --- | --- |
| `shared_preferences` | Android | `shared_prefs/<name>.xml` | string, int, long, float, bool, string_set |
| `datastore` | Android | `datastore/<name>.preferences_pb` | string, int, long, float, double, bool, string_set, data (DataStore 1.1's `byteArrayPreferencesKey`) |
| `app_domain` | iOS | the bundle id | string, int, long, float, double, bool, date, data, array, dictionary |
| `app_group` | iOS | the suite, `group.…` | as `app_domain` |
| `domain` | iOS | any other domain name | as `app_domain` |

**Values.** Every value travels with its type, `{"type": <type>, "value": <value>}`, so an `int`
comes back an `int` and a `long` a `long`:

```text
{"type": "string", "value": "Ada"}
{"type": "int", "value": 3}                       32-bit
{"type": "long", "value": 9007199254740993}       64-bit
{"type": "float", "value": 0.1}                   32-bit; also "NaN", "Infinity", "-Infinity"
{"type": "double", "value": 2.5}                  64-bit; the same three strings
{"type": "bool", "value": true}
{"type": "string_set", "value": ["a", "b"]}       sorted, each string once
{"type": "date", "value": "2026-11-27T10:00:00.25Z"}   ISO 8601 in (any offset), UTC out, to the nanosecond
{"type": "data", "value": "AAEC"}                 standard base64
{"type": "array", "value": [{"type": "int", "value": 1}]}
{"type": "dictionary", "value": {"k": {"type": "bool", "value": true}}}
{"type": "unsupported", "value": {"native": "integer", "raw": "18446744073709551615"}}
```

An array's elements and a dictionary's values are typed values too, nested to any depth.

- **iOS keeps no width.** A plist has one integer and one real, so an iOS store reads every
  integer as `long` and every real as `double`, whatever wrote it: `int` and `long` write an
  integer, `float` and `double` a real.
- **`unsupported`** is what a store holds that no type here holds exactly: a plist integer past 64
  bits (Swift's `UInt64.max`), a SharedPreferences `<double>` or `<null>` element that another
  tool wrote (Android's own API writes neither). It carries the platform's name for the type
  (`native`) and the text as stored (`raw`). It is read-only: a write or batch op naming it is
  refused.

`prefs_read {device, bundle_id, store?}` answers `[{store, values: {<key>: <typed value>}}]`. With
`store`, an unreadable store fails the call. Without it, every store of the app answers on its own,
`{store, values}` or `{store, error}`, so one unreadable store doesn't hide the others. On iOS a read decodes the store's plist on the host (well under a millisecond, no spawn); cfprefsd writes an app's own changes to disk about every 10 s, so `fresh: true` asks cfprefsd instead (one in-device call, about 180 ms).

**Writes.** `prefs_write {device, bundle_id, store, key, type, value}` and `prefs_delete {device,
bundle_id, store, key}` answer `{store, key, visible, app, note?}`. A write is refused before
anything is written when the value isn't exactly of its type (a fraction for an `int`, a number
past its range, a string for a `bool`, an untyped array element) or the store can't hold the type
(a `double` in SharedPreferences, a `string_set` on iOS); errors name the value (`value[2].value`,
`ops[1].value`).

- `visible`: `now` when the app sees the write at once (a running app it reached, or an app that
  wasn't running, or was stopped for the write, and reads it when it starts), or `after_relaunch`
  when a running app sees it only once relaunched.
- `app`: what was done to the app for the write: `untouched` (it wasn't running, or the write
  reached it where it runs), `stopped` (it was running and was stopped for the write; it stays
  stopped), or `relaunched` (stopped, written, launched again).
- `note` says why when the app was stopped or sees it only after a relaunch.

On Android a running app keeps its preferences in memory and writes the whole copy back on its
next `apply`/`commit` (SharedPreferences) or update (single-process DataStore), over a write made
under it. So an Android write can't promise `after_relaunch` to a running app: it stops the app,
writes, and says whether it relaunched it.

**On Android** ([docs/android.md "App preferences"](android.md#app-preferences): what each method
reaches, why a write stops the app, the feed, apps that aren't debuggable) the stores are files in
the app's data dir, reached the way the app-file methods reach it: `run-as <package>` for a debuggable app, else root where the image has it (adbd root or
`su 0`); `adb root` is never run for preferences, and a release app on a production image is
refused with the reason. A SharedPreferences store is `shared_prefs/<name>.xml`, read and written
as Android's `XmlUtils` does (`<null>`, `<double>` and the other elements Android's API never
writes read as `unsupported` and are written back as they were); a DataStore store is
`files/datastore/<name>.preferences_pb`, DataStore's `PreferenceMap` protobuf. While a
`<name>.xml.bak` exists the store reads as the backup, since that is what the app loads (Android
renames the file aside while it rewrites it). Each read or write call opens one adb shell in the
data dir and reads the files back as base64 through it.

A write is `stopped` mode. A write that changes nothing (deleting a key that isn't there, a value
the key already has) touches neither the file nor the app and answers `app: "untouched"`.
Otherwise, if the app runs, it is stopped (`am force-stop`) and the store read again, since its
last `apply` may have landed; the ops are applied, the file is written atomically (a temp file
beside it, renamed over it, keeping the owner, mode and SELinux label it had), a stale
`<name>.xml.bak` is removed (the app would restore it over the write), and the app is launched
again: `app: "relaunched"`, or `"stopped"` with a note when the launch failed. An app that wasn't
running is left alone. `visible` is always `now`.

`prefs_watch` on Android keeps one adb shell open in the app's data dir and polls it every 250 ms
for the `cksum` of each store file (one round trip, nothing read back); a store whose checksum
moved is read and diffed per key. A file caught mid-write (it doesn't parse, or only its backup is
there) is read again on the next poll, so a write in progress is never reported as keys removed.
When the shell ends and can't be opened again (the device stopped), the feed ends.

**Batches.** `prefs_batch {device, bundle_id, store, ops}` takes `{key, type, value}` sets and
`{key, delete: true}` deletes and is all or nothing: every op is checked first (each key at most
once), and the backend then writes the store once with all of them, or fails with none applied.
On iOS, if cfprefsd's final synchronize fails after the keys were handed to it, the error names the
keys sent and says some may already be live in the running app.
It answers `{store, keys, visible, app, note?}`.

**Watching.** `prefs_watch {device, bundle_id, store?, cursor?, wait_ms?, stop?}` works like `logs`'
`stream`: the first call (no `cursor`) starts a feed of the app's stores (or one) in the process
that answers (a `simee serve` keeps it between commands) and returns `{cursor, events: []}`. A call
with that cursor returns the changes since, oldest first, and the next cursor:

```text
→ {"method": "prefs_watch", "params": {"device": "pixel", "bundle_id": "com.example", "cursor": "3:0", "wait_ms": 30000}}
← {"id":null,"ok":true,"result":{"cursor":"3:2","events":[
    {"store":"shared_prefs/com.example_preferences.xml","key":"launches","old":{"type":"int","value":3},"new":{"type":"int","value":4},"at":"2026-11-27T10:00:01Z"},
    {"store":"shared_prefs/com.example_preferences.xml","key":"token","old":{"type":"string","value":"x"},"new":null,"at":"2026-11-27T10:00:02Z"}]}}
```

- `old` is `null` for a key that was added, `new` for one that was removed; a write that changes
  nothing reports nothing. Changes come from whoever made them: the app, these methods, another
  tool.
- A feed's own thread takes changes as the backend sends them, so a call returns what has
  arrived. With nothing new, it waits up to `wait_ms` (at most 60000) for a change. Callers
  sharing a feed don't hold each other up: one waiting doesn't delay another's read.
- `missed: <n>`: the feed keeps the latest 16 MiB of changes (by their values' sizes), and `n`
  older ones went unread.
- `reset: true`: the cursor isn't this feed's (it stopped and another started); the new cursor
  starts now, and changes in between may be lost, so read the store again.
- `ended: true`: the feed has ended, because the device stopped or nobody read it for 5 minutes
  (it then drops what it kept). A call with its cursor still gets what it had; a call without a
  cursor starts a new feed.
- To follow a store from a known state: `prefs_watch` first, then `prefs_read`, then poll with the
  cursor; a change made during the read is in the feed.
- `stop: true` with a cursor ends that feed now instead of after 5 idle minutes, and answers
  `{cursor, events: [], ended: true}`; it never starts a feed. Only the cursor's own feed stops (a
  cursor from an older one stops nothing), and anyone else reading it gets `ended` and starts anew.
  The desktop's Preferences pane does this when it hides, its app changes or its device does.

## App databases (`db_*`)

An app's SQLite databases (Room, Core Data stores, GRDB, raw SQLite) through the platform's own
`sqlite3 -json`, with no SDK in the app (`crates/sim-api/src/db.rs`, #185). On iOS the host's
`sqlite3` reads the app's containers in the device's data directory; on Android the guest's runs
as the app's own uid through `run-as`, so the app must be a debuggable build. `sqlite3` needs
`-json` (SQLite 3.33) and `-safe` (3.37): macOS's has both, and Android system images have them
from API 34; an older one is named in the error.

**Listing.** `db_list {device, bundle_id}` answers `[{path, name, container, bytes, wal_bytes}]`:
every regular file whose header is SQLite's (symlinks aren't followed; `-wal`, `-shm` and
`-journal` files go with their database). `path` is what the file methods (`ls`, `read`) take:
relative to the device's data directory on iOS, in the app's data container or an app group's
container the app is entitled to (`container` is `data` or the group's id); relative to the
device's `/` on Android, in `data/user/0/<package>`. `wal_bytes` is the database's `-wal` size
when it has one. The other methods take one of these paths; a path outside the app's containers,
with `..`, or that a symlink takes out of the container is refused.

**Tables.** `db_tables {device, bundle_id, path}` answers each table and view (not SQLite's own)
as `{name, type, sql, columns: [{name, type, not_null, default, pk}]}`.

**Reads.** `db_query {device, bundle_id, path, sql, params?, limit?, if_changed?}` answers
`{columns, rows, row_count, truncated, token}`: `columns` in the result's order (a duplicate name kept),
each row an array in that order, at most `limit` rows (500 unless asked, at most 10000;
`truncated` says there were more). `sqlite3`'s output goes through `head`, so a query over a large
table stops once the limit is passed. A query that returns no rows has no `columns` (sqlite3
prints nothing for it). With several statements, the first one's result is answered, with
`other_sets` counting the rest. Values are JSON as `sqlite3` prints them: integers, reals (an
infinite one as the string `"Infinity"`), text and null; a blob comes back as `sqlite3`'s text of
its bytes, so select `hex(column)` for its exact bytes.

- **Read-only.** The database is opened with `-readonly` and `PRAGMA query_only`; a write is
  `sqlite3`'s "attempt to write a readonly database".
- **Live and consistent.** A read opens the live database, so SQLite's own locking, which the
  app's process shares (the host's file locks on iOS, the guest's kernel on Android), makes it
  consistent with what the running app has committed, rows still in the WAL included.
  `snapshot: true` reads a copy instead and holds no lock on the app's files while the query runs:
  the database, then its `-wal`, are copied (into a temporary directory on the host on iOS, the
  app's `cache/` on Android) until the main file's size and modification time and the WAL's header
  are the same after the copy as before (a checkpoint or a WAL restart in between starts it over,
  up to 5 times); the `-shm` is never copied, SQLite rebuilds it from the WAL. The copy is removed
  when the read ends.
- **Safety.** `sqlite3` runs with `-safe` (no `ATTACH`, no `.shell`, no file functions) and
  `-bail`; SQL that starts with `.` (a dot-command) is refused. A statement waits up to 5 s for
  another connection's lock.
- **Parameters.** `params` binds `?1`, `:name`, `@name` or `$name` with `.parameter set`, never by
  pasting into the SQL: `{"1": 5}` is `?1`, `{"name": "x"}` is `:name`, and a key may carry its
  own prefix. A value is null, a boolean (1 or 0), a number, a string, or `{"base64": …}` for a
  blob.

**Changes (the live view).** Every `db_query` answer carries a `token`: the database's and its
`-wal`'s size, inode and modification time, a checksum of the WAL's 32-byte header and one of the
`-shm`'s first 48 bytes (the WAL index's header, which moves on every commit), read on the device
before `sqlite3` opens the file (so a commit during the read moves the next token). Pass it back
as `if_changed` with the same `path` and `sql`: it covers the files, not the query, so a token
from another query or database answers `unchanged` just as well. While those readings are the same, the call runs only a few `stat`s (no `sqlite3`) and
answers `{unchanged: true, token}`; once the app commits (a WAL append, a checkpoint, a WAL
restart, or a rollback-journal write to the main file) it reads as usual and answers the new
token. Nothing is kept between calls, so any number of pollers cost nothing while they don't
poll. The token says the files changed, not that the query's rows did: a commit to another table
moves it too. Only the `-shm`'s header is covered: readers (`db_query` itself) write their read
marks past it, at byte 96. A database replaced by a rename changes its inode. SQLite's
`PRAGMA data_version` isn't used, since it counts changes one connection saw and every call is
its own connection. `token` is `null` when the system can't read the files' times (no `stat`), and
then `if_changed` always reads. The MCP server's
[`simee://devices/{device}/db/…` resource](mcp.md#resources) is a subscription built on this.

**Writes.** `db_exec {device, bundle_id, path, sql, params?}` runs the SQL against the live
database and answers `{changes, columns, rows, truncated, app, running, through, note}`:
`changes` is how many rows its statements changed (SQLite's `total_changes()`, triggers
included), `rows` what a `RETURNING` clause gave (at most `limit`). `last_insert_rowid` isn't
answered, since binding a parameter inserts a row of its own; use `RETURNING`. The write goes
through SQLite's own locking (`through: "sqlite_locking"`) beside the running app, which reads
the new rows on its next query, but whose caches don't see a write from another process: Room's
observers (Flow, LiveData) don't fire, and Core Data keeps the objects it already fetched until it
refreshes them. On Android, `stop_app: true` runs `am force-stop` first (`app: "stopped"`);
otherwise `app` is `untouched` and `running` says whether the app ran. On iOS, `terminate` the
app first to have it start from the new rows; `stop_app` is refused there. The MCP server marks
`db_exec` destructive.

## Streams (`stream_*`)

`stream_start` publishes a device's screen as H.264 over WebRTC to a WHIP endpoint (a media
server such as MediaMTX, which browsers then play over WHEP). It returns once the first frame is
encoded and the WHIP session is connected (the shape below; the values are placeholders):

```text
→ {"method": "stream_start", "params": {"device": "iPhone 17", "whip_url": "http://127.0.0.1:8889/sim/whip"}}
← {"id":null,"ok":true,"result":{"stream_id":"stream-1","whip_resource":"http://127.0.0.1:8889/sim/whip/1f0c…","lease_ttl_s":30,"device":"5B0E…"}}
→ {"method": "stream_status", "params": {"stream_id": "stream-1"}}
← {"id":null,"ok":true,"result":{"stream_id":"stream-1","state":"running","stages":[{"stage":"requested","ms":0.0},
    {"stage":"first_encoded_frame","ms":…},{"stage":"whip_connected","ms":…}],"stats":{"fps":…,"keyframes":…,"pli":…,…},…}}
```

- **`input: true` needs a server that carries data channels.** MediaMTX refuses the offer (`406
  unsupported media 'application'`, docs/streaming.md "Input over a data channel"), so the
  `stream_start` fails; leave `input` off for a MediaMTX endpoint.
- A stream lives in the process that started it: run `simee serve` (the CLI forwards to it) or
  the MCP server. One stream per device and WHIP URL; a second is refused with the first's id.
- **Leases.** `stream_status` renews a stream's 30 s lease; a stream nobody renews is stopped
  (its WHIP resource deleted), so a client that crashed leaves nothing running. `streams` lists
  without renewing. A stream that ended on its own (the peer disconnected, the device went away)
  stays listed, `state: "ended"` with its `reason`, until its lease lapses.
- **Stopping.** `stream_stop` ends the encode loop, sends the WHIP DELETE and returns the last
  status with `deleted`.
- **Errors.** A URL the publisher refuses (`https`, plaintext to a host that isn't loopback, not
  http), a device that isn't booted, the WHIP server refusing the token (401/403), `audio: true`
  (#265), and a build without an encoder (a Linux `simee` built without `--features openh264`, or an iOS device on a Linux host) fail `stream_start`, leaving nothing
  running. The token is never echoed.
- **Input.** `input: true` offers the `simee-input` data channel; its events reach the device's
  `touch`, `key`, `type`, `button`, `rotate`, `fold` and `swipe`, mapped from the stream frame to
  device pixels. docs/streaming.md, "Streams from the API", has the mapping and the limits.

## Recordings (`record_*`, `recordings`, `recording`, `recording_delete`)

`record_start` records a device's screen (#1040, epic #1031; the design is
[design/record-playback.md](design/record-playback.md)). A recording is one directory,
`recordings/<device>/<id>/`, under the performance store's directory (`$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows)), `<id>` being `rec-<UTC yyyymmddThhmmss>-<4 hex>`:

```text
manifest.json       versioned; `state` recording, finalizing, complete or partial; rewritten after every segment
events.jsonl        markers (`record_mark`), one JSON object per line, `t` in ns from the recording's origin; events.idx seeks in it
video/init.mp4      ftyp + moov with the avcC, written at the first IDR
video/seg-000000.m4s ...   one moof + mdat per segment: about two 1 s GOPs, cut at an IDR
video/index.jsonl   {seq, t_ns, end_ns, bytes, idr_t_ns: [...], samples} per sealed segment, written after its segment
```

```json
→ {"method": "record_start", "params": {"device": "Pixel_9"}}
← {"ok": true, "result": {"id": "rec-20261130T121500-a3f9", "lease_token": "…", "state": "recording", "shared_encoder": false, "device": "emulator-5554", "lease_s": 120, "fps": 30, "max_size": 1280}}
→ {"method": "record_status", "params": {"id": "rec-20261130T121500-a3f9", "lease_token": "…"}}
→ {"method": "record_stop", "params": {"id": "rec-20261130T121500-a3f9"}}
```

- **One encode.** A recording subscribes to the device's shared encoder (docs/streaming.md, "One
  encoder per device"): beside a stream or another recording in this process it adds no encode. It
  takes the encoder's `fps` and `max_size`; `video` asking for others than the running encoder's is
  refused with what is in force (a recording must not silently change a stream's size). The GOP is
  1 s, and a take's `shared_encoder` says whether another consumer's encoder fed it; the ring's
  (`record_ring`, and the manifests `record_save` writes) says whether its encoder has fed anything
  else while it ran, and stays true once it has (#1814).
- **Times.** Every `t` in a recording is nanoseconds from `clock.origin_mono_ns` in the manifest
  (the host's monotonic clock: `CLOCK_UPTIME_RAW` on macOS, `CLOCK_MONOTONIC` elsewhere), so each is
  non-negative and readable without the clock section. A sample's time is its capture time: the
  first unit's arrival, less its encode time, and the encoder's own presentation times after it.
  `video.offset_ns` is the first sample's time, and a segment's `tfdt` (90 kHz ticks) is its first
  sample on this clock (`video.tfdt_base_ns` is 0).
- **Two backends on Android (#3436).** `record_start` and `record_stop` take `backend: auto|native|stock`.
  Native is the above. Stock runs `adb shell screenrecord --bit-rate <b> --size <WxH> --time-limit 180
  /data/local/tmp/simee-rec-<id>-<n>.mp4` on the device, starts file `n+1` when file `n` ends at its limit,
  and on `record_stop` sends the running one SIGINT (so it finalizes), pulls the files, remuxes them with
  the host's ffmpeg (`-c copy`, no re-encode; the answer is an error naming ffmpeg when the host has none)
  and cuts them into the same 2 s fMP4 segments, so `record_status`, `recording_frame` and the exporters
  read both alike. `auto` takes stock on an emulator whose AVD has no simee display socket (the stock
  emulator). A recording stops on the path that made it, and both answers carry `backend_used`. Stock has
  no lease (`lease_token` and `lease_s` are null), no shared encoder and no events, logs or audio tracks;
  `video.max_size` and `video.bitrate` are taken, `video.fps` isn't; frame times are the device's own,
  so the parity harness leaves the timing fields out. The pulled files are cut at `record_stop`, so
  `record_status` shows no segments until then, and a process that dies first leaves a `partial` recording
  with no video (the files on the device are left in `/data/local/tmp`).
- **Leases.** `record_start` answers with a random `lease_token`. Only `record_status {id,
  lease_token}` renews the lease (`lease_s`, default 120, at most 86400; 0 is no lease): a status by
  `device`, or by `id` without the token, only reads, so a poller can't keep an abandoned recording
  alive, and a wrong token is an error. A lapsed lease stops the recording (`lease_lapsed` in its
  `warnings`), finishing its files. The token is never echoed by any other call.
- **Where it lives (the owner, #1064).** A device has at most one recorder owner process, found
  through `recordings/<device>/owner.lock` (held for as long as it records) and `owner.json`
  (`pid`, start, socket, build; ignored when no process holds the lock, so a killed owner's file
  is stale). The process that starts the first take on a device is its owner (`simee serve`, the
  desktop, `simee mcp` or the CLI: `simee record start` records in the foreground until Ctrl-C);
  every other process sends `record_start`, `record_stop`, `record_status`, `record_mark` and
  `recording_delete` to it on `recordings/<device>/owner.sock` (owner-only; a short path in the
  temporary directory when the device's is too long for a socket). So a second `record_start`
  from another process is a second take in the owner's one encoder subscription, and
  `record_stop` from the client ends the owner's take. These methods never use the server
  forwarding handshake (`forwards` says no for them, as for the methods in `IN_CALLER`, and they
  are not in it): the lock names the owner, whichever process that is. `recordings` and
  `recording` read files and run in the caller. A take ends at `record_stop`, its lease or its
  owner's exit; the owner lets go of the device with its last take. An owner that is killed
  releases the lock with the process: its takes read `partial` (`warning: crashed`) after the
  next read, and the next starter becomes the owner. A Windows process records and holds the
  lock but serves no one (the owner's named pipe isn't built): another process's call to it says so.
  A start is never run in a process that has let go of the lock, and a stale `owner.json` is not
  an owner (its process must exist).
  `recording_delete` refuses any recording whose manifest is still `recording` or `finalizing`.
  Another process's lines (events, flows) reach the owner through an internal `record_feed
  {device, track, mono_ns, line, dropped?}` (not a method: not in `help`, not an MCP tool) from
  a bounded queue per device and track that never makes the caller wait; a full one drops its
  oldest line and the recording says `gap:<track>` in `warnings` (for flows with the count, `gap:network (3 flows lost)`, and the network track's `dropped`). A stop waits up to 2 s for the flows queued before it, no more, and leaves later ones for the device's other takes. `sim_api::feed_recording` is
  the call the dispatcher's event hook (#1041) uses; `mono_ns` is the host's monotonic clock, so
  each recording maps it to its own time.
- **Guest rotations (Android, #1344).** While a take or ring records an Android device, its
  owner holds a display connection of its own that asks emu for `rotates`, so each rotation the
  guest makes (auto-rotate, an app's orientation, the `rotate` method) arrives as an `EMUO` record
  and becomes an `events.jsonl` line `{"track": "device", "type": "rotate", "src": "guest",
  "args": {"rotation": 90, "from": 0}}` in degrees clockwise, stamped when the record arrived
  (within a tenth of a second of the turn: the connection asks for 10 frames a second, 16 pixels
  wide, and reads none). Where the guest is when recording starts is the baseline, not an event.
  A `rotate` call shows twice: the call (`src` `api`) and the turn it caused (`src` `guest`). A
  device whose display socket can't be reached records without them. An emulator that restarts
  mid-recording ends the connection; the next take or ring on the device opens one to the
  restarted emulator, whose first record is a new baseline (#1524).
- **Network track.** A proxy `network_inspect` starts (iOS and Android) hands each flow it logs
  to whoever records the device, in this process or through `record_feed` to the owner's, looked
  up per flow, so a recording started after the proxy is picked up at its next flow and a proxy
  nobody records copies nothing. The flow is appended to `network/flows.jsonl` when it completes:
  `t` its start on the recording's clock (the proxy stamps `sim_hostclock::mono_ns` on the
  exchange, so it is exact, not through the wall clock), `end` its end, then `method`, `url`
  (a tunnel's `host:port`), `status`, `bytes_in`, `bytes_out`, `ttfb_ms` and the request's
  `headers` as sent: redaction happens when a row is read (`recording_events`,
  `recording_export`), as for events. A flow that began before the recording and ended in it is
  cut to `t` 0 and has `clipped: true`; one that ended before it isn't written. The manifest's
  `tracks.network` has the `count`, `bodies: false` and `kind`: `inspect` once a decrypted
  request is in it, else `proxy` (connections and tunnels by host).
  Each line has the flow's `seq`. A WebSocket is written twice: at its upgrade (the handshake's
  duration) and, when it closes, again with the same `seq` and `t` and `closed: true`, whose `end`,
  `bytes_in` and `bytes_out` span the socket. A HAR export keeps one entry per `seq`, the closed row;
  `recording_events` and a bundle's `network/flows.jsonl` carry both rows (a bundle's `count` counts
  them), so a reader that wants one per socket keeps the `closed` row.
- **Logs track.** With `logs` (the default) a take reads each of the device's log sources
  (`logcat`, `unified-log`) on a thread of its own into a 4 MiB staging queue, and writes it once
  a second to `logs/<source>.jsonl`: `{t, src_t, lvl, tag, pid, msg}`, `t` the line's own stamp
  mapped onto the recording clock (logcat's guest monotonic time through the guest's clock pair,
  a wall time through the recording's clock snapshots, the unified log's `machTimestamp` through
  the host's timebase) and `src_t` that stamp as it came. A stamp more than 2 s from when the line
  was read is written at its arrival with `clock_skew:<source>` in `warnings`, and one with no
  mapping yet with `clock_unmapped:<source>`. Logcat's multi-line messages, and a compact-style
  unified-log message's continuation lines, are one row. The reader never waits for the disk: a
  writer that falls behind drops the oldest staged lines and the take says `gap:logs`. A line
  stamped before the recording began isn't written. The manifest's `tracks.logs` names each
  source while the take runs (`source`, `file`, `clock`) and its `count` when it ends; stopping
  the take stops its sources. A source that can't start is `error: logs: <why>` in `warnings`,
  and the take records without it. The sources (#1043): an Android device's `adb logcat -v
  threadtime,monotonic,usec` (`clock: guest-monotonic`) and an iOS device's `log stream --style
  ndjson` in its launchd namespace (`clock: host-ticks`).
- **Guest clock.** Before an Android take's logs start it reads the guest's `CLOCK_MONOTONIC` 8
  times in one persistent `adb shell` (the kernel's timer list, through `su 0` when the shell user
  can't read it), each read bracketed by the host's monotonic clock, and keeps the tightest
  bracket at its midpoint: the manifest's `clock.guest` (`kind: "adb-pair"`, `monotonic_pair`
  with `bracket_ns` and `reads`). Logcat stamps map through it. `record_stop` reads a second pair
  (`clock.guest.stop_pair`); when the two are at least a minute apart and disagree by more than
  1 ms per minute plus half of each bracket, `warnings` gets `clock_skew:guest`. A pair that can't
  be read is `error: guest clock: <why>`, and the take's logcat lines are then placed on arrival
  (`clock_unmapped:logcat`). The read needs root: the timer list is closed to the shell user, so
  it goes through `su 0`, which `google_apis` images have and `user` and Play Store
  (`google_apis_playstore`) images don't. On those every take and ring gets `error: guest clock`
  and `clock_unmapped:logcat`, and its logcat lines sit where they arrived (adb's latency late,
  typically milliseconds) rather than where the guest stamped them. A guest-side reader that
  needs no root is a follow-up. A KVM host has only this pair; on Hypervisor.framework emu's console
  also answers `clock vtimer` with the guest counter's offset (docs/android.md "Guest clock").
- **Quota and the transcode queue.** `recordings/` is capped per host at `SIMEE_RECORDINGS_QUOTA`
  (bytes, or a number with K, M, G or T; default 10 GiB). When a take starts, and when one ends,
  the owner deletes recordings that aren't pinned (`keep: false`: a `ring_save` or trigger's clip,
  or a take started with `keep: false`), oldest first, until under it; it never deletes a pinned
  recording, one that is `recording` or `finalizing`, or one whose video is `transcoding`. When
  that isn't enough `record_start` fails with `quota: <used> of <limit>; delete a recording or raise
  SIMEE_RECORDINGS_QUOTA`. Finished video waiting for the transcode (`video.state` `segments` or
  `transcoding`, not `transcode_off`) has a ceiling of 4 GiB of its own: over it `record_start`
  fails with `transcode backlog: N recordings (X GiB) waiting; the worker runs at background
  priority`. The queue is the directories, and `recordings/transcode.lock` makes it one job at a
  time per host: a worker holds it while the queue isn't empty, rescans after each job, and a
  process that can't take it leaves the queue to the holder. `simee serve` and the desktop scan
  at startup for `segments` and `transcoding` recordings (a `transcoding` one is a crash: the
  lock was free) and start a worker if the lock is free; a process that outlives its calls starts
  one when a take ends, and the foreground `simee record start` starts a detached one (its own
  process group, background priority, the hidden `simee transcode-worker`) when it stops its take
  and returns without waiting. `farm_status` shows the use as `recordings`.
- **Reading.** `recordings` lists manifests' summaries newest first (`device` filters, `limit` and
  `cursor` page: pass `next_cursor` back); `recording {id}` is the whole manifest, readable while
  the recording is written (every file is append-only: a torn last line is skipped by readers);
  `recording {id, keep}` pins (`true`, the default for a take) or unpins it against pruning.
  `recording_delete` removes the directory and refuses a recording that is recording or
  finalizing. A take holds an exclusive lock on `live.lock` in its directory while its process
  runs, which the kernel releases when the process dies: a recording that says `recording` but
  whose lock is free is marked `partial` (warning `crashed`) the next time any call reads it
  (`record_status`, `record_stop`, `recording_delete`) or a recording starts on its device, and
  then stops and deletes like any other. One whose lock is held is another process's, live. A take
  that cannot write its manifest (a full disk) finishes as `partial` with its error in
  `warnings`, sealing the segment it holds.
- **Events.** `recording_events {id, track, ...}` pages one track (#1050): `events` (`events.jsonl`),
  `logs` (`source` names the file when the recording has several), `network` (flows) or `perf`
  (samples), through the track's seek index, so a page is a binary search and a short read, not a
  scan. Rows come back in time order as they were written, in `rows`, with `next_cursor`
  (`<t_ns>:<line>`: the row's time and its place among rows of that time) or `null` at the end;
  `from_ns` is inclusive, `to_ns` exclusive, both on the recording clock. `q` is a
  case-insensitive substring of the row's text (an event's type, source and arguments; a log's tag
  and message; a flow's method, URL and status; a sample's metric), applied before `limit`
  (default 100, at most 1000), so a page holds that many matches whenever the track has them.
  `reverse: true` returns the newest `limit` rows before `cursor` (or `to_ns`), still oldest
  first, with a `next_cursor` that goes further back: a pane pages both ways from the playhead.
  Rows are redacted as they leave (`redacted: true`): an event's arguments through
  `sim_core::redact`, a log's message, a flow's credential headers and secret query values (as
  `network_har` writes them); `q` searches what is returned, so it can't confirm a secret's value.
  `reveal: true` returns them as recorded and is `Danger`: a read-only MCP client is refused it and
  every other confirms it, as with `network_flows {reveal}`. A track the recording doesn't have is
  an error naming it; a recording being written is read as far as it has been flushed.
- **Frames.** `recording_frame {id, t_ns, max_size?, path?}` answers as `screenshot` does (written
  to `path`, else base64 in `png`; `scale`, `format` and `quality` work too) with the frame at or
  before `t_ns` (the first for an earlier time, the last for a later one): `t_ns` is the frame
  shown, `requested_t_ns` the one asked for and `source` says `segments` or `webm`. Over MCP there
  is no `path`: like `screenshot`'s, it would write a file anywhere the server's user can, so the
  frame comes back as an image block (docs/mcp-safety.md). Frames larger than 128 MiB of RGBA are
  refused, and the names in `video/index.jsonl` and the manifest must stay inside the recording. From segments
  it takes the one whose first sample is the last at or before the time, decodes from the keyframe
  before the frame wanted and maps a sample's time as `tfdt - video.tfdt_base_ns`; from
  `video.webm` it follows the Cues to the Cluster at or before `t_ns - video.offset_ns`
  (`sim_recording::webm::time_of`) and has the host's ffmpeg decode from there. H.264 decodes in
  process with OpenH264 in a Linux build with `--features openh264`, else through the host's
  ffmpeg (VideoToolbox's decoder here reports a picture's size, not its pixels); a host with
  neither answers `unsupported: ...` and says what to install. The last 8 decoded frames are kept
  in the process, so stepping through a GOP decodes it once. A one-shot call costs a GOP's decode
  (up to a second of frames), plus an ffmpeg start for a WebM; a viewer that scrubs keeps its own
  decoder.
- **Perf window and attachments.** While a take runs, `perf/samples.jsonl` gets `frames.fps` and
  `frames.long` once a second, one `{"t","m","v"}` row each on the recording clock (#1045): a
  thread of the recording process reads the frame rollup of each device a take records, apart
  from the perf store's own sampler (`SIMEE_PERF_SAMPLE`), which it neither needs nor feeds. At
  stop, the perf store is read over the recording's span and any second the sampler missed is
  filled, and `cpu.pct` and `mem.footprint` come in where the store has them (a point within
  500 ms of a live sample of the same metric isn't added); the file is rewritten in time order with
  its index, and `tracks.perf.metrics` names what it holds. The store is only read.
  `recording_attach {id, record_id? | path?, kind?, t0_ns?, t1_ns?, name?}` puts a capture in
  `attachments/` and its entry (`name`, `path`, `kind`, `t0_ns`, `t1_ns`, `record_id`) in the
  manifest, through `RecordingStore::update`, so it never undoes what the transcode committed. A
  perf record's artifact is hard-linked when it shares the recording's filesystem and copied
  otherwise, and its `[t0, t1]` (Unix ms) goes through the manifest's clock snapshots; a `path` is
  copied (a directory as a tree, links inside it left out; a path that is itself a link is
  refused). The name is one plain file name (`..`, separators and a leading `.` are refused);
  taken names are numbered unless the caller asked for that one. The copy is made under a hidden name outside the manifest lock (so a big file never stalls the
  take) and refused past 256 MiB or 10000 entries; the source is opened and checked to be the file
  the path names, and a name left by a failed attach counts as taken. A range's end past the
  recording is cut to it, a start past it refused. Over MCP `path` isn't offered: a record is. The same perf record twice is one
  attachment. Records of kinds `trace`, `hprof`, `memgraph`, `ui_updates` and `budget_breach` that
  the perf store commits while a recording of the same device is running (`state: recording`
  with a live writer) overlapping them are attached without a call, in whichever process
  committed them; a recording of another device, a finished one and a record that ended before the
  recording began are left alone. `simee recording attach <id> --record <id> | --path <file>`.
- **Export.** `recording_export {id, format, path, range?, reveal?}` (#1069) writes a recording
  out as a file and never changes the recording. The formats are a registry (`record/export.rs`);
  `har` is the first: `network/flows.jsonl` as HAR 1.2 (`sim_recording::recording::har`), one entry a
  flow in start order, `startedDateTime` the manifest's origin plus `t` through the clock's
  snapshots (so a host wall-clock step during the take doesn't shift it), `time` and `timings`
  from the flow's `t`, `end` and `ttfb_ms`, and `request.bodySize` and `response.bodySize` from its
  sizes. A flow line holds no bodies and only the request's headers, so the file has no bodies
  and no response headers (`log.comment` says so). `range` is `{from_ns?, to_ns?}`: the flows that
  overlap it are kept, one starting before it or ending after it is cut to it and has
  `_simee.clipped: true`. Credential headers and secret query values read `[redacted]` by the rules
  `recording_events` uses (`network_har`'s); `reveal: true` writes them as recorded, is `Danger`
  and confirms over MCP, and `redact: false` is refused (it names `reveal`). The file is
  replaced atomically and readable by its owner only. A recording without a network track is an
  error, and so is one still being recorded (stop it first). At most 100,000 rows of a track that are
  inside the `range` are held (`record/export.rs`' `MAX_ROWS`); more are cut and `warnings` has
  `truncated:network`, so a later `range` exports the rest. Rows that aren't JSON never count.
  `export.rs` is the shared framework for every format: dispatch by `format`, the `redact: false`
  refusal, the live-recording refusal and `read_rows` with the cap; each format's writer applies
  `read.rs`' `redact_flow_row` itself.
  The answer is `{id, format, path, bytes, redacted, warnings}` and, for `har`,
  `entries`, `clipped` and `skipped` (flows outside the range or without a URL). Over MCP the
  tool is a task. CLI: `simee recording export <id> --format har -o out.har [--from-ns N --to-ns N] [--reveal]`.
  `webm` (#1067, `record/export_webm.rs`) is the recording's video and audio as the WebM the transcode kept (#1048).
  No `range` copies the file byte for byte. A `range` is a stream copy by the host's ffmpeg at low
  priority (`-c copy`, never a re-encode) that starts at the Cue at or before `range.from_ns`
  (`sim_recording::webm`'s `time_of` applies `video.offset_ns` once and `seek_cue` finds the Cue), so the
  cut is keyframe-aligned and its first frame is at presentation time 0 (`-avoid_negative_ts make_zero`);
  the answer's `start_ns` is where it begins on the recording clock, `duration_ns` its length (to the last frame's presentation time, not the end of that frame) and
  `copied` whether it is the whole file. A range that starts after the last frame is an error. A
  recording whose video is still H.264 segments, transcoding or failed answers `unsupported:
  transcode pending (video state: ...)`: nothing is muxed on the fly. A copy that runs past a timeout (a minute and a second per 10 MB of video) or into a shutdown is killed with its process group and is an error. A range with no usable ffmpeg
  answers `unsupported` with the install hint; no range needs none. Video is never redacted:
  `reveal` and `redact` do nothing to it, `redacted` is `false` and `warnings` has `video_unredacted`.
  `perfetto` (#1068) is the whole timeline as a Perfetto trace, written by
  `sim_recording::recording::perfetto_export` with no protobuf crate, that ui.perfetto.dev and
  `trace_processor` open. Under one process track named for the device there is a track per lane:
  `input`, `device`, `app` and `marker` (an event with a span is a slice, any other an instant;
  arguments are annotations), `network` (a slice per flow, `METHOD url`, with status and byte
  counts), `logs <source>` (lines per second, a counter) and `errors <source>` (an instant per `E`
  or `F` line), `perf <metric>` (a counter per metric, its unit from the name: `cpu.pct` is `%`,
  `mem.footprint_mb` is `MB`), `attachments` (a slice over each capture's range; its name, kind and
  path, never its contents) and `video` and `video keyframes` (a slice per sealed segment and an
  instant per IDR, from `video/index.jsonl`; none once the video is a WebM). Slices that overlap on
  one lane go to `<lane> #2`, `#3`. Timestamps are on a clock of the recording's own whose zero is
  the recording's origin, so a row's `t` is its timestamp, and the first packet is a
  `ClockSnapshot` tying that clock to the host's `BOOTTIME`, `MONOTONIC` and `REALTIME` clocks (one
  more per wall-clock step the manifest recorded). `range` keeps the rows in it and the spans that
  overlap it. Events, logs and flows are redacted as `recording_events` redacts them unless
  `reveal: true`. A recording still being made is refused, a track over two million rows is cut
  (`warnings: ["truncated:<track>"]`), and the answer adds `rows` (counts per track). `bodies`
  joins when the recording keeps bodies.
  `bundle` (#1051, `record/export_bundle.rs`) is a new copy of the whole recording as one POSIX tar
  archive (`sim_recording::recording::tar`) whose files are under `<id>/`: `manifest.json`, the tracks
  (`events.jsonl`, each `logs/<source>.jsonl`, `network/flows.jsonl`, `perf/samples.jsonl`, `t`
  first, no `.idx`: a reader rebuilds one), the video as it is (`video.webm`, or `video/`'s
  segments and index) and, with `reveal`, `attachments/`. `range` bounds the tracks' rows (the
  rule `har` and `perfetto` use); the video is whole whatever the range. Events, logs and flows
  are redacted as `recording_events` redacts them, perf samples are numbers and left as they are,
  and the video can't be: `warnings` always has `video_unredacted`. The manifest is the
  recording's with `redaction: {state: "redacted", rules, tracks, omitted}` (`rules` is
  `sim_core::redact::RULES`, `tracks` the tracks redacted, `omitted` the attachments left out),
  the attachments list emptied and each track's `count` the rows the bundle holds; with `reveal`
  its `redaction` stays `raw` and the attachments are in. It is written beside `path` and renamed
  over it when whole, and checks for a cancel between files and between a file's chunks: a
  failed or canceled export leaves nothing at `path` (an earlier file there stays). The answer
  adds `files`, `rows` (per track file) and `omitted`.
- **AutoMobile plan.** `format: "automobile_plan"` (#1070) turns the `input` events into a plan in the
  shape of AutoMobile's `schemas/test-plan.schema.json` (auto-mobile 0.0.96): `tap` is `tapAt` (held
  500 ms or more, `action: longPress`), `swipe` is `swipeAt` with `durationMs` from the call or its span
  (1 to 3000), `type` and `key` are `sendKeys`, `button` is `pressButton`. Steps keep the events' order.
  Coordinates are Android pixels as recorded and iOS points (pixels over the screen's scale). AutoMobile
  has no sleep tool, so a gap of 500 ms or more is a `# wait N ms` comment. Typed text and keys read
  `${TYPED_TEXT_n}` and `${KEY_n}` with a comment unless `reveal`, and the answer's `redacted_text`
  warning says the plan doesn't run as is. Failed events, other displays, raw `touch` samples and edge
  swipes are not written and are counted in `skipped`; a recording with nothing to write is refused.
- **Markers.** `record_mark {id | device, label}` appends `{"track": "marker", "type": "marker",
  "args": {"label": …}}` to `events.jsonl` at the recording clock's now and returns `t_ns`; with
  `device` every recording of this process on the device gets it, and so does the device's ring
  (`ring_t_ns`, on the ring's clock), so a clip saved later carries the marker.
- **The always-on ring (#1049).** `record_ring {device, seconds}` keeps the device's last `seconds`
  (5 to 600) in memory: its screen at the recorder's defaults (30 fps, `max_size` 1280, 1 s GOP,
  sharing the device's one encode with streams and takes), cut into the same 2 s segments a take
  writes, and the events and flows fed to the device. Nothing arms a ring implicitly. Calling it
  again resizes the ring in place (`bytes` and `logs` keep what was asked before unless given),
  `seconds: 0` disarms it, and without `seconds` it reads: `{armed, device, seconds, bytes, logs,
  fill, held_ns, segments, evicted, lines, saves, markers, owner, video, note?}`, `fill` being
  the bytes held. The ring evicts whole segments from the front while it spans more than its
  seconds plus one segment or holds more than `bytes` (default 48 MiB, at least 1 MiB; video plus
  tracks, each track at most an eighth of it), so it always starts at an IDR and is over its
  budget by at most one segment. It has no lease and no id, and lives in memory in the device's
  recorder owner, which must outlive the call (`simee serve`, the desktop, `simee mcp`): a
  one-shot CLI call with no owner running is refused ("a ring needs a long-lived process: run
  `simee serve`"), and the ring is gone when its owner exits (nothing is saved on the way out).
  `record_status {device}` answers its state as `ring` (`"off"` when none). On Linux the answer's
  `note` quotes docs/streaming.md's per-device OpenH264 cost. With `logs` (default false: an
  Android ring's `adb logcat` and guest-pair `adb shell` per device have a cost no benchmark has
  measured yet, #1059) the ring reads the device's log sources through the take's log tap (the Logs track above) into its logs
  track, trimmed to its window like the other tracks; `logs: false` starts no source, and turning
  it off in a resize stops them. An Android ring reads a guest clock pair as its logs start (the
  Guest clock above; one that can't be read is in the `note`). With no source to start the `note`
  says so, and a source that can't start is in the `note` too.
- **Saving the ring.** `record_save {device, seconds?, label?, keep?}` writes what the ring holds
  (its last `seconds`, else all of it) as a new recording, `origin.kind: "ring_save"` with `label`
  as `origin.reason`, `keep` false unless asked. Under the ring's lock it takes the sealed
  segments (shared, not copied) and a copy of the open one, then writes without the lock while
  capture goes on. The new recording's clock starts at the oldest segment kept: `video/index.jsonl`,
  the events and the flows are on that clock (a flow open at the start begins at 0, `clipped`),
  while the segments' own `tfdt` stay on the ring's clock: `video.tfdt_base_ns` is how far, and
  `recording_frame` and the other H.264 readers take it off (`video.offset_ns` is 0). The log lines
  up to the save go to each source's `logs/<source>.jsonl` on that clock, named in `tracks.logs`,
  and what the ring said of its logs (a skew, a dropped burst) goes in `warnings`. It answers
  `{id, device, dir, origin, keep, span, segments, bytes, tfdt_base_ns, markers}` and queues the
  transcode as a stopped take does; its WebM starts at the saved clock's 0, as a take's does. A save is refused over the quota or the transcode backlog, as
  `record_start` is, and a device with no ring or an empty one says so. A device can have a ring
  and takes at once: takes are named by `id`, the ring by `device`, and `record_stop {device}` is
  an error that names the device's takes.
- **Transcode (#1048).** When a take ends, a worker thread of that process turns `video/` into
  `video.webm` (VP9) with the host's ffmpeg (`SIMEE_FFMPEG`, else `PATH`), at low priority (`nice -n
  19`, plus `taskpolicy -b` on macOS and `ionice -c3` on Linux when present), one job at a time per
  host under `recordings/transcode.lock`. `video {transcode}` picks the preset: `size` (default,
  two-pass constant quality), `fast` (one pass) or `off` (the H.264 segments are the recording;
  manifest `transcode_off`). ffmpeg writes `video.webm.part`; it is checked (`webm::check`
  against the span), renamed, the manifest says `video.state: "webm"` and only then `video/` goes.
  While it runs `video.state` is `transcoding` and `recording`'s `video.progress` is 0 to 1. A
  failure keeps the segments, sets `video.state: "failed"` and adds `transcode_failed:<reason>` to
  `warnings`. A shutdown of simee kills ffmpeg and requeues the recording
  (`transcode_interrupted:<reason>`, failed on the fifth); an ffmpeg a signal ended on its own fails
  it with `transcode_failed:ffmpeg_signal_<n>`. Without ffmpeg (or without libvpx-vp9 or an Opus encoder) the recording stays
  H.264 and `segments`, and a later `simee serve` or desktop with ffmpeg picks it up at startup.
- **Not yet.** The network track's bodies (`record_start {network: {bodies}}`) and its fallback of the device's open sockets when no proxy runs (only a proxy's flows are written) are the epic's later issues; today a recording is its video, its audio when asked (iOS #1057, Android #1058), its markers, its flows
  and its manifest.
- **Errors.** A device that isn't booted, an iOS device on a host with no simulators, a build with
  no H.264 encoder (a Linux `simee` without `--features openh264`), another `fps` or `max_size`
  than the running encoder's, and an encoder that produces no IDR within 40 s fail `record_start`
  and leave no directory behind.

## Performance store (`perf_*`)

simee keeps performance history twice (#664), in `$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows, or `%USERPROFILE%\.simee\perf` when `LOCALAPPDATA` is unset). A store an older build wrote at `%USERPROFILE%\.simee\perf` is not moved: point `SIMEE_PERF_DIR` at it to keep using it.

- **Series**: a compact time-series store per device, queryable by device, metric and time
  range. Raw samples (about 1 s apart) are kept 24 h, 10 s rollups 7 days and 1 min rollups 90
  days (`perf_retention` changes them). Every point is `{t, min, max, mean, p95, count}`:
  a raw sample is a point of count 1 (the series' `raw` says so). Metric names are shared across platforms (`frames.fps`,
  `frames.long`, `cpu.pct`, `mem.footprint`, `energy.w`, each with its `unit`), and
  platform-specific detail goes under `native.`.
- **Records**: a capture artifact (a Perfetto or xctrace trace, an hprof, a memgraph), a
  detailed event (a long-frame burst, a hang, an app death, an audit run, a budget breach) or a
  measurement whose answer is the artifact (a `ui_updates` window, as `ui_updates.json`), each a
  directory with a `manifest.json` (`id`, `kind`, `device`, `platform`, `app`, `t0`, `t1`, `tool`,
  `tool_version`, `format`, `bytes`, `path`, `open_with`, `summary`) listed in an append-only
  `records/index.jsonl`. A record links to the series by `device` and `[t0, t1]`: `perf_series`
  returns the records that overlap its window, so a spike on a chart leads to what explains it.

Times are Unix milliseconds throughout. `device` is the device's id in the store (a UDID or an AVD
name), not resolved against the running devices, so history outlives a device. `perf_series` picks
the coarsest tier whose points are no wider than `step_s`, or a coarser one once that tier no
longer keeps `from`; raw samples are rolled up to the step and rollups merged (the merged p95 is
the largest of its parts', an upper bound).

One process writes a device's series (it holds `series/<device>/writer.lock`); others read the
blocks on disk, which trail the writer by at most 10 s plus a sample interval, and the owning
process sees the writer's samples not yet on disk too. The writer prunes its device's series and
the records to the retention, by the host's clock, when it opens and each time an hour closes,
and refuses a sample more than 60 s past that clock. A host clock stepped back by more than that
doesn't wedge the writer: the hour it had moved to is closed (its samples stay at their times) and
it follows the clock again; a step back of under 60 s is refused until the clock passes the last
sample. A record bigger than `records_gb` is refused when it is added, not added and then deleted
(its artifact stays in its directory for the caller to keep or delete). A chart from the 10 s or 1 min tier includes the hour not yet closed, rolled
up from its raw samples. The store is private: directories 0700, files 0600 (records hold heap
dumps and traces). What a crash can lose is in the research page. The samplers that write
the series (#665, #666) and the captures that add records (#668, #669) come in their own changes:
until then the store answers empty. The format, and what it costs, is
[research/perf-store.md](research/perf-store.md).

```text
→ {"method": "perf_series", "params": {"device": "Pixel_9", "metrics": ["cpu.pct"], "last_s": 3600, "step_s": 10}}
← {"id":null,"ok":true,"result":{"device":"Pixel_9","from":…,"to":…,"series":[{"metric":"cpu.pct","unit":"% of a core",
    "tier":"mid","step_ms":10000,"raw":false,"points":[{"t":…,"min":…,"max":…,"mean":…,"p95":…,"count":10},…]}],"records":[]}}
```

### Budgets and regression checks (`perf_check`)

`perf_check` holds a window of a device's series to a **budget**, a **baseline**, or both (#670).
The rules, statistics and verdicts are the same on both platforms. The logic is
`sim_core::perf::budget`, and why it works this way is in
[research/perf-budgets.md](research/perf-budgets.md).

A budget is a TOML or JSON document. Each rule is a metric, a statistic, a comparison, a limit and
a severity, written as one line or as a table:

```toml
# perf-budget.toml
app = "com.example.app"            # optional: only for this app (perf_check's `app`)
rules = [
  "frames.fps p50 >= 55 error",
  "frames.long per_min <= 3 warning",
  "frames.interval_p95_ms <= 18",          # the statistic defaults to p50, the severity to error
  "mem.footprint growth <= 1.5x",          # growth: the last tenth of the window over the first
  "cpu.pct mean <= 80",
  "startup.cold p50 <= 800 ms",            # units convert: ms, s, B, KB, MB, GB, KiB, MiB, GiB, %
  "frames.fps p50 >= 0.9x baseline",       # relative to the baseline's same statistic
  { metric = "cpu.pct", stat = "p95", op = "<", limit = 90, severity = "warning" },
]
```

- **Statistics**: `mean`, `min`, `max`, `p50` (`median`), `p90`, `p95`, `p99`, `last`, `sum`, `per_s`,
  `per_min`, `growth`, `count`, `stddev`. Percentiles are nearest-rank. A window the raw tier
  still keeps (24 h by default) is read sample by sample, so every statistic is exact. An older
  window is read from rollups: there the percentiles, `stddev`, rates and `growth` come from each
  point's mean, which understates a tail, so such a rule is `not_evaluated` (`exact: false`) unless
  the check passes `allow_inexact: true`. `min`, `max`, `mean`, `sum`, `count` and `last` are exact
  either way.
- **Several budgets**: `[[budget]]` tables (JSON: `{"budgets": [...]}`), each with its own `app`,
  `form_factor` and `rules`. A check uses the rules of every budget that applies to its `app` and
  `form_factor`. A budget that names neither applies to every check. When no budget applies, the
  error lists the budgets the document has. A bare list of rules is a budget for any app. The
  device's form factor isn't inferred (the store knows a device only by its id): a budget that
  names one applies only when the check passes it (`form_factor`, `--form-factor phone`).
- **Absolute limits** are hard lines: a value past the limit is a breach.
- **Baseline limits** (`1.2x baseline`) are regression checks. A breach needs the value to be past
  `factor × baseline` **and** at least 3 times the combined noise away from the baseline (`score`
  ≥ 3). The noise (`noise`) combines both windows' standard errors, each estimated from five
  chunks of its window, with the spread between the runs a baseline has folded in. A change past
  the factor but within the noise passes, and its `reason` says so. A noise that can't be
  measured (fewer than 10 points in either window, or a statistic that isn't a level: `sum`,
  `count`, `min`, `max`, `growth`) isn't taken as zero: the rule is `not_evaluated`. With only
  `baseline` and no budget, the check makes these rules itself: each metric's p50 (`frames.long`:
  `per_min`) within `tolerance` of the baseline's, in the direction that is better for it
  (`frames.fps` higher; frames, CPU, memory, energy and startup times lower). `tolerance` with a
  `budget` is refused: write the factor in the budget's rules.
- **Like with like**: a baseline rule is `not_evaluated` when the baseline was recorded for
  another app than the check's `app`, when its statistic was read from raw samples and the
  window's from rollups (or the reverse), or when the host was loaded (its 1-minute load over its
  CPUs above 1.0) when the baseline was recorded or when the check runs: a host-wide slowdown
  lowers every chunk of a window alike, so its noise wouldn't tell it from a regression. The
  report gives `host_load`, `host_loaded`, `max_host_load` (the threshold that applied) and
  `host_load_source`; an absolute rule is still judged on a loaded host, and its breach's `reason`
  says the host was loaded. The load is the peak of the window's `host.load_per_cpu` series (the
  1-minute load over CPUs, which the series pass records beside the device's metrics: `simee serve`
  with `SIMEE_PERF_SAMPLE` set installs `StoreSink` over the host's store and runs a pass every
  that many seconds, so each booted device's series gets it. The sampler is off by default (#1248):
  a pass lists every device, opens a console connection to each running AVD and keeps a frame
  monitor on each booted simulator, which a farm that doesn't read the history shouldn't pay for.
  `SIMEE_PERF_SAMPLE=on` is one pass a second, a number is the seconds between passes, at most
  10 (a larger one is taken as 10): a pass covers its whole interval, and a frame source reads
  back at most 10 s, so a longer interval would leave gaps; the server says so on stderr when it clamps. `off`, `0` or unset leaves it off. A simulator whose monitor won't start is retried
  after 5 s, then 10 s, doubling to 5 min, on a thread of its own, never on the sampling thread.
  The same pass records each running simulator's and `emu`'s `cpu.pct`, `mem.footprint` and
  `energy.w` (#666: its row in `devices_usage`, read from the same libproc pass), and each app's
  under the metric `app.<id>.<metric>` (the bundle id or package lowercased, anything but
  letters, digits, `.` and `_` made `_`, a long one cut and ended with a hash), which
  `perf_series {app}` reads by the id as given. An iOS app is a direct child of the device's
  `launchd_sim` started under `UIKitApplication:<bundle id>`, read from its `XPC_SERVICE_NAME`;
  its series is the app's processes' CPU (percent of one core), footprint and energy. An
  Android app's are read in the guest by one adb call per device, at most every 5 s: `cpu.pct`
  from `/proc/<pid>/stat` over the time between two reads and `mem.footprint` as the resident
  memory from `statm` (shared pages count in each process that maps them: not PSS); it has no
  `energy.w`, and the guest is read only while the sampler runs. The first Android pass writes
  memory only, a CPU rate needs two. Not recorded yet: app-death events, and `dumpsys meminfo`.
  A process that isn't `simee serve` records nothing, and a store with no `HOME` or
  `SIMEE_PERF_DIR` is skipped silently), so a window
  recorded during a build is loaded however quiet the host is when it is checked, and a clean
  window is judged on a host that is busy now (`host_load_source: "window"`). With no such series
  in the window, the load when the call runs stands in (`"now"`): it describes a `last_s` check
  run right after the window, and says little about a window from hours ago. `max_host_load`
  (default 1.0) raises the threshold for a dense farm that sits above it, rather than leave its
  baseline rules `not_evaluated`. `perf_baseline` takes the window's peak the same way and keeps the highest load
  of the runs folded in, and its `notes` warn when a loaded run made the baseline loaded (record
  it again on a quiet host with `replace: true`). A check that names no `app` notes the
  baseline's app it couldn't compare, and a baseline recorded before baselines kept `exact`
  (the first `perf_baseline`) is compared as if read the same way, with a note.
- **Too few samples**: a rule whose window holds fewer than `min_samples` samples (10 by default:
  a sampler that started just before `to`, an app still launching) is `not_evaluated`.
- **Verdicts**: each rule is `pass`, `warn` (a `warning` rule breached), `fail` (an `error` rule
  breached) or `not_evaluated`, with a `reason` and never a silent pass. A rule is `not_evaluated`
  when the window has too few samples of its metric, when the metric is the other platform's
  (`native.android.*` on iOS), when it can't be read exactly, or when the baseline is missing,
  expired, lacks that statistic or doesn't compare (above).
  The check fails when a breach reaches `fail_on`: `error` (the default), `warning` or `never`.
  It is `not_evaluated`, not passed, when no rule could be evaluated at all.
- **Breach records**: a failed check is kept as a `budget_breach` record over `[from, to]`. Its
  artifact `check.json` is the whole report, and its `summary` holds the breached rules. So
  `perf_series` over that window returns the breach with the chart.
- **Baselines**: `perf_baseline {device, name, last_s}` saves every statistic of each metric in
  the window, with each level's noise, whether it was read from raw samples (`exact`), and the
  host's load, to `baselines/<device>/<name>.json` in the store. With `weight` (for example 0.3),
  a new window is folded into an unexpired baseline as a weighted mean, and the gap between runs
  widens its noise. Recording an unexpired name again without `weight` is refused unless
  `replace: true`, so one window never silently drops what the runs learned. A baseline of one
  run knows only the noise inside its window, not how runs differ: fold in 3 or more runs (the
  check's `notes` say so until then). A baseline expires `ttl_d` days (30 by default) after it
  was last recorded.
- **The platform** decides which metrics are another platform's: a simulator UDID is iOS, and any
  other id is Android unless `platform` says otherwise.

In CI, `simee perf check` prints a line per rule. It exits 1 when the check fails and 3 when no
rule could be evaluated. A `--budget` file is read by the CLI and sent as text.

```bash
simee perf baseline Pixel_9 main --last 5m            # on a known-good build...
simee perf baseline Pixel_9 main --last 5m --weight 0.3   # ...and on two more runs of it
simee perf check Pixel_9 --budget perf-budget.toml --baseline main --app com.example.app --last 60s
```

```text
→ {"method": "perf_check", "params": {"device": "Pixel_9", "budget": ["frames.fps p50 >= 55"], "last_s": 60}}
← {"id":null,"ok":true,"result":{"verdict":"fail","passed":false,"fail_on":"error","counts":{"fail":1,"not_evaluated":0,"pass":0,"warn":0},
    "results":[{"rule":"frames.fps p50 >= 55","metric":"frames.fps","stat":"p50","op":">=","severity":"error","unit":"frames/s",
    "value":43.0,"limit":55.0,"baseline":null,"delta":null,"delta_pct":null,"noise":null,"score":null,"samples":60,"exact":true,
    "verdict":"fail","reason":null}],"device":"Pixel_9","platform":"android","from":…,"to":…,"baseline":null,
    "record":{"id":"budget_breach-…","kind":"budget_breach",…}}}
```

The desktop's Performance pane (the right sidebar's last tab, `desktop/src/perf_pane.rs`) holds
the device on screen to a budget: the settings file's `perf_budget` (a `.toml` or `.json` path),
else `frames.fps p50 >= 55 error`, `frames.long per_min <= 3 warning` and `cpu.pct mean <= 80
warning`. It charts each metric the budget names over the range its header picks: 1 m, 15 m (the
default), 1 h or 24 h (`perf_series`: raw at 1 s up to 15 m, then `step_s` 10 and 60, the 10 s and
1 min tiers), and shows one pass/fail line from `perf_check` over the last 60 s. The pane asks with
`fail_on: "never"` and judges the answer as `fail_on: error` would, so leaving it open on a failing
device writes no `budget_breach` record a second; an explicit check (`simee perf check`, MCP) still
records one, and its record is a tick on the chart of each metric it breached. Every record
`perf_series` returns for the range (any kind: a trace, a heap dump, a hang, an audit, a budget
breach) is a marker at its span `[t0, t1]` in a lane under the charts, and clicking one opens it
with `perf_record_open {id}`. The breach bands are `sim_core::perf::live`'s `Head::breaches`
(#670): the rules slid along raw 1 s samples in 1 s steps of a 60 s window, the same verdicts as
`perf_check`; past 15 m the pane reads the raw last 15 minutes in a second `perf_series` call
beside the chart's points, so the bands cover those 15 minutes. Only absolute rules are judged live; a
baseline rule is `not_evaluated`. The pane checks at most once a second, only while it is on
screen, on a worker thread of its own. Headless scenes: `perf-breach`, `perf-pass`, `perf-records`.

## The 3D view's scene (`scene_get`, `scene_set`, `scene_describe`, `scene_render`, `scene_tap`, `scene_play`)

The API owns the desktop's 3D view state (#156): the camera pose and each device's turn live in the
process that serves the API (the desktop window serves it, so a client's `scene_set` is the window's
scene). The window draws what the scene says, and its own drags and keys write back to it, so
`scene_get` always answers what the window shows.

- Camera: `yaw` and `pitch` in degrees (positive yaw moves the camera right; pitch within ±80°),
  `zoom` in stops (±2), `pan_x` and `pan_y` in slot heights (x within ±2, y within ±0.5; the window allows x up to half its aspect ratio) and
  `one_to_one` (0 frames the body, 1 shows the screen at 1:1). A value past its limit lands on it.
  `view` names a saved view first: `three_quarter` (the default), `front`, `side`, `back`, `face`.
- A device's turn, set with `device` (resolved like any method's, and it must exist; the scene keeps the 256 most recently turned): `flip` (the back faces front) and `spin` (absolute quarter turns
  clockwise). A device that isn't upright appears under `devices`. The window shows the selected
  device's turn.
- A foldable's drawn hinge, set with `device` and `hinge` (degrees, within the body's range): the
  path the window's hinge drag takes. The scene keeps the angle, and the device folds to it through
  `fold {angle}`; `scene_set` answers `fold`'s reply, or `fold_error` when the device didn't fold
  (one that isn't running keeps the drawn angle all the same). The window follows the angle the
  device reports, as after a drag. `scene_describe`, `scene_render`, `scene_locate` and
  `scene_tap` draw the kept angle unless the call gives its own `hinge`. A device with a hinge set
  appears under `devices` even when upright.
- `duration_ms` asks the window to take that long (0: at once); the window's own default otherwise.
  `ease` names the curve it follows: `linear`, `in_out_cubic` (slow out of rest and into the
  target), `out_cubic` (leaves at speed) or `in_cubic` (leaves gently, arrives at speed). Without
  it the window picks: in-out from rest, out-cubic when the change interrupts a motion. The scene
  keeps both with the change (`scene_get` answers them), and the window and `scene_render {at_ms}`
  share one curve set (`sim_body::scene::ease`). `reset` returns the default scene first.
- `revision` rises with each change that changes something, so a poller knows when to look again.

`scene_describe` and `scene_render` answer for one device what the window would draw in a slot of
`width` x `height` pixels (1280 x 800 by default), with no window and no GPU:

- `scene_describe`: the body the desktop draws for the device (the type's row, or a generic body for
  a type with no published dimensions; the same rule as `device_finish`), its saved finish and
  environment, the camera and the device's turn, which screen the frame shows on and how the body
  rolls, each screen's rect on the body in millimeters, and the projection: the view-projection
  matrix (column-major, world millimeters to clip space with depth 0 to 1), the eye, the vertical
  field of view, where the flat view draws the screen (`flat_screen`) and where the live screen's
  corners land (`screen_corners`, null when the screen faces away). The camera, placement and stage
  layout are `sim_body::scene`'s, the code the desktop's 3D view draws with, so for a body alone in
  a window's slot of the same size the numbers are the window's.
- `scene_render`: that scene as a PNG, written to `path` or returned as base64 `png` like
  `screenshot`. The device's own screenshot goes on its screen while it runs; otherwise the screen
  is dark glass and `frame_error` says why. `transparent` leaves the background clear. It is a
  software render (`sim_body::scene::raster`): the body's own mesh in its finish under a studio
  light set, with depth testing and 2x2 supersampling (`scene_record` takes 1 to 4, #3004). It does not draw the environment's glare,
  reflections or weather, and its pixels are not the desktop GPU compositor's. Every host draws
  the same picture (up to the last bit of a host's `sin` and `powf`), so a test can compare a
  render against a reference image.
- `at_ms` (`scene_render`): the scene's last change that long after it set off, along its `ease`
  over its `duration_ms` (in-out over the window's 250 ms when it names neither), from where the
  scene rested before it: the camera and the device's turn partway, and a hinge partway when the
  change moved one already set. The answer's `progress` is how far along it is, eased, 0 to 1.
  Without `at_ms` the render is where the change ends. So a client draws a change at the moments
  it wants and gets the window's motion frame by frame.
- `hinge` (degrees, within the body's range) draws a foldable's hinge at that angle. A running
  device's screen size picks the screen (a folded foldable's cover screen) and the roll (a
  landscape frame).
- A running Android device whose AVD config (or system image) can't be read has no body to guess:
  both methods return that read error instead of drawing a generic body.

A point of that picture is a point on the device's screen (#156):

- `scene_locate {device, x, y}`: `x` and `y` are pixels of the slot from its top-left, as in
  `scene_render`'s picture of the same `width` and `height`. The point becomes a ray from the eye,
  cast at the drawn body's own triangles (`sim_body::scene::pick`, which the desktop's pointer
  casts through too), so a tilted, turned, spun or half-folded device needs no case of its own.
  On the live screen it answers `uv` (0 to 1 across and down the upright frame), `x` and `y` in
  the device's pixels (what `tap` takes; the frame's size as `screen` reports it, else the
  screen's own) and `screen`. Off the screen, or on a screen turned away, edge on or behind
  another part of the body, `on_screen` is false. A point on a camera cutout drawn over the
  screen is on the screen, as it is in the window.
- `scene_tap {device, x, y, hold_ms?}`: `scene_locate`, then `tap` at that pixel. A point that
  isn't on the screen is refused and taps nothing.

So a client that sees a button in `scene_render`'s picture taps it with that picture's
coordinates. The mapping is tested to land within one device pixel of where the point is drawn,
tilted, spun, landscape and on both panels of a half-folded foldable, and against the rendered
picture itself.

`simee scene describe <device>` prints the description as JSON; `simee scene render <device>
<path>` writes the PNG; `simee scene locate <device> --x X --y Y` and `simee scene tap <device>
--x X --y Y` locate and tap a point of it.

### Scripted runs (`scene_play`, #254)

`scene_play` plays a timeline of `scene_set` changes, so a device rotates, flips, folds to hinge
angles and flips while it folds, the way a product demo does. The format and its planner are
`sim_body::scene::timeline`, pure and tested without a window: the plan is a function of the script
alone, and the runner makes each call at its planned time on one clock started at the first call,
so a script plays, and records, the same way twice.

```json
{"name": "fold and flip", "device": "pixel-fold", "steps": [
  {"view": "front", "duration_ms": 1000},
  {"hinge": 180, "duration_ms": 2500},
  {"flip": true, "duration_ms": 2500, "with_previous": true, "ease": "in_out_cubic"},
  {"wait_ms": 400},
  {"hinge": 0, "duration_ms": 2000}
]}
```

- A step takes `scene_set`'s `view`, `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y`, `one_to_one`, `flip`,
  `spin`, `hinge` and `reset`, and `duration_ms` (default 1000, at most 10000; it is the call's
  `duration_ms`, which the desktop eases over), `ease` (the call's `ease`: `linear`,
  `in_out_cubic`, `out_cubic` or `in_cubic`; a pause takes none), `at_ms` (a start time), `with_previous` (starts
  with the step before, so steps overlap), `wait_ms` (a pause) and `device`. Without `at_ms` or
  `with_previous` a step starts when the one before it ends. At most 256 steps and ten minutes.
- A `hinge` step folds the guest through `scene_set` (so the screen reflows and the posture
  follows); camera, `flip` and `spin` steps are only drawn. A script names the device on a step,
  the script or the call; steps of several devices take turns in one script.
- `demo` plays a built-in script: `phone_tour` (front, three-quarter, a quarter turn, back and
  front), `foldable_tour` (closed, tabletop 90°, flat 180° flipping as it opens, and back),
  `dual_screen` (through the tent to 360° and back) and `row` (each of `devices` in turn).
- `dry_run` returns the planned `timeline` without playing it, `status` says how far the run is and
  `stop` ends it at its next step (canceling the task does the same); the scene stays where it
  was. One run at a time per process. `scene_play` is a task for an MCP client that has them.
- `simee call scene_play '{"demo": "phone_tour", "device": "<udid>"}'` plays one from the CLI.

### Recording a timeline (`scene_record`, #2155)

`scene_record` renders a `scene_play` timeline to a video in software: no window, no GPU, no
ffmpeg, on any host that has an H.264 encoder. The script or demo is `scene_play`'s, and so is its
plan (`sim_body::scene::timeline`). What differs is the clock: a take's frame `i` is at `i / fps`,
each planned change is applied at its own planned time over its own duration and ease
(`sim_body::scene::motion`'s `Motion` and `Ease`), and the frame is what
`scene_render` draws for that camera, turn and hinge (`sim_body::scene::record::Track`). So a take
is a function of its script, the scene it started from, the device and the source, and renders the
same on any host however slowly it draws: two takes of one script are byte-identical PNGs.

A take moves as the desktop window does, by one rule (`sim_body::scene::record::steer`, which the
window's `follow::apply` calls too): a motion restarts only when its target changes, over that
change's own duration and ease, so a camera step leaves a flip that is already turning alone. A 1 s
flip with a 400 ms pitch step after it lands at 1.0 s in the window and in a take (#2309).

```json
{"device": "pixel-fold", "demo": "foldable_tour",
 "output": {"path": "fold.mp4", "frames_dir": "fold-frames", "fps": 30, "width": 1920, "height": 1080}}
```

- `output` is required: `path` (an H.264 `.mp4`, fragmented, one fragment per keyframe run, a
  keyframe at least every 2 s) and/or `frames_dir` (`frame-000001.png`, ...), `fps` (1 to 60,
  default 30), `width` and `height` (as `scene_render`'s, rounded down to even for 4:2:0), and
  `renderer` (`auto` and `software` render in software; `gpu` is refused until the window's
  process renders: the answer's `renderer` is the one that ran). The MP4 is encoded by VideoToolbox
  on macOS and OpenH264 on Linux and Windows builds with the `openh264` feature; without an encoder
  `path` is `unsupported` and says to use `frames_dir`.
- Master output (#3004), for a take edited elsewhere:
  - `bitrate` (bits per second, 100000 to 240000000) or `crf` (a constant quantizer, 0 the best to
    51) set the MP4's quality instead of the default of about a fifth of a bit per pixel per frame
    within 1 to 40 Mbit/s, which is a fraction of what a 4K60 master needs; give one, with `path`.
    OpenH264 holds the quantizer at the `crf` value (it has no adaptive CRF mode, so the file's
    size follows the picture, not a target); VideoToolbox has no constant-quality mode, so `crf`
    answers `unsupported` on macOS and says to give `bitrate`. OpenH264 encodes up to 3840x2160.
  - `supersample` (1 to 4, default 2) is the samples a pixel takes along each axis. It holds at any
    size: before, a take over 4 megapixels of samples fell back to one sample a pixel and aliased
    (a 3840x2160 take had no supersampling). The renderer now draws in bands of at most 4 million
    samples, so a 4K frame at `supersample` 4 needs no more sample memory than a small one.
  - `png_depth` 16 writes `frames_dir`'s PNGs at 16 bits a channel (RGBA). The shading and the
    supersampled mean are carried in floats, so a gradient keeps its in-between levels; a live
    screen's picture is 8-bit, so that part of the frame has no more levels than its source. The
    MP4 of the same take is the 16-bit frame rounded to 8 bits.
  - `codec` is `h264` (the default, an `.mp4`), `hevc_main10` (an `.mp4`), `prores_4444` or
    `prores_4444_xq` (a `.mov`); the extension must match. The ProRes codecs are written in Rust
    on every host, from the 16-bit picture (the shading and the supersampled mean in floats, so
    the file keeps what an 8-bit render rounds away): Y'CbCr 4:4:4 at 12 bits, BT.709, one
    quantizer a frame (`prores_4444` quantizes at 8 levels of 12 bits, `prores_4444_xq` at 4),
    no alpha, 24-bit `ap4h` or `ap4x` in a QuickTime `.mov` that `ffprobe` reads as
    `prores`, profile `4444`, `yuv444p12le`. `bitrate` and `crf` don't apply to it (its size
    follows the picture). `hevc_main10` has no encoder (VideoToolbox's HEVC Main 10 from the
    float scene target is the planned one), so it answers `unsupported`, in a dry run too, and
    names what is missing: give `frames_dir` with `png_depth` 16 or a ProRes `.mov` for a master.
  - Not yet: 23.976 and other fractional frame rates (`fps` is a whole number), HDR10, and
    post-processing (#3003).
- The take starts from the scene `scene_set` keeps and moves a copy: the process's scene, and the
  desktop following it, don't change. Steps that turn or fold another device are not drawn (a
  `warnings` entry names them), and a `hinge` step for `device` must be within its body's range. A
  `hinge` step is drawn only: it does not fold the guest.
- `source` is what the device's screen shows: `synthetic` (dark glass, the default), `live` (its
  screen as it is when the take starts, held still) or `{"recording": "<id>", "from_ms": 0}` (frame
  `i` is that recording's frame at or before `from_ms + i / fps`, as `recording_frame` finds it;
  the recording must be of `device`).
- Frames draw in parallel, up to 8 at a time, and encode in order. At most 36000 frames a take;
  `dry_run` answers the frame count and size without rendering, `status` says how far the take is,
  and `stop` (or canceling the task) ends it at its next batch, keeping the PNGs already written
  and writing no MP4 (the MP4 is written to `<path>.part` as it is encoded, a fragment per
  keyframe run, and moved to `path` only when the take finishes). One take runs at a time: a new
  one is refused while another runs or is still stopping. `path` and `frames_dir` are checked
  before the first frame is drawn, `dry_run` included: a missing directory for `path`, or a file
  where a directory goes, is refused at once.
- Studio light only, as `scene_render`: none of the environment's glare or weather, and not the
  desktop's GPU pixels.

Not yet: a render that matches the desktop's GPU pixels (and `scene_record`'s `gpu` renderer), a multi-device layout (#156), waiting on
a device event (a posture applied) before the next step, and a play control in the desktop window
(#254).

## Deprecated methods

A deprecated method works as before for one release, then goes. Its reply carries a top-level
`"warning"` string beside `result`, `simee` prints it on stderr (`simee: warning: ...`; `simee call`
does too when the call fails), and its tool description and the `help` table say so.

| Method | Use instead | Issue |
| --- | --- | --- |
| `defaults_read` | `prefs_read` | #177 |
| `defaults_write` | `prefs_write` | #177 |

## Observe and watch (`observe`, `watch`)

The whole UI of a device, every window on every display with its accessibility tree, from a reader
resident on the device (`crates/sim-api/src/observe.rs`). The frames are the observe/watch wire
format v1: [observe.md](observe.md) is the contract (the envelope, nodes, keys, hashes, diffs and how
a receiver applies them). Android's reader is simee's UiAutomation server, run with `app_process`
and no APK (`sim_android::ui`); iOS's is simee's accessibility helper in the simulator
(`sim_coresim::AxServer`, built for the device's SDK on first use, #2118), watched through
`sim_coresim::Watch` (#2119) and framed by `sim_core::a11y::ios_wire` (#2180).

```text
→ {"method": "watch", "params": {"device": "pixel"}}
← {"cursor": "81729:0", "frames": [{"wire": 1, "frame": "observe", "seq": 41, ...}]}
→ {"method": "watch", "params": {"device": "pixel", "cursor": "81729:0", "wait_ms": 30000}}
← {"cursor": "81729:1", "frames": [{"wire": 1, "frame": "diff", "seq": 42, "base_seq": 41, ...}]}
```

- `observe {device}` reads once. A watcher that refused a diff starts again with `watch` without a
  cursor, not with `observe` (its `seq` isn't the feed's).
- `watch` is a long poll on one feed per device in the serving process, like `prefs_watch`:
  `reset: true` comes with a whole observe frame to replace what the caller holds, `ended: true`
  with `error` when the reader failed, and `stop: true` with the cursor ends the feed. A feed nobody
  reads for 5 minutes ends on its own; a caller that comes back with its cursor reads `ended: true`,
  not a reset. `stop` answers `stopped: true` (and `ended: true`) when it ended the feed, and
  `stopped: false` with a `note` when the cursor's feed had already ended or isn't one this process
  runs. A plain `watch` is read-only; `watch {stop: true}` is a set, as `logs {stop_stream: true}`
  is, since it ends the feed every caller in the process shares.
- On Android the first `observe` or `watch` starts simee's UiAutomation server, which then keeps
  running, holding the device's one UiAutomation connection, until `observe_stop {device}` or a
  reboot ends it. `observe_stop` answers `{stopped, watch_ended}`, ends the device's watch feed
  (its cursor answers `ended: true`) and is a set (`simee observe-stop <device>`).
- A warm `observe` reads through the one connection the serving process keeps to each device's
  reader; when it fails, the call starts (or finds) the reader and connects anew, once (#2175).
  On iOS that connection is the device's helper itself, and the device's watch feed reads through
  the same one; a one-shot CLI call starts a helper and stops it when the call ends.
- iOS frames carry `automation`, whether the device's automation mode was on at the read. By
  default (#2228) `observe` and `watch` turn it on, since without it the helper reads no windows,
  and hold it on until the helper stops (`observe_stop`, the server's shutdown, a one-shot CLI
  call's end), which puts both switches back ([observe.md "Automation
  mode"](observe.md#automation-mode-ios)); where another simee process already asserts it, the call
  reads as it is. If simee and its in-device helper are both killed, the next start on the device
  puts the switches back. `automation: "assert"` fails `busy` there instead, and is a set;
  `automation: "off"` (`--automation off`; `report` is its older name) never writes the switches
  and leaves an assert already running alone. Android refuses `assert`: it has no automation mode.
- No fallbacks: an error's message starts with its code, `busy`, `not_booted`, `not_built`,
  `unsupported`, `extract` or (to `act`) `stale` ([observe.md "Errors"](observe.md#errors)). On
  iOS, `busy` is another
  simee process asserting the device's automation mode, and `not_built` a helper that can't be
  built (no Xcode command-line tools).
- The CLI prints JSON lines: `simee observe <device>` one observe frame, `simee watch <device>` the
  frame and then each diff (or reset frame) as it comes, until the feed ends or Ctrl+C.
- Node and global actions (#2115) go through the same reader and connection. `act {device, window,
  key, action, args?}` runs an accessibility action on the node an observe frame names by its
  window `id` and `key`: an action from the node's `actions` (`click`, `long_click`, `focus`,
  `accessibility_focus`, `scroll_forward`, `scroll_backward`, `set_selection {start, end}`,
  `set_text {text}`, `custom:<label>`...) or `clear_text`. It answers `{accepted, offered, window,
  key, action}`: whether the framework accepted the action and whether the node listed it. A window
  or key that is gone is refused with the code `stale` and nothing is performed. `global_action
  {device, action}` runs `back`, `home`, `recents`, `notifications`, `quick_settings`,
  `power_dialog`, `lock_screen` and the rest of Android's global actions and answers `{accepted,
  action}`. `hit_test {device, x, y, display?}` answers the node at a screen pixel from one read,
  `{hit, window, key, node, seq}`. An action is sent once: it goes again on a new connection only
  when it never reached a running reader. The CLI:
  `simee act <device> <window> <key> <action> [--text T] [--args JSON]`,
  `simee global-action <device> <action>` and `simee hit-test <device> <x> <y>`
  ([observe.md "Actions"](observe.md#actions)). `tap`, `swipe` and `type` keep working on
  coordinates.

## System alerts (`system_alert`)

`system_alert {device, press?, backend?}` (Android; iOS answers `unsupported` until #2449) reads the alert on top of the screen: an ANR or crash dialog, a runtime permission prompt, or any `AlertDialog`. It answers `{alert, backend_used}`, where `alert` is `null` when none is showing, else its `kind`, `title`, `message`, `buttons` (each with the `window` and `key` that `act` takes), `process` and `system_process`. With `press` (`accept`, `deny` or a button's label) it also presses the button that `sim_core::system_alert::pick` chooses and adds `pressed` and `via`. Native reads the UI reader's frame and presses with `act click` on the button's node. Stock reads `uiautomator dump` and taps the node's bounds with `input tap`. A press with no alert showing, or naming no button, is refused before anything is sent. An ANR of a system process (or of one the frame doesn't name) is answered with Wait only: `accept`, `deny` and `Wait` press it, and a label naming `Close app` or `App info` is refused, so the method never closes a process the device needs. No design doc covers it beyond #2449's body: this paragraph and the method's `help` are the reference.

## Accessibility tree (`a11y_tree`, `a11y_element`)

One schema for both platforms (`sim_core::a11y::A11yNode`). What fills each field:

| Field | iOS, `backend: stock` (AXPTranslator) | Android (`uiautomator dump`) |
| --- | --- | --- |
| `role` | the AX role (`AXCheckBox` is a `switch`: UIKit has no checkbox) | the widget class; a clickable bare `View` with no children is a `button` |
| `label` | `accessibilityLabel` | `content-desc`, else `text` (a field's text is its `value`) |
| `value` | `accessibilityValue` (a switch's goes to `checked`) | a field's `text` |
| `hint` | `accessibilityHelp` | `hint` |
| `identifier` | `accessibilityIdentifier` | `resource-id` |
| `bounds` | the frame in points times the screen's scale | `bounds`, in pixels |
| `enabled`, `selected` | read | read |
| `focusable` | null | read |
| `focused` | read | read (input focus) |
| `checked` | a switch, checkbox or radio's `0`/`1` | `checked` where `checkable` |
| `heading` | true for `AXHeading` | null (not in the dump) |
| `actions` | the AX action names, snake case (`press`) | `click`, `long_click`, `scroll` |

Reading order is the device's own on iOS, and top to bottom then left to right among siblings on Android
(the order Android's own traversal uses). `id` is the element's path and stays the same when `max_nodes`
trims others. Bounds are in the space `tap` takes (iOS: the upright screen in pixels, the points times
the scale `a11y_tree` reports). Not yet: a heading flag, state description, pane title and accessibility
focus on Android (the dump has none; #671 follow-up decides a small accessibility service), the focused
element and traits on iOS, another display than `main`, and the `app` parameter on iOS (it reads the
frontmost app). The iOS reader is built from the translator's selectors at run time: a host without them
answers `unavailable`. Measured cost and the decision: `docs/research/a11y-tree.md`.

iOS's default reader (`backend: native`, `source: "axserver"`, #2746) is observe's in-device helper: its
nodes are observe's (`docs/observe.md`: roles from UIKit's traits, `native.key` and `native.traits`), shaped
as the table's: one `application` node the size of the screen (`native.bundle_id`, `native.pid`, no label)
holding the front app's windows (each window's root has `native.window_kind`), then SpringBoard's alerts
over it. Empty layout views are dropped. Against the translator it lists every node the translator does on
screen, plus the containers and scroll bars the translator folds away; a cell is a `list_item` where the
translator may say `button`. `backend: stock` reads the translator (`source: "ax"`), and `auto` falls
back to it when the helper can't be started.
The resident readers behind `observe` and `watch`, and their wire format: [observe.md](observe.md).
