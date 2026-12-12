# CLI

Every command is a method in the [socket API](api.md); the CLI formats its output. `<device>` is a
UDID (an Android device's is its AVD name), an exact name, an Android adb serial (`emulator-5554`, the running AVD on that console port) or `booted`.

```bash
cargo build
alias simee=target/debug/simee

simee list                                   # every device, grouped by runtime, labeled
simee list --platform android --form-factor watch
simee devices                                # the same command: `devices` is the API method's and the MCP tool's name
simee form-factors
simee doctor                                 # this host's setup: features on or off and why, each finding with a fix (--json)
simee doctor --fix [--yes]                   # run the fixes that need no sudo or Apple ID (Android installs), after one confirmation, then check again
```

`doctor` is the API method of the same name (so MCP and the desktop run it too); the CLI renders
it. It reads this host, nothing else, and changes nothing. On a Mac it checks the chip, macOS, Xcode
(its license, first launch, and CoreSimulator's version against Xcode's (when Xcode's can be read)) and Hypervisor.framework; on Linux, `/dev/kvm` (present, and this
user can open it); on Windows, the Windows Hypervisor Platform. On every host it checks Android's
SDK root (and which variable chose it), the AVD home, adb (path, version, whether its server
answers), the renderer and its source, installed images against the host's ABI, the one `emu` a
launch runs, free disk and ports 5554 and 5555. Each feature is judged against the
[support matrix](development.md#support-matrix) for this host's OS, and each `warn` or `fail`
finding names a fix: a command, an API method with its parameters, or a doc. `--json` prints the
report: `findings` is `[{area, id, status, finding, fix}]`.

## iOS

```bash
simee runtimes | device-types                # what can be created
simee create "My Phone" "iPhone 17" "iOS 26.5"                                   # phone (iOS)
simee create "Pad" "iPad Pro 11-inch (M4)" "iOS 26.5" --form-factor tablet       # iPadOS
simee create "Watch" "Apple Watch Series 10 (46mm)" "watchOS 26.0" --form-factor watch
simee create "Watch" "Apple Watch Series 10 (46mm)" "watchOS 26.0" --form-factor watch --companion "My Phone"  # paired
simee create "TV" "Apple TV 4K (3rd generation)" "tvOS 26.0" --form-factor tv
simee create "Vision" "Apple Vision Pro" "visionOS 26.0" --form-factor vision
simee boot <device>                          # waits until the device finishes booting
simee boot Watch --companions                # also boots its linked phone first (and a phone's watches and headsets after it)
simee rotate Phone --orientation landscape-left   # or 90° clockwise without --orientation
simee carplay Phone on                       # CarPlay display on a booted iPhone
simee tap Phone 400 240 --display carplay    # ...then touch and screenshot it
simee rotary Watch 3                         # the Digital Crown (--delta for raw crown units)
simee watch-gesture Watch double-tap         # or wrist-flick
simee button TV select                       # the Siri Remote: select, menu, home, play-pause, arrows
simee remote-swipe TV left                   # its touch surface
simee swipe iPad 1032 2748 1032 1600 --duration 150 --edge bottom   # home (slower: the app switcher)
simee swipe iPad 1960 4 1960 1200 --edge top # Control Center (top right), Notification Center (top left)
simee pointer iPad 500 520                   # the iPad's pointer: hover there (pixels)
simee pointer iPad 500 520 click             # or click; --to X2 Y2 drags
simee stylus iPad 400 1300 --to 1400 1700    # an Apple Pencil stroke (or X Y [tap|down|move|up])
simee fold Duo unfold                        # an iPhone Duo (iOS 27.1 on): the inner screen; `fold`, a posture, 0-180
simee launch Phone com.example.app --ui-trace # with the SwiftUI tracer inserted, then:
simee ui-updates Phone com.example.app       # its view body evaluations over 5 s (--source instruments, --duration, --top)
simee prototype-launch Phone com.example.app # AutoMobile's prototype agent inserted: prints its port and token
simee fold Duo closed --motion hand          # a replay of SpringBoard's hand recording (--band); --duration, --profile, --orientation
simee tap Duo 1132 557                       # the screen in use; --display outer|inner names one
```

`--form-factor` is checked against the device type (an iPhone is not a tablet). CarPlay is an
external display of an iPhone simulator rather than a device type: `--form-factor auto` says so,
and `carplay on` attaches it. See [docs/form-factors.md](form-factors.md) for how each
Apple input is sent.

**Headless devices (`--set`).** Simulator.app opens a window for every device of the default
device set that boots, which slows each warm boot. `--set <dir>` (any command, or
`SIMEE_IOS_DEVICE_SET=<dir>` for every command and for `simee serve` / `simee mcp`) works in another
CoreSimulator device set, the directory `simctl --set` takes (`create` makes it; other commands
refuse one that doesn't exist); no window ever attaches to its devices, and Simulator.app's own
devices stay where they are. `--set ''` is the default set. The command's set goes with every call,
so a running server works in it whatever its own environment says.

```bash
simee --set ~/farm/sims create farm-1 "iPhone 17" "iOS 27.2"
simee --set ~/farm/sims boot farm-1          # no Simulator.app window
simee --set ~/farm/sims screenshot farm-1 shot.png
simee --set ~/farm/sims list
simee --set ~/farm/sims shutdown farm-1 && simee --set ~/farm/sims delete farm-1
```

**Journal (`journal`).** `simee journal <device>` lists what a lease changed on an Android device (`--reveal` shows the values); `--revert [--to-seq N]` puts it back. Both need `simee serve`: the journal lives in the server.

**Leasing a device (`device-lease`).** `simee --owner ci device-lease <device> acquire --ttl 300` gives the owner
`ci` the device for 5 minutes (`renew`, `release`, `force` and `status` are the other actions; every action but `status` needs `simee serve` and fails without it,
as a lease lives in the server). While it is held, other owners' mutating commands fail with `device_owned_by_other`
naming the holder, and reads still work. A command acts as the holder with `--owner ci` (or `SIMEE_LEASE_OWNER=ci`).
See docs/api.md "Device leases and ordering".

## Android

**The Android SDK License (#3029, #3622).** `simee tooling install`, `simee create --install` and `emu -provision` download
packages that are under the [Android Software Development Kit License](https://developer.android.com/studio/terms); a
preview or vendor package names its own license the same way. Before the first download simee prints the license's name
and URL. At a terminal it asks once; with no terminal, with `--yes` (which answers the policy's prompt, not the license),
or over the API and MCP it downloads nothing and says what to do. Accept it with `--accept-android-sdk-license` (`emu`:
`-accept-licenses`; API and MCP: `accept_android_sdk_license: true`) or `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` in
scripts and CI. An acceptance is recorded where `sdkmanager --licenses` records it, `<sdk>/licenses/<license id>` (the
SHA-1 of the license text, one a line), so an SDK whose license was accepted through `sdkmanager` or Android Studio needs
no flag, and an acceptance given to simee is one the stock tools see too.

```bash
emu -provision 36 -tag google_apis            # platform-tools, the image and the renderer
emu -list-images -tag android-wear            # other image families: android-tv, google-tv,
                                              # android-automotive, ...
simee create Pixel   --platform android --system-image "system-images;android-36;google_apis;arm64-v8a"
simee create Pixel   --system-image 36 --install --boot   # nothing to booted: API 36 on the default tag and this host's ABI,
                                                          # fetched after one yes (--yes for scripts) and the license
                                                          # (--accept-android-sdk-license for scripts), then booted
simee create Tablet  --platform android --system-image "system-images;android-36;google_apis;arm64-v8a" --form-factor tablet
simee create Fold    --platform android --system-image "system-images;android-36;google_apis;arm64-v8a" --form-factor foldable
simee create Duo     --platform android --system-image "system-images;android-36;google_apis;arm64-v8a" --device surface_duo
simee create Wear    --platform android --system-image "system-images;android-34;android-wear;arm64-v8a"
simee create TV      --platform android --system-image "system-images;android-34;google-tv;arm64-v8a"
simee create Car     --platform android --system-image "system-images;android-34-ext9;android-automotive;arm64-v8a"
simee create XR      --platform android --system-image "system-images;android-34;google-xr;arm64-v8a"
# `create --install` also fetches a missing iOS runtime (`tooling setup --runtime <OS>`: its plan is always shown and a
# person answers it, `--yes` or not, and with no terminal it refuses and names that command), then creates again. `create` says on stderr what it installed or picked; stdout stays the UDID.
simee device-types                           # Android's too: phone, tablet, pixel_fold, surface_duo, ...
simee boot Pixel                             # starts emu; waits for sys.boot_completed
simee settle Pixel                           # then until the guest's processes are quiet
simee profile Pixel slim                     # packages a farm doesn't need, off for good (--undo)
simee frames Pixel --watch                   # fps, long frames and p95 each second, counted by emu
simee ui-updates Pixel com.example.app       # which composables re-ran over 5 s (--source trace, --duration, --top)
adb -s emulator-5554 shell                    # it is an ordinary emulator to every tool
simee fold Fold fold                         # the outer screen; `unfold`, a posture or an angle
simee rotary Wear 3                          # the rotary input (watches only)
simee xr XR recenter                         # Android XR head pose, options, pointer
simee vehicle Car gear drive                 # a vehicle HAL property (Automotive only)
simee console Pixel sensor get acceleration  # anything the emulator console speaks
simee camera sources                         # host cameras (virtual ones flagged), synthetic sources, permission
simee camera link Pixel --back qr:hello      # live on a running device, else at its next boot
simee camera link Pixel --front obs          # part of a camera's name: "OBS Virtual Camera"
simee camera links                           # every link and its state (source missing, ...)
simee camera unlink Pixel                    # both cameras back to the AVD's own (--back, --front)
simee link Pixel Wear                        # pair a Wear OS watch with its phone (both running, phone first)
simee links                                  # every link, its state and what a person has to do (`needs`)
simee link-status --device Wear              # probe the pair; a lost bridge is rebuilt first
simee unlink --device Wear                   # take the bridge down and remove the pair from both AVDs
simee boot Pixel --camera-back pattern:testcard --camera-front image:face.png
simee shutdown Pixel
```

Camera links are saved with the device and passed to emu on every boot, so they survive a reboot
and a server restart. A source is a source id (`qr:TEXT`, `text:TEXT`, `image:PATH`,
`solid:COLOR`, `pattern:testcard`, `webcam:ID`, `none`) or part of a host camera's name; a name
that matches several cameras fails and lists them. iOS devices get camera links too, through a running `simee serve` (see [camera.md](camera.md)). See
[docs/camera.md](camera.md).

The form factor comes from the image (Wear OS, TV and Automotive images) or `--form-factor`
(phone, tablet or foldable from a mobile image, which also sizes the screen and adds a foldable's
hinge). An image can't boot another family's form factor, and the error says which it boots.
`emu` itself stays a drop-in for the SDK's `emulator` (`emu -avd <name>`, `make shim`); see
[docs/android.md](android.md).

## Desktop

```bash
simee ui                       # open the desktop window of this simee's version
simee ui --path                # print which desktop would run and where it came from; runs nothing
simee ui --update [--yes]      # download this version's desktop again
simee ui -- --scene demo       # arguments after `--` go to the desktop
```

`ui` (`desktop` is a hidden alias) isn't an API method: it opens a window on the machine the CLI
runs on. It runs the first desktop it finds, in this order:

1. Beside `simee` (`simee.app` or `simee-desktop` on macOS, `simee-desktop.exe` on Windows,
   `simee-desktop` on Linux), also beside the file a symlinked `simee` points at. Scoop's shim
   runs the real `apps/simee/current/simee.exe`, so its `simee-desktop.exe` is found here, as is
   the desktop in an unpacked Linux tarball.
2. In the package's prefix: Homebrew's `bin/simee` resolves into `Cellar/simee/<v>/bin/`, and the
   formula's `Cellar/simee/<v>/simee.app` (or `libexec/simee.app`) is found there.
3. On macOS, `/Applications/simee.app`, then `~/Applications/simee.app` (a cask, or a drag from
   the dmg). Only the first two are taken to match the CLI's version: when this app's
   `CFBundleShortVersionString` differs, a one-line note says so and it opens anyway. Nothing is
   downloaded over it.
4. One fetched earlier into `<state dir>/desktop/<version>/`.
5. Else the release's build for this version (`simee-desktop-v<version>-<target>.tar.gz`, `.zip`
   on Windows, from the `v<version>` GitHub release), the fallback for cargo and tarball
   installs.

The download uses the host's own `curl` and `tar`, is checked against the release's `.sha256`
and is unpacked in a temporary folder before it is renamed into place, so a half-done download
never runs; when two run at once, the second runs the first one's copy. The first download goes
through the tooling policy's download class as `simee-desktop` at the version (`simee tooling
policy`): `ask` prompts on a terminal, and without one it refuses and names `simee ui --yes`;
`never` and a pin refuse; a `tooling.json` that doesn't read asks and says why. `--update`
replaces only the fetched copy: a desktop installed by a package manager or in Applications still
runs. On macOS the app opens through `open` (with `-n` and `--args` only when there are arguments
to pass, so a running app otherwise comes to the front); elsewhere the desktop starts in its own
process group and the command returns. Releases are built for Apple silicon and Intel Macs,
x86_64 Linux and x86_64 Windows. A file curl downloads carries no quarantine or Mark of the Web,
so Gatekeeper and SmartScreen don't check it; its integrity rests on the release's SHA-256,
fetched over HTTPS.

## Tooling updates

```bash
simee tooling stage [--platform android|ios] [items...] [--yes]   # download updates; installs nothing
simee tooling apply [--platform android|ios] [items...] [--no-prewarm] [--when idle] [--yes]
simee tooling stage --platform ios ios:24B8118 --yes   # a simulator runtime, named by build (os:build)
simee tooling apply --platform ios --no-prewarm        # add staged runtimes, skip the dyld cache build
```

`--platform` defaults to `android` (SDK packages). With `ios`, `items` are runtime builds
(`ios:24B8118`, `tvos:24K122`); with none, `stage` takes every SDK pairing that is missing a runtime and
`apply` every staged one. `--no-prewarm` (iOS apply only) skips the dyld shared cache build the add
normally runs, as the API's `prewarm: false`. See `tooling_stage` and `tooling_apply` in
[docs/api.md](api.md).

## Both

```bash
simee screenshot <device> out.png            # full-resolution PNG
simee screenshot <device> out.jpg --scale 0.5  # half size; a .jpg path is JPEG (--format that disagrees with
                                              # the extension is written as asked, with a note on stderr)
simee thumbnail <device> thumb.png [--refresh]  # its last kept frame, at most 240 px on the long side, and
                                              # its age (a running device with none kept is captured now);
                                              # a device that is off shows what it last looked like
simee tap <device> 600 1300                  # pixels from the top-left of the screen
simee swipe <device> 600 2000 600 900 --duration 300 [--settle]
simee scroll <device> 540 1200 --dy 300 [--dx N]  # scroll what is at (540, 1200) down 300 px; prints the strokes,
                                              # or on an iPad "scrolled as a trackpad" (the pointer moves there first)
# tap, swipe, scroll, pinch, multi-touch, drag-path and drag-and-drop take --display outer|inner (an iPhone Duo's screen);
# screenshot, tap, swipe and scroll also take --display carplay (an iPhone's CarPlay screen, after `carplay on`)
simee pinch <device> --scale 2 [--rotation 45] [--at 540 1200]  # two fingers about the center (or --direction in|out)
simee multi-touch <device> tap|long-press|swipe --fingers 3 [--direction up]  # 2-5 fingers in a row
                                              # (an unknown action is refused before any call)
simee drag-path <device> 100 200 400 600 700 200 [--segment-ms 200] [--hold-ms 500]  # one finger along X Y points
simee drag-and-drop <device> 540 800 540 1400 [--hold-ms 600] [--duration-ms 500]  # press, drag, pause, drop
simee button <device> home|lock              # iOS: side|siri|apple-pay|action; Android: back|recents|
                                              # volume-up|volume-down|menu; TVs: up|down|left|right|
                                              # select|play-pause (menu|back on the Siri Remote)
simee rotate <device>                        # 90° clockwise (iOS: --orientation too)
simee rotary <device> 3                      # a watch's crown (Wear OS or Apple Watch)
simee type <device> 'Hello, World!'          # hardware keyboard, US layout, on both platforms; other text is pasted (docs/api.md)
simee key <device> 40                        # HID usage (40 = Return)
simee launch <device> <app> --malloc-stack-logging  # allocation stacks recorded, for the `mem_leaks` method's
                                              # stacks (Android: a userdebug image, root)
simee location <device> 37.33 -122.03
simee shutdown|delete <device>
simee app-export <device> <app> app.tar [--include binary,data,prefs,external] [--root]   # one app: binary, data, preferences
simee app-import <device> app.tar [--root]     # into a device of the same platform (docs/api.md "App bundles")
simee storage [--platform ios] [--kind device]  # disk used by devices, images, runtimes, goldens, recordings
simee reclaim --unused 14d [--kind device]   # a plan: what it would delete and free; deletes nothing
simee reclaim --broken --run                 # plan, ask once, delete (docs/storage.md)
simee reclaim --trim [--run]                 # shut-down simulators lose logs and caches and stay
simee reclaim --dedupe [--run]               # shut-down simulators' identical files become clones; they stay
simee storage-mark <id> --keep               # never reclaimed
simee create|clone|import ... --created-by lane  # tagged for reclaim --created-by (or SIMEE_CREATED_BY)
```

`<device>` is a UDID (an Android device's is its AVD name), an exact name, an Android adb serial (`emulator-5554`, the running AVD on that console port) or `booted`.
`install|uninstall|launch|terminate|apps` and `open-url` work on both platforms (Android: an .apk or
.aab, the package name, `am start`). iOS-only commands: `appearance`, `privacy`,
`carplay`, `watch-gesture`, `remote-swipe`, `pointer`
(and `swipe --edge`); Android-only:
`console`, `xr`, `touchpad`, `vehicle`, `camera link|unlink|links` (`fold` works on Android foldables and the iPhone Duo). `stylus` works on both: a pen on the touch screen
(`simee stylus <device> 400 300 hover`, `... down --pressure 200 --button`, `... 100 100 --to 900 600`
for a stroke, `--eraser` for the eraser end); on an iPad it is the Apple Pencil, which takes taps,
`down`/`move`/`up` and strokes but no hover, pressure, button or eraser (the simulator's touch
screen has none). Using one
on the other platform's device fails with the platforms it works on.

## Preferences

```bash
simee prefs <device> com.example.app --stores                  # the app's stores and their ids
simee prefs <device> com.example.app                           # every key of every store, typed
simee prefs <device> com.example.app shared_prefs/settings.xml # one store (iOS: --fresh reads through cfprefsd)
simee prefs <device> com.example.app <store> --follow          # then each change as the app makes it: <at> <store> <key>: old -> new
simee prefs <device> com.example.app <store> --write theme=dark:string --write launches=3:int
simee prefs <device> com.example.app <store> --delete onboarding_done
```

`simee prefs <device> <app> [store] [--follow] [--write key=value:type] [--delete key]` is a front
over the `prefs_stores`, `prefs_read`, `prefs_write`, `prefs_delete`, `prefs_batch` and
`prefs_watch` methods ([api.md](api.md)). A store is an id `--stores` lists: Android's
`shared_prefs/<name>.xml` and `datastore/<name>.preferences_pb`, iOS's app domain (its bundle id)
and app-group suites. A write is `key=value:type`: the key ends at the first `=` and the type
starts after the last `:`, so a value may hold either; the types are `string`, `int`, `long`,
`float`, `double`, `bool`, `string_set`, `date` (ISO 8601), `data` (base64), `array` and
`dictionary`, the last three as JSON (array and dictionary elements typed, `{"type", "value"}`).
One `--write` or `--delete` is `prefs_write` or `prefs_delete`; several in one command are one
`prefs_batch`, all written or none. Each says when the app sees the change (now, or after a
relaunch) and what was done to the app for it (a running Android app is stopped, or it writes its
old values back). The flag is `--write`, not `--set`, since `--set` is the iOS device set.
`--follow` starts the store's change feed before it reads, so no change between the two is lost,
and runs until the feed ends (the device stops) or Ctrl+C; a feed that restarted or dropped
changes says so on stderr. `--json` prints each answer as the method gives it, and with
`--follow` one change per line.


## Streams

```bash
simee stream start booted --whip http://127.0.0.1:8889/phone/whip --token-file ~/.mtx-token [--fps 30] [--max-size 1280] [--bitrate 2500000] [--input]
simee stream status <stream_id>     # state, stage timeline, stats; renews the lease
simee stream list [device]          # the server's streams, without renewing anything
simee stream watch <stream_id>      # renews the lease every third of it; Enter stops the stream
simee stream stop <stream_id>       # ends it and sends the WHIP DELETE
```

A stream lives in the process that started it and ends, sending its WHIP DELETE, only if that
process stops it, so `stream` commands always go to a running `simee serve` of this build and
refuse (also with `--in-process`) when none answers. `start` prints the `stream_id`, the
`whip_resource` and the lease (30 s); a stream nobody renews with `status` or `watch` is stopped
when its lease lapses. Give the bearer token with `--token-file` (the file's trimmed contents) or
`SIMEE_STREAM_TOKEN`: `--token` puts it in the process list. The token is never printed. Every
command takes `--json`, except `watch`. Details in [streaming.md](streaming.md).

## Recordings

```bash
simee record start booted [--fps 30] [--max-size 1280] [--bitrate 2500000] [--audio] [--no-keep]   # records here until Ctrl-C, then stops and prints the id
simee record start booted --detach [--lease 120]                                         # a running `simee serve` holds it; prints the id and lease token
simee record status <id> [--lease-token T]     # state, time, segments written; with the token it renews the lease
simee record status --device booted            # every recording running on the device (in the process asked)
simee record mark <label> <id>                 # a marker at the recording clock's now (`--id <id>` works too; or --device to mark every one on it)
simee record stop <id>                         # seals the last segment, completes the manifest
simee recordings [device] [--limit N] [--cursor C]   # newest first
simee recording show <id>                      # the manifest, as JSON
simee recording keep <id> [--unpin]            # pin against pruning, or not
simee recording events <id> --track events|logs|network|perf [--source S] [--from-ns N] [--to-ns N] [-q TEXT] [--limit N] [--cursor C] [--reverse] [--reveal]
                                                  # a page of rows, one JSON object a line, then `more: --cursor C`; redacted unless --reveal
simee recording frame <id> <t_ns> [-o out.png] [--max-size N]   # the screen at or before that time (nanoseconds on the recording clock)
simee recording export <id> --format har|perfetto|automobile_plan|webm|bundle [-o out] [--from-ns N] [--to-ns N] [--reveal]
                                                  # the flows as HAR, the timeline as a Perfetto trace for ui.perfetto.dev, the input as an AutoMobile plan, the video as a WebM (a range is a keyframe-aligned copy; never redacted), or a bundle: a tar of the manifest, the tracks and the video, attachments only with --reveal; redacted unless --reveal; a recording still running is refused
simee recording rm <id>                        # delete (a running one is refused)
```

A recording is a directory under `<perf root>/recordings/<device>/<id>/` (the perf root is `$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf`, or `%LOCALAPPDATA%\simee\perf` on Windows):
H.264 segments in `video/`, markers in `events.jsonl`, a `manifest.json` ([api.md](api.md#recordings-record_-recordings-recording-recording_delete)).
The foreground `start` is the device's recorder owner when no other process records it: it
ends with the command, so Ctrl-C (or the process dying) is what stops it. Its lease is 30 s, renewed every 10 s while the command lives, so a killed command leaves a take (one in another process that owns the device) recording for 30 s at most. Without an owner on the device it is the owner itself.
On Ctrl-C it stops the take and, when recordings wait for the transcode and no worker holds
`recordings/transcode.lock`, starts a detached low-priority worker and returns without waiting.
`--audio` also records the device's audio (the API's `audio: true`); without it the take is video only.
`--detach` hands the take to a `simee serve` of this build and refuses when none answers; the
server holds it until `record stop`, its lease (`--lease`, 120 s by default, renewed only by
`record status <id> --lease-token`) or its exit. `record stop`, `mark` and `status` find the
device's owner through its `owner.lock` and talk to it on `owner.sock`, whatever process it is
(a second `record start` on a recording device is a second take in the owner's encoder). The
host's `recordings/` is capped by `SIMEE_RECORDINGS_QUOTA` (default 10 GiB): pinned recordings
(`keep`) are never pruned, so a start that doesn't fit says `quota: <used> of <limit>`. On
Linux the recorder needs a build with `--features openh264`. The token is printed once by
`--detach`, so a script keeps it; `--lease-token` is also read from `SIMEE_LEASE_TOKEN`.

## Socket API

Everything above is a method in `sim-api`'s table, served as JSON lines on a unix socket (a named pipe on Windows: [docs/api.md](api.md#transport)); the CLI
and the desktop window call the same table.

```bash
simee serve                                   # $SIMEE_SOCKET or $TMPDIR/simee.sock (Windows: \\.\pipe\simee-<sid>)
simee call help                               # every method, with the platforms it supports
simee call devices '{"platform":"android"}'
simee call fold '{"device":"Fold","posture":"half-opened"}'
simee call ca_debug '{"device":"booted","option":"blended-layers","on":true}'
```

A command forwards to a matching `simee serve` on that socket when one listens. With
`SIMEE_AUTOSTART=1` (or `--autostart`), the first command that finds none starts one (detached,
its PID in `<state dir>/serve/autostart.pid`, its log in `serve.log` beside it), so a script of
repeated commands connects to the simulator service once instead of on every command. It runs
until stopped: `kill -INT <pid>`. A server of an older build is left alone, and the command says
how to stop it
([docs/api.md](api.md), "Auto-start").

The desktop window serves the same API on `$TMPDIR/simee-desktop.sock` (`/tmp/simee-desktop-<hash>.sock` when that path is too long for a socket). Full reference:
[docs/api.md](api.md).

## MCP server

`simee mcp` serves [MCP](mcp.md) on stdin and stdout: every method above as a tool for an agent,
with resources for devices and their screens, tasks for boots, and a device view. It runs the
methods in its own process, like `--in-process`; configure it in the agent as the command `simee
mcp`. It serves the `core` toolset (about twenty tools) unless `SIMEE_MCP_TOOLSETS` names others
(`core,debug`, or `all`): see [toolsets](mcp.md#toolsets). `simee mcp install <client>` writes the config for
Claude Code, Cursor, VS Code and others: see [MCP clients](mcp-clients.md).

Destructive tools ask a person first, boots go through the host's admission check, and every call is
logged. `--read-only`, `--allow-device PATTERN`, `--created-devices-only`, `--policy FILE`,
`--admission ignore` and `--audit-log PATH` (or `--no-audit-log`) set what a client may do;
`simee mcp-audit` reads the log back (`--tool`, `--client`, `--status`, `--limit`, `--json`). See
[MCP safety](mcp-safety.md).
