# The Android backend: emu

simee's Android devices run on `emu`, its own Android emulator (called emu-rs before the project
was renamed simee), imported from
[kaeawc/auto-mobile-emulator](https://github.com/kaeawc/auto-mobile-emulator) at `f0ccf83`. This
page is that project's README, kept for its status, provisioning, benchmark and performance notes;
paths are this repository's. How it fits the combined project: [architecture.md](architecture.md);
which Android form factors work: [form-factors.md](form-factors.md).

simee is an Android emulator written from scratch in Rust for Apple silicon. It boots the SDK's
unmodified arm64 system images on Hypervisor.framework and presents the same board, ports and
control surfaces as the official emulator, so existing tooling (`adb`, `adb emu`, test
harnesses such as [AutoMobile](https://github.com/kaeawc/auto-mobile)) can drive it unchanged.
The goals are to be able to run in the official emulator's place, to be measurably faster, and
to use fewer resources.

## Status

| Area | State |
| --- | --- |
| VM core | vCPUs, the framework's in-kernel GICv3, PSCI (SMP, power off and reset), arch timer, PL011 console, PL031 RTC |
| Board | Stock memory map and virtio-mmio slots, so the unmodified fstab and first-stage init find `vda`–`vde` and their by-name paths |
| Storage | virtio-blk with indirect descriptors, event-idx, and discard/write-zeroes (hole punching). System and vendor are copy-on-write in memory; userdata, cache and metadata persist per AVD. Userdata is created by a native ext4 formatter (no `mkfs.ext4`) |
| Boot | Full Android boot to `sys.boot_completed`: 9.5 s cold, 3.5 s warm (stock: 22.9 s and 17.1 s; [benchmarks](benchmarks.md)); first boot formats and encrypts `/data`. System images from API 29 on; emu refuses older ones up front with the reason (`EMU_ALLOW_OLD_IMAGES=1` boots them anyway, to work on them). API 29 and 30 draw with the GLES encoder over the goldfish `opengles` pipe: each pipe gets a render channel of its own in the renderer, as stock gives it ([performance notes](#performance-notes)); API 30 `google_apis` first-boots in 18.0 s (stock 17.0 s), and both idle at 2.1–2.9% of a host core (stock 3.7–5.4%; [benchmarks](benchmarks.md#api-29-and-30-first-boots-and-idle-host-cpu)); the board has no virtio-gpu for them (their kernels oops on it, and stock gives them none). They also get adb over `qemud:adb` (a client that connects first waits for adbd's `accept`), the reference RIL's `qemud:gsm` modem, and `logcat -Q`'s `logcat` stream from stock's `qemu.cmdline` and `qemu.logcat` properties. API 29 `default` warm-boots in 4.8 s (stock 6.4 s) and first-boots in 3.7 s (stock 4.8 s); its first boot runs the host GLES on SwiftShader, since ANGLE on Metal faults there ([performance notes](#performance-notes)); API 29 `default` and API 30 `google_apis` pass the AutoMobile harness (40 of 41 on API 30, 35 of 41 on API 29; device snapshots and video recording fail, and rotation and dark theme on API 29 fail on stock too; since the touch screen became stock's `virtio_input_multi_touch_1` (#69), AutoMobile's injected taps, multi-touch and pinch are canceled on API 30, 2026-11-26). API 31 and 32 draw over the same pipe with no virtio-gpu (bootconfig `gltransport=pipe`, as stock gives every image): the gralloc mapper inside their `media.swcodec` opens the GLES transport to read color buffers, and their SELinux policy denies `mediaswcodec` the render node (`avc: denied { read write } ... name="renderD128" scontext=u:r:mediaswcodec:s0 tcontext=u:object_r:gpu_device:s0`) but not the goldfish pipe, so over virtio-gpu `screenrecord`'s encoder crashed ([#64](https://github.com/kaeawc/simee/issues/64)). API 33 guests set up address-space graphics with the protocol before the renderer's; the GPU translates it (`virtio/legacy_asg.rs`, [#39](https://github.com/kaeawc/simee/issues/39)). API 31 to 33's GLES is the encoder on a renderer with GL, as stock runs them, since their ANGLE finds SurfaceFlinger no EGL config. Images without `AndroidbootProps2` (API 30 and older, kernels without bootconfig) get stock's legacy kernel command line (`qemu.*` names) instead of bootconfig |
| adb | virtio-vsock with a host bridge on `console port + 1`, announced to the adb server. `adb shell`/`root`/`push` work, and the device shows up about 8 s after launch on a warm boot |
| Apps | The API's `install`, `uninstall`, `launch`, `terminate`, `apps` and `open_url` run on Android devices through the host's `adb` (the SDK's platform-tools, else the PATH), so they work on a stock emulator's AVD too, with iOS's parameters and result shapes. `install` is `adb install -r` for an `.apk` (an `.aab` through `bundletool` when it is on the PATH, else an error that says so); `uninstall` is `pm uninstall`; `launch` starts the package's own first launcher activity (`cmd package query-activities --brief --components`, so an app with two, as a debug build with LeakCanary's "Leaks" alias has, never gets the system's chooser), runs `am start -W` (`-S` when `restart` is true, the default, as iOS terminates first) and returns the app's `pid` from `pidof`, polled for up to 3 s (null when no process is named for the package), with the `activity` it started; `terminate` is `am force-stop`; `apps` lists third-party packages (`all` adds the system's) as bare package names, without labels, which need `aapt` or a `dumpsys` per package; `open_url` is `am start -a android.intent.action.VIEW -d`. Package names and URLs are validated and quoted before they reach the guest's shell. Every adb call has a deadline (an install or `pm uninstall` 300 s, `am start` 30 s, the rest 10 s); one past it is killed and reported by its command line, and each `.aab` install builds in a scratch directory of its own. `launch`'s `args`, `env` and `shaped` are refused on Android. Tested against a fake adb; not yet timed on a booted device |
| Console | `adb emu` / telnet console with token auth: `avd name`, `ping`, `kill`, `sensor set\|get\|status`, `event send\|text`, `geo fix`, `finger touch\|remove`, `power`, `rotate`, `sms send`, `gsm call\|accept\|busy\|cancel\|hold\|list\|voice\|data\|status\|signal`, `screenshot` turned upright as the guest rotated its display (as `adb screencap` is), `network speed|delay|status` (stock's presets, numbers and report, seeded by `-netspeed`/`-netdelay`; applied live in the NAT, `crates/emu-vmm/src/net/shape.rs`: a token bucket per direction, 0 = unlimited, each direction holds about a second of its rate and drops past that, as a bottleneck does (except small control frames, ARP replies and payload-free TCP segments, which take a bounded reserve of 16 frames past it), with TCP held back by the download queue's room; unshaped devices take the plain path with no shaper; inbound frames are delayed by a latency between min and max, in order. Verified in unit tests over loopback only: not yet measured in a guest under `network speed edge`, and `network speed` doesn't change the radio's reported data type), simee's `network loss <percent>|<up>:<down>|none` (stock has no loss command: each direction drops that percent of the guest's TCP, UDP and ICMP packets at the NAT, never ARP and never adb, which doesn't cross the NAT; drawn from a random stream per direction seeded once per boot; `network status` adds a download and an upload loss line while either is set; unit-tested with fixed seeds, not yet measured in a guest), simee's `network flows` (`tcp <guest end> <remote> <unix ms>` a line: when each TCP connection the guest opened reached the NAT as a SYN, on the host's clock, kept after the flow closes until the same ends open again, the 4096 most recent; `connections {bytes:true}`' Android `opened`, since the guest kernel keeps no open time), simee's `network dns` (`dns <id> <asked ms|-> <answered ms|-> <type> <rcode|-> <name> [<TYPE>=<value>/<ttl>]...` a line: the last 512 DNS messages to or from port 53 that crossed the NAT, kept raw in reused buffers behind their own lock, apart from the TCP path's (the NAT never waits on it: a message that arrives while the console copies the log goes unlogged) and joined into lookups when asked; `connections`' Android `host` and its `dns` rows, #651), `avd snapshot` (answers as stock does without snapshot support: `save`/`load` are a `KO`, `list` is empty, `del` succeeds), plus simee's `touch`, `clipboard` (`get`/`set` join words with single spaces; `get-hex`/`set-hex <hex>` carry the exact UTF-8 bytes, and a bare `set-hex` clears; `status` answers `pending`, `delivered` or `no-guest`; a command line is at most `clipboard set-hex ` plus the hex of the 16 MiB clipboard the pipe takes from the guest, so a saved clipboard always fits back: a longer line gets `KO: line over <n> bytes` and the session ends, #1420; before authentication a line is at most 4096 bytes, stock's line buffer, and at most 16 sessions wait to authenticate (64 sessions in all): a newcomer past that takes the place of the oldest one still unauthenticated after 500 ms, or is told `KO: too many console connections` and closed, #1586), `frames` (and `frames stats [window_s]`: the always-on frame monitor's rate, intervals and long frames, every guest post stamped on the host, #665), `sms list`, `xr` (Android XR), `car` (Automotive), `clock` (guest time: freeze, resume, step, rate; [Guest clock](#guest-clock)) |
| Discovery | `-list-avds`, `pid_<pid>.ini` running-instance file, `emulator-<port>` serial on stdout |
| Graphics | Home screen and apps render. virtio-gpu with gfxstream contexts on the host GPU: the guest's GLES through ANGLE on its Vulkan and, on images that map it (API 36 and newer, `VulkanVirtualQueue`), its UI and SurfaceFlinger drawn with Skia on that Vulkan, as stock's `GuestAngle` mode does, so the renderer runs without a GL backend (see "Vulkan-only renderer" below); Vulkan on MoltenVK (lavapipe fallback); Vulkan composition without GL, GL composition (as stock) when the renderer keeps GL for a guest on the GLES encoder (#1542). Host-visible memory via blob mapping; goldfish address space (PCIe, shared-slot allocator) and goldfish pipe (refcounted color buffers) for the ranchu gralloc; guest `screencap` and host screenshots both work |
| Input & sensors | `type_text` types US ASCII as key events, one every 5 ms, and pastes text with any other character whole (its control keys still pressed): it sets the guest clipboard to the exact text (`clipboard set-hex`), waits until `clipboard status` says the guest has taken it (the pipe counts the bytes the transport wrote into the guest; `no-guest` while no agent is connected), then presses Paste with `adb shell input keyevent 279`, which returns once the app has handled it. Images before API 34 map no Ctrl or Paste key (`qwerty2.idc` picks `qwerty.kl`), so `clear` there is Alt+Down, Shift+Alt+Up, Backspace (#1410, "Typing non-ASCII text: device check"). The clipboard keeps the pasted text; only with `restore_clipboard` does it save the old contents first and put them back after `clipboard_settle_ms` (default 500). Nothing tells the host when the app has read the clip, so a slow app can still paste the old text after a restore: raise the wait. A paste waits 50 ms after `delivered` and, when more text follows, 50 ms after Paste: the guest sets its clip, and Gboard learns of the paste, a moment after each step returns ("Typing non-ASCII text: device check", #1120). Not yet checked on a device: the clipboard pipe on API 32, the guest's own limit on a long clip, and clear and select on API 29, 30, 32 and 35 (#1420). virtio-input touchscreen, keyboard and rotary, plus stock's dual-mode mouse on XR images. The keyboard is stock's `qwerty2` (0627:0001, stock's key set), so goldfish's `qwerty2.kl` applies: HOME, D-pad center (`KEY_CENTER`), Recents (580), media and stem keys arrive. The console takes every stock `KEY_*` name and numeric codes. `qemud:sensors` lists the AVD's sensors by stock's rules (`hw.sensor*` flags; heart rate and wrist tilt on Wear OS API 28+; the hinge on foldables) with live values, sent every `set-delay` tick as stock does, or with `-sensors-on-change` once on enable and then only on a change (at most once per `set-delay`; opt-in: the audit in #204 found the every-tick feed at 65–75 host wakeups a second on an idle phone, not yet re-measured with the flag). The flag needs API 31+: those images' multihal sensors HAL replays each continuous sensor (accelerometer, gyroscope, magnetometer) from its last value at the app's rate and already drops repeated on-change values, so apps see little change. API 29's and 30's HALs pass on only what the host sends, so continuous sensors would stop streaming; below API 31 emu prints a notice and keeps the stock feed; GNSS over `qemud:gps`; goldfish battery; fingerprint; clipboard |
| Telephony | AT modem on a virtio-console `modem` port: the radio HAL registers on LTE with a loaded SIM; incoming SMS and calls from the console |
| Bluetooth & UWB | A built-in Bluetooth 4.2 controller on stock's `bluetooth` port and a UCI responder on its `uwb` port (a named console, the guest's `hvc2`), with no peers: the stack starts at boot and stays up, `cmd bluetooth_manager disable`/`enable` both work, UWB reports READY, and `IUwb` is looked up once instead of about once a second (API 36, 5 minutes of logcat, 2026-11-25). Discovery finds nothing by default; with a netsim group (`-bt-netsim`, a `bt-netsim` link) devices discover and bond through netsimd ([Bluetooth and netsimd](#bluetooth-and-netsimd), [research](research/bluetooth.md), [#31](https://github.com/kaeawc/simee/issues/31), [#435](https://github.com/kaeawc/simee/issues/435)) |
| Audio | virtio-snd as ALSA card 0 (one playback and one capture stream; S16/S24/S32/float, 8–48 kHz, mono or stereo), on images that enable `VirtioSndCard` (phone, Wear, TV, XR) and on Automotive, like stock. The ranchu audio HAL plays through it: guest output reaches the host's default output device through CoreAudio, resampled to the device's own rate. A host stream is open only while the guest's PCM stream runs, so a device that plays nothing opens no host audio. Capture is silence unless `-allow-host-audio`, which records the host's default microphone, as stock; `-no-audio` keeps the card but opens no host device. Devices simee starts (`simee boot`, `boot_many`, the API) are silent (`-no-audio`) unless booted with `audio` (`simee boot --audio`); the desktop app boots with audio, since a person is watching. Booted with the card on phone API 35, 36, 37, Wear (API 37) and TV (API 36) |
| Network | virtio-net at stock's net slot (26, MAC `52:54:00:12:34:56`), so the guest has the `eth0` the radio HAL configures from the modem's `+CGCONTRDP` reply (10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3). Behind it, a user-mode NAT in the emu process (`crates/emu-vmm/src/net`, smoltcp for TCP; no root, entitlement or host interface): TCP, UDP and ping (unprivileged ICMP sockets) to anywhere the host reaches; 10.0.2.2 is the host's loopback and 10.0.2.3 forwards to the host's resolver (`/etc/resolv.conf`), as on stock. The cellular network validates (NetworkMonitor's HTTPS probe returns 204). The guest is untrusted, so its flows are capped by emu's open-file limit (raised at start to 10240 on macOS): 1024 TCP connections (256 still connecting; a SYN past that is reset), 512 UDP and 64 ICMP flows, with 128 descriptors kept for the console, adb bridge and display; a DNS flow closes at its last answer. `EMU_NET=link` keeps the link and drops the NAT (for `scripts/net-bench.sh`). Not yet: IPv6, inbound port forwarding (`redir`), IP fragments from the guest, VPN-scoped resolvers |
| Wi-Fi | Images that enable `VirtioWifi` (API 31 and later), with `EMU_VIRTIO_WIFI=1`: a virtio mac80211_hwsim radio (slot 13; stock's `virtio-wifi` on PCI), so the guest's `wlan0` (`02:<port>:00:00:00`) associates with an open access point in emu, "AndroidWifi" (stock's BSSID, channel 6, legacy rates to 54 Mbps), and gets 10.0.2.16/24 from the AP's DHCP server; its traffic goes through a second NAT with eth0's limits split between the two and the console's `network` conditions applied to both. Android saves the network at every boot (`googlesdksetup`) and makes it the validated default network, as on stock; `svc wifi disable` falls back to `eth0`. Code: `crates/emu-vmm/src/net/wifi/` (802.11, hwsim's netlink messages, DHCP; unit-tested on any host) and `virtio/wifi.rs`. Stock comparison: `docs/reference/stock-board.md` "Wi-Fi". Not yet: on by default, WPA networks, more than one station, IPv6, Wi-Fi between devices |
| Images | Phone API 35, 36, 37 and Wear boot (5–8 s warm; Wear gets stock's +512 MB below 1 GB). Phone API 31, 32 and 33 (`google_apis`) boot to the launcher and API 31 and 33 show Gboard (2026-11-26; boot times not yet measured); the Bluetooth stack on API 31 and 32 stays up since the controller answers Read Encryption Key Size (#78; an API 32 phone's adapter stayed on for 5 minutes with no stack restart and 0 crashes, 2026-11-26), and `screenrecord` records on both since they draw over the goldfish pipe (#64; 5 s while swiping: 159 frames at 720x1280 on API 31, 168 on API 32, 2026-11-26). AutoMobile's harness (booted `-no-audio`): API 31 and 33 pass 40 of 43 tools and API 32 39 (all fail the two audio tools and snapshots; API 32 also `recentApps`, over virtio-gpu too, 2026-11-26). Automotive: the vehicle HAL channel (`qemud:car`) and the virtio-snd card are implemented but not yet booted ([Automotive](#automotive)). Android XR (`google-xr`, `android-xr-*`, `ai-glasses`; provisioned from the `google_xr` site) gets the dual-mode mouse and `qemud:xr_service` (console `xr`); `ai-glasses` 36 and `google-xr` 34 boot ([Device check](#device-check-435-1455)), the XR behavior is not yet exercised: it gets the virtio-snd card too |
| Wear OS | New AVDs: 512 MB (booted with stock's +512 MB), `hw.mainKeys=yes`, no D-pad, and for round screens `boot.prop`'s `ro.emulator.circular=true`, which reaches the guest as a `qemu-props` property and bootconfig `androidboot.emulator.circular=1`. The rotary turns 15 units (degrees) per click, like stock; the console's `EV_REL:REL_WHEEL:<n>` stays raw |
| TV | New AVDs: 2 GB, `hw.mainKeys=yes`, `hw.dPad=yes`. The D-pad keys, center included, reach the guest through `qwerty2.kl`; not yet checked on a running TV image |
| Hardware keys | `qemu.hw.mainkeys` follows the AVD's `hw.mainKeys` (stock's default yes hides the navigation bar); phone, tablet, foldable and automotive AVDs created by simee write `no` |
| AutoMobile | API 37: 38 of 44 harness tools pass; open: network shaping, gRPC audio, VM snapshots. The console now accepts `network` and answers `avd snapshot` the way stock does when it can't snapshot; the harness hasn't been re-run since |
| Desktop app | simee's window (`desktop/`), shared with iOS devices: AVD list, start/stop, live guest console, live screen with touch and form-factor controls (Back/Home/Recents/Power, rotate, hinge, rotary, D-pad) over `<avd>/simee/display.sock` (on Windows an owner-only named pipe, `\\.\pipe\simee-display-<hash>`) |

## Quick start

```bash
cargo run -p simee-emu -- -list-avds
cargo run -p simee-emu -- -avd <name> -show-kernel -verbose   # first boot formats and encrypts /data
adb -s emulator-5554 shell                              # once adbd is up
adb -s emulator-5554 emu kill
make shim && export ANDROID_HOME=~/.simee/sdk          # make tools launch simee as "emulator"
cd desktop && cargo run                                 # the desktop window (iOS and Android)
simee list --platform android                          # the same AVDs through simee
```

`cargo run` signs binaries with the `com.apple.security.hypervisor` entitlement
(`scripts/sign-run.sh` is the cargo runner); Hypervisor.framework refuses unsigned callers.

Flags: `-avd`/`@name`, `-port`, `-cores`, `-memory`, `-read-only` (all disk writes kept in
memory, several instances per AVD), `-wipe-data`, `-show-kernel`, `-verbose` (prints vCPU exit
counts at shutdown), `-no-boot-anim`, `-prop NAME=VALUE` (to the guest's `qemu-props`, as stock;
recent images set most names as `vendor.NAME`, so it can't change the image's own properties),
`-debug-boot` (one boot of a user-build Play Store image in which `adb root` works: a debug
ramdisk with the userdebug SELinux policy of the `google_apis` image of the same API level, and
`androidboot.verifiedbootstate=orange`; refused, with the `emu -provision` line, when that image
isn't installed; what it changes is measured in
[device-links.md](design/device-links.md#play-store-phones-424)). The rest of the SDK emulator's
flags are accepted and ignored for now.

## Linux hosts with KVM

`emu` also runs the stock board on arm64 Linux under KVM
([#54](https://github.com/kaeawc/simee/issues/54)). The same arm64 system images, board and GIC
model are used; only the hypervisor backend differs (`crates/emu-vmm/src/hv/kvm.rs` over
`crates/emu-kvm`).

Host requirements:

- **An arm64 Linux host with KVM**: Graviton or Ampere bare metal, Asahi, or any arm64 machine
  whose kernel booted at EL2. `emu -accel-check` reports whether KVM is usable and, if not, how
  to fix it. The kernel needs KVM's stable API with ioeventfd, irqfd, in-kernel PSCI 0.2 and
  `KVM_CAP_IMMEDIATE_EXIT` (any kernel since 4.13); `emu` checks these when it starts.
- **A GICv3 interrupt controller.** The stock board is GICv3, and KVM can only offer a guest the
  GIC generation the host has. GICv2-only hosts, such as the Raspberry Pi 5 (GIC-400), are
  refused with that reason.
- **Access to `/dev/kvm`, without root**: join the group that owns it (`sudo usermod -aG kvm
  $USER`, then log in again). `emu` checks this up front and prints that fix when access is
  denied, or how to get KVM when there is no `/dev/kvm` (module, firmware, nested
  virtualization).
- **No host GPU rendering yet.** Loading the Linux gfxstream renderer (`libgfxstream_backend.so`)
  belongs to the no-KVM work ([#55](https://github.com/kaeawc/simee/issues/55)), so Linux boots
  have no graphics until it lands.

What KVM does in the kernel, where Hypervisor.framework makes `emu` do it in userspace:

| | Hypervisor.framework | KVM |
| --- | --- | --- |
| Device interrupts | `hv_gic_set_spi`, then `emu` kicks the routed vCPU out of the guest (`wake.rs`) | `KVM_IRQ_LINE` from the device's thread; the in-kernel vGICv3 kicks the vCPU |
| WFI and the arch timer | host-side waits for the timer deadline, polled every 1 ms while an SGI could arrive | in the kernel; the vCPU thread sleeps inside `KVM_RUN` |
| PSCI CPU_ON/OFF/SUSPEND | `emu` (`hv/hvf.rs`) | in the kernel (`KVM_ARM_VCPU_PSCI_0_2`); only SYSTEM_OFF/RESET return, as system events |
| virtio QueueNotify | an MMIO exit to userspace per notify | an ioeventfd per queue: the store completes in the kernel, and a dispatcher thread passes it to the device |
| MMIO decoding | from the data abort's syndrome | decoded by the kernel |

Interrupts use `KVM_IRQ_LINE` rather than irqfd because the board's SPIs are level-triggered
(the DT says so, as stock's does). An irqfd raises an edge and needs a resample eventfd and an
EOI round trip to emulate a level. `KVM_IRQ_LINE` sets the level directly, with the same cost (one
syscall from the device thread) and no vCPU involved. `emu-kvm` has irqfds for device threads in
another process (vhost-user), which only hold a file descriptor.

Verified so far: `scripts/kvm-smoke.sh` boots an arm64 Linux kernel on the board under KVM. The
guest brings up its secondary vCPUs through in-kernel PSCI and writes 2000 lines through
virtio-console, whose QueueNotify stores all complete in the kernel. It then powers off through
PSCI SYSTEM_OFF. With no arm64 KVM host available, the script runs KVM inside an emulated arm64
machine with EL2 (QEMU TCG, `virt,virtualization=on,gic-version=3`). That proves the backend is
correct, not that it is fast. GitHub's hosted arm64 runners don't expose `/dev/kvm` (their kernel
logs `kvm: HYP mode not available`), so CI runs the emulated smoke test on x86_64. On an arm64
KVM host, run it natively with `scripts/kvm-smoke.sh --native`, or dispatch the `kvm-arm64`
workflow on a self-hosted runner. Not yet verified: an Android boot on arm64 KVM hardware and
numbers against stock on the same host ([benchmarks](benchmarks.md#not-yet-measured)).

## Layout

| Path | What |
| --- | --- |
| `crates/emu-hvf` | Safe wrappers over Hypervisor.framework: VM, vCPUs, GIC, guest RAM with zero-copy file I/O. One of the few crates allowed `unsafe` (see AGENTS.md). |
| `crates/emu-vmm` | The machine: memory map (`layout.rs`), device tree (`board.rs`), the hypervisor seam and its backends' vCPU loops (`hv/`; HVF's PSCI is in `hv/hvf.rs`), what the loops share (`vcpu.rs`), MMIO bus, PL011/PL031, virtio-mmio transport, blk, rng, vsock, snd, host pipe services (adb bridge, `qemud:boot-properties`, `qemud:car`, ...) |
| `crates/emu-avd` | AVD discovery and config (`~/.android/avd`, `config.ini`, system image), form factor (`Avd::profile`), running-instance advertisements, bootconfig encoding |
| `crates/emu-sdk` | Java-free SDK provisioning: repository manifests, verified downloads, unpacking, the on-demand renderer (`emu -provision`, `-provision-renderer`) |
| `crates/emu-ext4` | Native ext4 formatter for first-boot userdata: writes only metadata, so a fresh 10 GiB image takes under 1 MB on disk |
| `crates/emu-fdt` | Flattened device tree writer |
| `crates/emu-container` | Host probe, backend selection (KVM, container, TCG) and the Redroid-style container launcher for Linux hosts with binder ([below](#container-backend-linux-with-binder-and-no-kvm)) |
| `apps/emu` | The `emu` CLI: SDK-emulator-compatible flags, per-AVD instance state, console server, display server |
| `crates/sim-android` | The client front ends use: AVDs as devices, starting `emu`, the console and display-socket clients |
| `desktop/` | simee's Rune window (both platforms), its own workspace |
| `docs/` | [Stock board reference](reference/stock-board.md), [desktop and display design](design/desktop-and-display.md), [roadmap](roadmap-android.md) |
| `scripts/` | Cargo runner that signs with the hypervisor entitlement, SDK overlay (`make shim`), AutoMobile harness (`make harness-android DEVICE=emulator-5554`) |

simee's state for an AVD lives in `<avd>/simee/` (disks, `console.log`, `emu.log`,
`display.sock`, `thumbnail.png`; a frame ring is POSIX shared memory `/simee-<pid>-<n>` with an empty `frames-<pid>-<n>.shm` beside it to find it by after a crash, or a `frames-<pid>-<n>.ring` file where the host has no shared memory); the stock emulator's files beside it
are never touched. Logs and frames can show what is on the device's screen, so the directory is
the user's alone (0700) and the logs, ring files, marks and thumbnail are 0600 (#1553). Whatever makes the
directory first (emu, its launcher, a clone, the `thumbnail` method) goes through
`emu_avd::private`, which also tightens a wider directory left from before when it is the
user's own (another user's, or a link, is left as it is). Windows has no modes: there the
per-user directory's access list keeps it private.

## Which `emu` simee starts, and AVDs the stock emulator runs

`simee boot`, `simee boot-many` and the desktop start the release `emu`, because a debug guest
boots several times slower. In order: `$SIMEE_EMU` (or `$EMU_BIN`) as given; an `emu` beside the
running executable unless that is a debug build's; this checkout's `target/release/emu`; an `emu`
beside the executable or `target/debug/emu` only when no release build exists; `emu` on the PATH.
A release `emu` older than the sources (`apps/emu`, `crates/emu-*`, `crates/sim-core`) is still
used, with a note on stderr; simee never builds it for you (`cargo build --release -p simee-emu`, then
`codesign -s - -f --entitlements scripts/hypervisor.entitlements target/release/emu`).

An AVD that `emu -create-avd` makes runs under the stock emulator too. Its `config.ini` has no
`fastboot.*` keys, so stock keeps its own default and quick-boots it from a snapshot as it would
an avdmanager AVD; emu has no snapshots and ignores those keys. (Earlier builds wrote
`fastboot.forceColdBoot = yes`, which made every stock boot of such an AVD cold: 15 s instead of
2.8 s. Delete that line from an older AVD's `config.ini` to get quick boots back.)

AVDs the stock emulator runs list as `Booted`. simee's `emu` advertises itself in a
`pid_<pid>.ini` in `~/Library/Caches/TemporaryItems/avd/running` (the stock discovery directory,
which macOS or a cache cleaner may empty: `emu` checks every 200 ms and writes its file back, #832).
A stock emulator run with `-grpc` empties that directory at its start and exit and keeps only
entries whose process's executable path has `emulator` in it or is stock's qemu binary, so simee
starts `<dir>/emu` as `<dir>/emulator/emu`, a hard link to it (#984): `sim-android` links it before
a launch, `scripts/sign-run.sh` after signing (codesign replaces the file, so the link comes
second; `cargo run -p simee-emu` goes through it too), the release archive ships the link, and the
SDK overlay's `emulator/emulator` already qualifies. A symlink doesn't: the kernel runs its
target's path. The process is still named `emu`, and `emu` itself runs as before. Where the link
can't be made (an unwritable directory, a bare `emu` from the PATH), emu runs as is and the 200 ms
check restores what stock removes.
The stock emulator 36.x (macOS) writes none. Stock 37.x (checked on 37.2.13, macOS, #927) writes
its own `pid_<pid>.ini` to the same directory, but only while its gRPC service runs (`-grpc
<port>`): a plain `-no-window` run, with or without `-grpc-use-jwt`,
writes none. Its keys are `port.serial`, `port.adb`, `avd.name`, `avd.id`, `avd.dir`, `cmdline`,
`emulator.version`, `emulator.build`, `launcher.dir`, `grpc.port` and `grpc.allowlist`, with no
`emulator=simee`. Setting `ANDROID_EMULATOR_DISCOVERY_DIR` didn't move it (the console's `avd
discoverypath` still names the default path; the qemu binary lists that variable among those its
crash reports record), so neither `emu` nor simee reads it. Every stock run holds
`<avd>/multiinstance.lock` and, unless `-read-only`, writes the qemu PID to
`<avd>/hardware-qemu.ini.lock`. simee takes a stock advertisement's PID first, else that lock's,
checks it is alive and a qemu started with the exact pair `-avd <name>`, and takes the ports from
the advertisement, else `-port N` (adb is N + 1) or `-ports C,A`, else from the emulator-range port
it listens on. The process facts come from the kernel for that one PID, with nothing spawned:
`/proc/<pid>` on Linux, libproc on macOS (`sim-android`'s `host.rs`), where a host-wide `ps -axo`
and `lsof` cost ~60 ms each. A call on one AVD reads only that AVD's lock. A server remembers a
qemu's command line and ports by (PID, start time), so a PID the kernel hands to another program
is asked about again; an emulator is never listed from memory alone, as every call reads the locks
and checks the PID is alive. The parsed pointer and `config.ini` of each AVD are remembered by
(path, mtime, ctime, size, inode) in `emu-avd` (the change time catches a same-size file put back with its old mtime), except files changed in the last 2 s, so resolving a
device reads no AVD file that hasn't changed. The listing of the AVD home is remembered too, by the
directory's own stamp, which an entry that comes, goes or is renamed over changes; a listing
with a link among the pointers or a failed read is not remembered.
`simee info` shows `running.emulator` (`stock` or `simee`), the serial, ports and PID. What needs
simee's `emu` (touch, keys, wheel and frames over `display.sock`, the touchpad) says so and names
the fix instead of failing on a missing socket. `shutdown` interrupts the qemu process
(`kill -INT`, a clean exit for the stock emulator with no console session), after re-checking
that the PID still is a qemu running that AVD. `simee list` does not mark the emulator yet: `DeviceInfo` has no
field for it.

## Rendering modes

`emu -gpu MODE` takes the stock emulator's names, and an AVD's `hw.gpu.mode` in `config.ini`
applies when no `-gpu` flag is given (the flag wins). An unknown mode is an error that lists
the valid ones. Every mode renders through gfxstream; what differs is the Vulkan driver under it.

| Mode | Runs on | Use it when |
|---|---|---|
| `auto`, `host` (default) | the host GPU through MoltenVK/KosmicKrisp; lavapipe if MoltenVK fails here | a normal desktop session |
| `lavapipe`, `swangle`, `angle_indirect` | lavapipe, software Vulkan on the CPU | no GPU, CI, headless hosts |
| `swiftshader`, `swiftshader_indirect` | SwiftShader, software Vulkan on the CPU (Linux hosts only; see below) | comparing against lavapipe |
| `software`, `guest` | lavapipe, with stock's notice that guest rendering isn't supported | an AVD configured that way keeps booting |
| `off`, `none` | no renderer; the guest boots without graphics | boot-only checks (flag only; `hw.gpu.mode=off` in `config.ini` is ignored) |
| `metal` (flag only, experimental) | `host`, and posted frames also go to simee's encoder as IOSurfaces copied on the GPU instead of read back | measuring the Metal present path (#356, docs/research/metal-present.md) |

SwiftShader doesn't work on macOS hosts: the renderer aborts at init with "Failed to find memory
type for ColorBuffers" (6 of 6 boots on API 30 and 36, M3 Max, 2026-11-27, #397). So `emu -gpu
swiftshader` (or `swiftshader_indirect`) is refused up front with "use -gpu lavapipe", and an AVD
whose `hw.gpu.mode` says `swiftshader` runs lavapipe instead and prints a notice. Linux hosts are
unchanged.

Rendering inside the guest (virtio-gpu 2D with Mesa in the image) isn't possible with SDK
images: a scan of the API 34 to 37 system images found none that ships a guest renderer, and
stock 37.2.13 reports "the system image does not support guest rendering" and falls back to
lavapipe for an AVD configured for it. `emu` does the same and prints that notice once.

## Typing non-ASCII text: device check

[#1120](https://github.com/kaeawc/simee/issues/1120)'s device check found that `type` didn't enter non-ASCII
text on any level ([#1410](https://github.com/kaeawc/simee/issues/1410)). After #1410's fix, 2026-12-01: `simee call
type` with `clear: true` on an Apple silicon Mac, simee's `emu`, one fresh AVD per level from the installed
`google_apis` arm64 image, in Settings' search bar, the text read back from the focused `EditText` with
`uiautomator dump` and compared exactly; 5 runs of each string per level. API 32 and 35 weren't rerun (32 has
33's layout, 35 has 34's and 36's). Compose and WebView fields were checked on 2026-12-06, below.

| API | Ctrl and Paste keys in the layout | `héllo wörld` | `日本語テキスト` | `emoji 😀👍🏽` | `mixed ASCII then ünïcödé` | `mixed ASCII then ` (`mode: keys`) | `abc def` (`mode: keys`) | `restore_clipboard: true` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 31 | no (`qwerty.kl`) | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | pass |
| 33 | no (`qwerty.kl`) | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | pass |
| 34 | yes | 5/5 | 5/5 | 5/5 | 5/5 | 4/5 (one gave `mixed `); 10/10 of a longer string | 5/5 | pass |
| 36 | yes (`qwerty2.kl`) | 5/5, and 10/10 more | 5/5 | 5/5 | 5/5 | 5/5; 10/10 of a longer string | 5/5 | pass |

Before the fix, every non-ASCII string failed on API 31 to 33 (`héllo wörld` gave `ahvllo wvrld`), `héllo wörld`
gave `höllo wörld` on 34 to 36, and `mixed ASCII then ` typed as ` then `. What changed, and why:

- **No Ctrl before API 34, under stock too.** Those images' `qwerty2.idc` says `keyboard.layout = qwerty`, and
  `qwerty.kl` maps neither Ctrl (scan code 29) nor Paste (135): `dumpsys input` shows
  `KeyLayoutFile: /vendor/usr/keylayout/qwerty.kl`. The file is chosen by the keyboard's name and ids, which are
  stock's (`qwerty2`, 0627:0001), so stock's emulator gets the same layout; giving the guest a Ctrl would mean a
  keyboard stock doesn't have. So the paste is KEYCODE_PASTE injected with `adb shell input keyevent 279` on every
  level, and `clear` before API 34 is Alt+Down, Shift+Alt+Up, Backspace (keys `qwerty.kl` has; TextView and Compose
  both take them). `adb shell input keycombination 113 29` (Ctrl+A) selects on API 33 but types `a` on API 31.
- **The paste waits for the app.** `input` returns once the app has handled the key, so the clip has been read before
  the next `set-hex` and before later keys. The guest never echoes a clip the host set back over the pipe (checked on
  33 and 36), so there is still no signal that the guest clipboard holds it; a fixed pause covers the agent's read
  (below).
- **Text with a non-ASCII character is pasted whole** (control keys still pressed). Gboard commits a typed key
  asynchronously, so a key just before a paste could land after it: split into keys and pastes, `héllo wörld` gave
  `héllo öwrld` in 2 of 10 runs on API 36; pasted whole, 10 of 10 passed.
- **Keys are paced, 5 ms apart.** The ASCII loss was a burst: every `event send` written to the console at once.
  On API 36 a 34-character string sent that way lost stretches in 3 of 3 runs. A 64-character one with each
  stroke answered before the next and no pause lost text in 2 of 5 runs; with 3, 5 or 10 ms between strokes, in none
  of 10 each. The host was busy (1-minute load 50 to 110 on 16 CPUs) throughout.
- `restore_clipboard: true` puts the old clip back on every level.

**A pause on each side of a paste (2026-12-06).** `olé\nnaïve` in `auto` mode (a paste, Enter, a paste) came out
right in 0 of 8 runs in Google Contacts' Notes field on API 36 (`\nnaïve`, `olénaïve`): the field autocorrects
(`inputType` 0x2c001), and an Enter sent milliseconds after Paste reached Gboard before Gboard had seen the paste,
so it dropped the Enter or replaced the pasted word. A test app with a clip listener showed the other gap: the guest
sets its clip about 10 ms after `delivered`, and a Paste pressed in that window pasted the old clip once in 56 runs
(`olé\nolé`). With 20 ms between the steps 8 of 8 passed; `type` now waits 50 ms after `delivered` and 50 ms after a
Paste that more text follows (`textedit::ANDROID_PASTE_SETTLE`). After it, on simee's `emu`, fresh `google_apis`
arm64 AVDs, read back exactly (a test app's text listener, or `uiautomator dump` of the focused field):

| Field | API 36 | API 31 |
| --- | --- | --- |
| Contacts Notes (View, autocorrects), `olé\nnaïve` `auto` | 45/45 | 15/15 |
| Test app multi-line `EditText`, `olé\nnaïve` `auto` | 15/15 (0x2c001), 40/40 (0x20001) | 15/15 |
| Messages "To" (Compose on 36; `MultiAutoCompleteTextView` on 31), `Zoë 東京 🎉` with `clear` | 10/10 | 4/4 |
| Compose "To": `abc naïve 漢字 👍 x`; `select all` then `done 😀` | 5/5; pass | not run (no Compose field on the image) |
| `android.webkit.WebView` `<textarea>` and `<input>`: `Zoë 東京 🎉`, mixed with `\n`, `clear`, `select all` | pass | WebView 91's renderer crashes at start (SIGSEGV in TrichromeLibrary), so not run |
| View, WebView: `select word_left` (36) or `left` 5 (31), then `Ünïcode` | pass | pass |

Typed keys go through the input method like a hardware keyboard's: in a field that asks for capitals (Compose's
"To", a WebView input, Contacts after `clear`), Gboard turned a typed `hello` into `Hello`. A paste isn't changed.

## App preferences

The `prefs_*` methods ([docs/api.md "App preferences"](api.md#app-preferences-prefs_)) read,
write and watch an app's preferences with no SDK in the app. On Android they reach the files the
app keeps in its data dir, over adb (`crates/sim-api/src/prefs/android.rs`):

| Store | File in the app's data dir | Store id | Read and written as |
| --- | --- | --- | --- |
| SharedPreferences | `shared_prefs/<name>.xml` | `shared_prefs/<name>.xml` | Android's `XmlUtils` map, written as `FastXmlSerializer` writes it (`android/xml.rs`) |
| DataStore preferences | `files/datastore/<name>.preferences_pb` | `datastore/<name>.preferences_pb` | Jetpack DataStore's `PreferenceMap` protobuf, with no schema compiler (`android/datastore.rs`) |

- `prefs_stores` lists the files of both kinds that the app has. Any other file (a Proto
  DataStore's `<name>.pb`, a database) isn't a preference store here.
- `prefs_read` reads each file's bytes back through one adb shell in the data dir and parses them
  on the host. While `<name>.xml.bak` exists, a SharedPreferences store reads as the backup,
  since that is what the app loads: Android renames the file to `.bak` while it rewrites it and
  restores it after a crash. What a map can hold that no type here holds exactly (`<null>`,
  `<double>`, the arrays and nested maps `XmlUtils` knows, a DataStore `Value` with nothing set)
  reads as `unsupported`, and a write keeps it as it was, so editing one key never drops another
  the app reads. Android 12's binary XML (`ABX`) is used for system files, never an app's
  preferences, and is refused by name.
- `prefs_write`, `prefs_delete` and `prefs_batch` change one store; a batch is checked whole and
  written once.
- `prefs_watch` follows the app's stores (or one) as described below.

**Why a write stops the app.** A running app keeps its preferences in memory and writes the
whole copy back on its next `apply`/`commit` (or DataStore update), over a write made under it.
Each of its other processes (`<package>:<name>`, a sync service) does the same. So a write that
changes something, while any of the app's processes runs, goes in this order:

1. Stop the app with `am force-stop`, which ends every process of it. When its processes can't
   be listed, the app is stopped whatever runs.
2. Read the store again, since the app's last write may have landed after the first read.
3. Apply the ops and write the file atomically: a temp file beside it, renamed over it, with the
   owner, mode and SELinux label the file had.
4. Remove a stale `<name>.xml.bak`, which the app would otherwise restore over the write.
5. Launch the app again if its main process was running (`app: "relaunched"`). A background
   process alone isn't restarted: it starts again when the app or the system asks for it. When
   the launch fails, the answer is `app: "stopped"` with a note, and the app reads the new values
   when it next starts.

A value the file can't take is refused before anything is stopped. A write that changes nothing
(a delete of a key that isn't there, a value the key already has) touches neither the file nor the
app (`app: "untouched"`). `visible` is always `now` on Android: the app either wasn't running or was
stopped, and reads the new file when it starts.

**How the feed polls.** `prefs_watch` keeps one adb shell open in the app's data dir and polls it
every 250 ms (`POLL` in `prefs/android.rs`). Each poll is one script: the `cksum` of every store
file, backups first, with no file read back. Only the stores whose checksum moved are read and
diffed key by key. A file that doesn't parse, or that went away between its checksum and its read
(a write caught halfway), is read again on the next poll. A store one poll doesn't find is
reported removed only when the next poll doesn't find it either, since a write in progress can
rename it away for a moment. When the shell ends, the feed opens one new shell; when that fails
too (the device stopped), the feed ends.

**inotifyd instead of the poll (evaluated, not adopted; #179).** Toybox's `inotifyd`, run as
`run-as <package> inotifyd - shared_prefs:wMymnd files/datastore:wMymnd`, runs as the app and sees
every write on API 36: SharedPreferences renames the file to `.bak`, writes the new one and closes
it (`m`, `y`, `n`, `w`, `d`); DataStore writes `<name>.preferences_pb.tmp` and renames it over the
store (`n`, `w`, `m`, `y`). A DataStore file moves almost as soon as `edit` returns, and a
SharedPreferences file only after `QueuedWork`'s 100 ms `apply` delay, so on the poll most of the
feed's latency is the poll interval and the read after it, not the app. An event-driven feed would
answer in about one read after the file lands, but the guest's `inotifyd` outlives the adb client
that started it (the feed would have to kill it by pid through the same `run-as`), and it watches
only directories that exist, so an app with no `files/datastore` yet needs the poll anyway.

**Apps that aren't debuggable.** Every call reaches the data dir the way the app-file methods
do (`sim_android::files`), trying these in order:

1. `run-as <package>`, which runs as the app's own uid. Android allows it only for a debuggable
   app, so a debug build works on any image, Play Store images included.
2. Root, for an app that isn't debuggable: adbd already running as root, or `su 0`. Both exist
   only on userdebug and eng system images, such as `google_apis`, not on the production
   `google_apis_playstore` images. `su 0` leaves adbd and the forwards through it alone.

The preferences methods never run `adb root`, unlike the file methods' `root: true`: it restarts
adbd, which drops the device's adb forwards and open shells. Through root, reads, writes and the
feed work as they do through `run-as`. A write keeps the file's owner, mode and SELinux label, so
the app can still read a file root wrote. A release app on a production image is refused, and the
error gives why each way failed (`run-as: package not debuggable`, no root) and what would work: a
debuggable build of the app, or a userdebug or eng system image (`google_apis`, not
`google_apis_playstore`).

## Benchmarks

`scripts/android-bench.sh` boots an AVD the same way under either emulator and measures it. The
current numbers, cold and warm, and how they were taken are in [benchmarks.md](benchmarks.md).

Both run guest code natively on the CPU. The differences are in the VMM: no
userspace GIC, fewer device threads, and RAM that is only committed when touched.

## Provisioning without Java

simee needs a system image, platform-tools (adb) and, for graphics, the gfxstream renderer.
Java, sdkmanager, avdmanager, Python, e2fsprogs and the full emulator package aren't required
(userdata is formatted natively by `crates/emu-ext4`). The `emu` binary provisions the rest
itself:

```bash
emu -list-images -tag google_apis                       # stable arm64 images for this host
emu -provision 36 -create-avd small36                   # platform-tools + google_apis image + renderer + AVD
emu -provision 35 -tag google_apis_playstore -create-avd play35 -lcd 480x800@240 -cores 2 -memory 1536
emu -provision 36 -dry-run                              # resolve only: URL, size, sha1, install dir
emu -provision 36 -no-renderer                          # skip the renderer (boots without graphics)
emu -provision 34 -tag android-automotive               # no plain 34 image: picks the newest, 34-ext9
emu -provision-renderer                                 # install or update just the renderer
emu -provision-dhu -dry-run                             # Android Auto's Desktop Head Unit: URL, size, sha1, license
emu -provision-dhu -accept-licenses [-dhu-beta]         # install it into <sdk>/extras/google/auto
emu -provision-tracing 1.0.1 [-dry-run]                    # libtracing_perfetto.so for ui_updates trace: URL, size, SHA-256 pinned
emu -create-avd NAME -sysdir system-images/android-36/google_apis/arm64-v8a -lcd 720x1280@320
emu -create-avd NAME -sysdir ... -no-golden             # a pristine first boot: no golden user data
emu -create-avd NAME -sysdir ... -profile software-lite # a phone for software mode: 540x960, 30 Hz (below)
```

`-create-avd` (and `-provision ... -create-avd`) also keeps one settled "golden" user data per
system image: the first AVD of an image boots once to the launcher and is stopped, and every later
AVD of that image starts from a copy-on-write clone of it, skipping the first boot's extra minutes
(apexd decompressing the image's compressed APEX files, `system_server`'s first-boot work). How it
is keyed, locked and invalidated, and what it saves, is in [farm-android.md](farm-android.md#golden-user-data-per-system-image).

`-provision-dhu` fetches Google's Android Auto Desktop Head Unit (`extras;google;auto`) only when
asked. It is under the `android-sdk-license` terms, which don't allow redistribution, so simee
never bundles it and refuses to install it without `-accept-licenses`; `-dry-run` needs no
acceptance. The archive is chosen per host (macOS arm64 and x64, Linux x64, Windows x64; any other
host is told which have one), stable (r2.0) by default and `-dhu-beta` for r2.1, checked against
the manifest's size and sha1, unpacked beside its final name, `desktop-head-unit` made executable
and the directory moved in whole (the replaced copy is set aside under `.downloads`). Archive members
that are absolute or contain `..` are refused, and so is a program that is a symlink. It lands in the
SDK's own `extras/google/auto`, so an install by Android Studio's SDK Manager is reused when it is
the requested revision or newer. simee records the revision and channel it installed in `.simee-dhu`; a
newer revision installs over it, and so does `-dhu-beta` over the same revision's stable install. A
stable request over a newer beta installs nothing; to go back to stable, delete
`<sdk>/extras/google/auto` and rerun.

`-provision-tracing VERSION` fetches `libtracing_perfetto.so` (Apache-2.0, from Google's Maven)
only when asked, for `ui_updates {source: "trace"}` on apps that bundle Compose's runtime-tracing
without it. Each pinned version carries the AAR's size and SHA-256 in `emu-sdk`'s `tracing.rs`; an
archive that differs is deleted and never unpacked, and a version that isn't pinned is refused
naming those that are. `jni/<abi>/` is unpacked into `<sdk>/simee/tracing-perfetto/<version>/` and
moved in whole. `$SIMEE_MAVEN_BASE_URL` points at a mirror (the pin still applies).

`crates/emu-sdk` reads Google's repository manifests (`repository2-3.xml`, and
`sys-img/<tag>/sys-img2-3.xml` per tag), picks the newest stable archive for the host
(platform-tools for the machine it runs on; system images are host-independent; the renderer is
Apple silicon's on macOS and the host's own elsewhere, so Linux x86_64 gets the `.so` one; Google
publishes none for arm64 Linux), downloads it with the system's `/usr/bin/curl` (resumable, into `$ANDROID_HOME/.downloads`),
checks size and sha1, unpacks it with `/usr/bin/unzip` into a staged directory
(`.downloads/staged/<package-path>/<revision>/`, with a `staged.json` naming the package,
revision, sha1, URL, time and size; built in a hidden directory beside it and renamed into
place whole) and then applies it: a rename into the standard SDK layout.
A complete install it replaces is kept as the package's one rollback copy
(`simee/previous/<package-path>/<revision>-<unique>/`, its `previous.json` written before the
copy moves in), until the next apply of that package or 7 days, and every apply and rollback is
a line in `simee/tooling/history.jsonl` (revisions as the manifest writes them: `36`, not
`36.0.0`). Staging, applying and rolling back a package hold its lock
(`simee/locks/<package>.lock`), so two installs of one package take turns. What an interrupted
run leaves (scratch under `.downloads/scratch/`, half-built stages, rollback entries with no
package) is removed by the next run on that package or by pruning, except a scratch directory
marked `KEPT` after an undo failed, which holds what to move back by hand.
Installed packages are skipped, manifests are cached for a day, and the archive is deleted once
unpacked. Disk images (`*.img`) don't go through a plain unzip: each streams out of the archive
(`unzip -p`) into a file where only non-zero 4 KiB blocks are written, so zero runs stay holes.
Most of a system image is zeros: TV 34's 8.6 GB `system.img` takes 1.4 GB and reads back
byte-identical. Unpacking TV 34 took 64 s instead of 4 min 48 s (unzip writing 8.6 GB, then a pass
reading it back to punch holes) on a Linux VM, against a 40 s floor for inflating it at all. The SDK is `$ANDROID_SDK_ROOT`/`$ANDROID_HOME`, else Android Studio's default
(`~/Library/Android/sdk` on macOS, `~/Android/Sdk` on Linux). `SDK_TEST_BASE_URL` (the variable sdkmanager honors) points provisioning at another repository,
a mirror or a `file://` copy. An API level a tag publishes only
at extension levels (Automotive's API 34 and 35) resolves to the newest of them. Provisioning
works on Linux too, for preparing images and AVDs; there `-provision` skips the renderer, since
only Apple silicon boots guests so far, and `-provision-renderer` installs the Linux one (267 MB
on disk from a 350 MB archive, 37.3.10).

**The renderer** comes out of the SDK's `emulator` package, fetched on demand: the archive
(420.6 MB for 37.3.10) is verified like any other, but only `emulator/lib64/**` minus
`lib64/qt/**` (the stock window's Qt libraries) is unpacked, plus `LICENSE` and `NOTICE.txt`:
498 MB on disk instead of the package's 1.32 GB. That keeps everything the renderer loads: the
backend and its `@rpath` libraries, the shader translator it opens by name, `gles_angle`, and
the Vulkan loader, ICDs (MoltenVK, lavapipe with its LLVM, SwiftShader) and validation layers.
It goes to `$ANDROID_HOME/simee/renderer/<revision>/` (with a `renderer.properties` marker
recording revision and sha1, and a `current` symlink to the newest), never `emulator/`, so
sdkmanager's own package tracking is never confused. `-provision` installs it unless the SDK
already has a renderer; `-provision-renderer` updates to the newest stable revision. Older revisions
are not removed at install (a running emu may still load a library from the one it started
with): the one `current` named before is recorded in `simee/renderer/previous.json` as the
rollback copy, and pruning (`Sdk::prune`) removes the others, and that one after 7 days.

At boot emu uses the SDK's own `emulator/lib64` when present, else the revision `current`
names (the newest complete one if `current` names none), and points gfxstream's launcher directory at its parent (where it
finds `lib64/vulkan` and `lib64/gles_*`). `emu-gfxstream` preloads the backend's dependencies
leaves-first from that directory (`@rpath` load commands on macOS, `DT_NEEDED` on Linux, whose
backend has no `RUNPATH`), so they resolve without any rpath. On macOS libraries gfxstream
`dlopen`s by bare name resolve through the binary's rpaths (`@executable_path/lib64`, which emu
links to the chosen `lib64`, then the build machine's `emulator/lib64` and
`simee/renderer/current/lib64`); on Linux they're preloaded too, since glibc matches a bare name
against what is already loaded: the shader translator, and ANGLE's `libEGL.so`/`libGLESv2.so`
from `gles_angle`, which the backend opens during init even without a GL backend (it crashes when
it finds no EGL). The Linux backend's symbol table is stripped, so the direct Vulkan readback
macOS uses isn't there; without a GL backend the exported `FrameBuffer::readColorBuffer` reads
the Vulkan image instead (byte-exact, 1.3 ms for 720×1280 on lavapipe; with GL it returned
wrong pixels and took 7 ms), so Linux runs the Vulkan-only renderer too. To check an install
without a VM: `cargo run -p simee-emu-gfxstream --example renderer_caps -- [-vulkan-only] <lib64>
[moltenvk|lavapipe|swiftshader]` prints capsets 3, 8, 9 and checks a 720×1280 readback.

AVD defaults favor cheap, fast boots: 720×1280 screen, 2 GB RAM, 4 vCPU, 4 GB data.
Benchmarks of the stock emulator found that smaller screens boot markedly faster and that RAM
above 2 GB slows cold boots down.

## Software mode (Linux without KVM)

In progress ([#55](https://github.com/kaeawc/simee/issues/55)). Cloud and CI workers often have no
`/dev/kvm` and no GPU, so every guest instruction has to be translated in software and every
frame drawn on the CPU. On an x86_64 Linux host, `emu -avd NAME` boots an AVD made from an
x86_64 image this way. The console port, adb, `display.sock` (screenshots and input) and `emu
kill` work as on a Mac. What follows records what was decided and why. The numbers are in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm).

```bash
emu -provision 36 -tag default -abi x86_64 -create-avd phone
emu -provision-renderer
emu -accel-check    # which QEMU would run the guest and on what (KVM or TCG), or what's missing
EMU_QEMU=/path/to/qemu-system-x86_64 emu -avd phone   # QEMU 11.1 or newer; without it, PATH's
emu -avd phone -accel off   # TCG even where /dev/kvm is usable (-accel on: KVM or fail)
```

A QEMU with simee's patches (the PCID soft TLB and the lazily flushed jump cache, what each does
and how it measured: [research/tcg-jump-cache.md](research/tcg-jump-cache.md)) comes from one
script: it downloads the pinned release (SHA-256 checked), applies `scripts/qemu/patches/*.patch`
and builds `qemu-system-x86_64` for software mode, under `~/.cache/simee/qemu`:

```bash
export EMU_QEMU=$(scripts/qemu-build.sh)     # stock flags plus the patches; --no-patches for the stock release
```

- **KVM when the host has it.** emu probes KVM the way QEMU will use it: `/dev/kvm` opens with
  what QEMU needs (`emu_kvm::open`, whose error says how to fix a missing or denied device), it
  creates a VM (which fails with EBUSY on kernels before 6.12 while VirtualBox or VMware holds
  VT-x), and the QEMU's `-accel help` lists `kvm` (a QEMU built with `--disable-kvm` doesn't).
  Then QEMU runs the guest with `-accel kvm -cpu host` and keeps everything else: the board,
  emu's devices over vhost-user and vfio-user, the shared memfd RAM. Otherwise the guest runs on
  TCG, and `-verbose` and `-accel-check` say why. `-accel` and `-no-accel` mean what they mean to
  stock: `auto` by default, `on` is KVM or fail, `off` is TCG.
- **Retry on TCG.** In `auto`, a QEMU that still fails on KVM is started once more on TCG, with
  a one-line notice, on the devices already served (their accept loops take the new
  connection). It retries only a failure that is KVM's: QEMU's stderr named KVM or the
  accelerator, or QEMU died silently before the guest wrote to its console; and only within
  10 s of starting, as a backstop (`soft::retry_on_tcg`). Any other failure is reported as is.
- **CI on GitHub's KVM.** GitHub's x86_64 hosted runners expose `/dev/kvm` as root:kvm 0660;
  `.github/actions/enable-kvm` opens it to the runner user. The `Software mode` workflow boots
  once on KVM and once with `-accel off`. The KVM leg then runs `scripts/bench/android-boot.sh`
  against the stock emulator, a pinned release checked against its SHA-256 in an SDK of its own,
  on the same runner: one round on a pull request, three on main or a manual run
  ([benchmarks](benchmarks.md#android-software-mode-on-kvm-githubs-x86_64-runner)). GitHub's
  arm64 hosted runners have no `/dev/kvm` (probed in #56), so the arm64 KVM backend can't run
  natively there.

- **Host:** x86_64 Linux with QEMU 11.1 or newer and the SDK's Linux renderer
  (`emu -provision-renderer`); no GPU. The smallest host it has run on is 4 cores and 3.8 GiB (a
  3.3 GiB cgroup limit), with a 1.5 GB guest (emu and QEMU at 2.3 GB PSS); the research host had 8 GiB.
  QEMU's peak RSS is about 3 GB for a 2 GB guest, and emu's about 0.25 GB (measured under TCG).
- **What runs where:** `emu_vmm::soft` builds QEMU's command line for stock's x86 board, serves
  every device but the disks, and supervises QEMU. QEMU resets the machine itself when the guest
  reboots. `apps/emu/src/software.rs` is the boot. AVDs from arm64 images are refused with the
  reason, since software mode has only the x86 board.

- **CPU: QEMU's TCG, 11.1 or newer, one translator thread per vCPU.** It is the fastest
  translator available and is multi-threaded; a translator library (Unicorn) runs one thread
  for all vCPUs, which took twice as long to reach zygote. QEMU 6.2 (Ubuntu 22.04's)
  panics the guest under multi-threaded TCG within seconds (`int3` in the kernel's
  live-patching window); 11.1 has QEMU's fix, but one full boot in about a dozen still hit
  it.
- **AutoMobile drives it.** `scripts/automobile-harness-android.sh emulator-5554` on an `emu -avd`
  device (2026-11-26, AutoMobile 0.0.96 from source): 41 of 44 tools pass, at a median of 7.9 s
  per tool. Every interaction and device-state tool passes (observe, taps, swipes, pinch,
  rotation, apps, sensors, SMS, calls, biometrics, network conditions, the system tray, video
  recording). The 3 that fail fail on a Mac too: `captureAudio` and `injectAudioInput` (AutoMobile
  reaches audio over the stock emulator's gRPC endpoint, which emu doesn't serve) and
  `deviceSnapshot` (emu has no snapshots). The harness records a swipe between `videoRecording`
  start and stop. Stopped right after starting, under TCG the guest's software encoder hadn't
  produced its first frame, so the muxer never started (`MediaMuxer: stop() is called in invalid
  state 1`) and the file stayed empty, in 2 of 2 full runs.
- **Idle cost.** Settled, a software-mode device takes about 0.7 of a host core. A quiet
  Perfetto trace of a clean guest (2026-11-27) puts about a third of that on vsync: the ranchu
  composer marks its present fences unreliable, so SurfaceFlinger keeps hardware vsync on and
  handles 60 composer callbacks a second while nothing draws (SurfaceFlinger and the composer: 2.4
  s of 8.2 s busy). Next come system_server (1.9 s) and the sensors HAL (0.9 s): system_server's
  rotation listener keeps the accelerometer at 15 Hz. An AutoMobile session adds its own sensor
  listeners and log readers on top.
  `hw.lcd.vsync=30` in the AVD's `config.ini` (emu honors it as stock does) settles 0.12 cores
  lower, with no frames lost at software mode's rate
  ([benchmarks](benchmarks.md#software-mode-through-emu--avd)).
  Under the hypervisor, vsync is not worth adapting: an idle API 36 device takes about 0.05 of a
  host core, SurfaceFlinger and the composer about 0.01 of it, and the image's composer offers one
  display mode, so SurfaceFlinger's idle timer has nothing to drop to. emu also can't set those
  properties at boot (qemu-props' `vendor.` prefix and SELinux). Measured 2026-11-29 on a loaded
  host, not publishable: [research/idle-vsync.md](research/idle-vsync.md).
- **The software-lite profile** (`emu -create-avd NAME -sysdir system-images/android-36/default/x86_64
  -profile software-lite`, also with `-provision … -create-avd`): a 540x960 screen at 240 dpi and
  `hw.lcd.vsync=30` together, for hosts where the guest and SwiftShader share a few cores. Measured
  against the default 720x1280 at 60 Hz on one 4-vCPU host (2026-11-28, median of 3 warm boots
  each, [benchmarks](benchmarks.md#software-mode-a-smaller-screen-and-30-hz)):

  | | default | software-lite |
  | --- | --- | --- |
  | Idle host CPU | 0.59 cores | 0.53 (30 Hz alone: 0.49) |
  | Host CPU while swiping | 2.43 cores | 2.01 (the screen alone: 2.15) |
  | Launcher frames in 20 swipes, warm / cold | 185 / 121 | 185 / 118 (the same) |
  | p90 frame time | 300 ms | 200 ms |
  | Warm boot to `sys.boot_completed` | 169.8 s | 181.9 s (spreads overlap) |
  | Memory (PSS) | 2868 MB | 2828 MB (no real change) |

  The two halves do not add: 30 Hz is what lowers the idle cost and the smaller screen is what
  lowers the swiping cost and frame times, and the profile gets about a tenth less idle CPU and
  about 17% less swiping CPU, with no more frames and no faster boot or less memory. It is
  a created AVD stays 720x1280 at 60 Hz because apps see the smaller, slower display. **A
  headless software-mode boot defaults to it** (#1655): with `-no-window`, `CI` set in the
  environment, or no `DISPLAY`/`WAYLAND_DISPLAY`, `emu -avd NAME` boots the guest at 540x960 and
  30 Hz for that boot only and prints which display it chose (`emu: display profile
  software-lite (...): headless software mode by default (-no-window); -profile full keeps the
  AVD's own display`). `-profile full` keeps the AVD's own display, `-profile software-lite`
  forces the profile on a phone's boot with a window (a TV, watch or other form factor keeps its
  screen and the banner says why), and an AVD that sets its own `hw.lcd.vsync` keeps
  its refresh rate, and one whose screen isn't the created 720x1280@320, or was given by `-create-avd -lcd` (recorded as `simee.lcd.chosen=yes`, even at 720x1280@320), keeps its screen. Only
  phone images are shrunk. Only software mode reads `-profile` at boot: a boot on the hypervisor
  (Apple silicon, arm64 Linux) gives the guest the AVD's own display, accepts `-profile full` and
  refuses `-profile software-lite` with what to do instead (#1681). The AVD's files are not touched, so an existing AVD boots at the
  smaller size over user data settled at its own (the guest re-lays out its density; boot a fresh
  AVD from `-create-avd -profile software-lite` for a settled golden). It applies to phone images only (the other form factors have screens of their own and are refused),
  RAM and vCPUs stay as `-memory` and `-cores` say, and an explicit `-lcd` wins over its screen. An image's
  golden user data is keyed by screen size, so the first software-lite AVD of an image boots once
  to settle its own golden. `scripts/bench/software-profile.sh --arms "default lcd540 vsync30 lite shipped"` reproduces the table (the software-lite column is its `shipped` arm).
- **KFENCE sampling off** (`kfence.sample_interval=0` on the x86 board's command line). These
  kernels build KFENCE with static keys, so every 500 ms its sampler flips a branch inside every
  slab allocation, live-patching kernel text through an `int3`. Under multi-threaded TCG another
  vCPU can run the breakpoint after the patch finished: that was the `int3` panic in
  `__kmem_cache_alloc_node`, three CPUs at once. Turning it off cost nothing measurable
  ([benchmarks](benchmarks.md#software-mode-through-emu--avd)).
- **Guest: the x86_64 images on x86_64 hosts**, with stock's x86 board (virtio-pci: `system.img`
  at `00:03.0`, so `androidboot.boot_devices=pci0000:00/0000:00:03.0`, and the fstab's metadata at
  `00:06.0`). They run guest code 1.8 to 2.0 times as fast as arm64 images, which take 13% longer to
  reach zygote. arm64 images under QEMU's `virt` board work too: its memory map and virtio-mmio
  slot order are stock's arm64 board's. There the debug console is `hvc0`, and `goldfish-logcat`
  expects `hvc1`.
- **Guest CPU model `max,-erms,-fsrm,-fzrm,-fsrs,-fsrc`** (x86_64): without the fast-string
  features the guest kernel copies memory with plain moves, which TCG translates, instead of
  `rep movsb`, which it runs as a byte loop. Keep QEMU's 1 GiB translation cache.
- **Devices: emu, out of process.** Upstream QEMU can't run these images to `sys.boot_completed`
  on its own: without a gfxstream GPU, SurfaceFlinger aborts (`no suitable EGLConfig found`) and
  zygote restarts every 5 s, and the sensors HAL has no `qemud:sensors`. emu keeps the devices,
  console, adb bridge, display socket and frame ring, and serves them to QEMU over vhost-user
  (the virtio devices; QEMU 11's `SHMEM_MAP` lets a backend map GPU blobs into the guest) and
  vfio-user (goldfish address space, a plain PCI device). The vhost-user backend is
  `crates/emu-vmm/src/vhost_user.rs`: QEMU's guest RAM is a shared memfd
  (`-object memory-backend-memfd,share=on`) that emu maps once (`GuestRam::map_shared`), rings are
  translated through the memory table, kicks and calls are eventfds, and a raise calls only the
  queues whose used ring moved. vsock runs on it: the guest's adbd and qemud pipes reach emu's
  adb bridge and pipe services (`examples/vhost_user_vsock.rs`), with bulk transfers faster than
  QEMU's own user network and round trips level with it
  ([benchmarks](benchmarks.md#android-software-mode-linux-without-kvm)). The console, net and GPU
  go through QEMU's generic `vhost-user-test-device-pci` (virtio id, queue count, config size),
  so QEMU needs no code per device (`examples/soft_devices.rs` serves the set and prints the QEMU
  arguments).
- **GPU: emu's virtio-gpu over vhost-user.** The renderer runs Vulkan-only with exportable blobs
  (`USE_EXTERNAL_BLOB`); a host-visible blob the guest maps is exported once as an fd (gfxstream
  hands its own descriptor over, so emu keeps it for later maps) and QEMU maps it into the GPU's
  shared-memory BAR on `SHMEM_MAP` (the device's `ShmWindow`; on Apple silicon the same device
  maps host pages into the VM). With external blobs the renderer refuses
  `stream_renderer_resource_map`, so a mapping's size is the blob's from `RESOURCE_CREATE_BLOB`.
  Mapped blobs then show up in every vhost-user device's memory table as further fds: guest RAM is
  the fd that maps guest-physical 0. SurfaceFlinger's RenderEngine initializes Vulkan on it (132 ms
  in the guest) and frames reach emu.
- **Goldfish address space over vfio-user** (`crates/emu-vmm/src/vfio_user.rs`): the ranchu
  mapper aborts without it ("GoldfishAddressSpaceHostMemoryAllocator failed to open"). emu serves
  its config space and registers by message, and its 16 GiB area as a sparse memfd QEMU maps into
  the guest; the device model is emu's own, built once the guest has placed BAR1.
- **Goldfish pipe over vfio-user, described by an ACPI table.** `libqemupipe.ranchu.so` opens
  `opengles`, `GLProcessPipe` and `refcount` on `/dev/goldfish_pipe_dprctd` and falls back to
  vsock only when that open fails with `EAGAIN` (read from its disassembly; its other pipes go to
  vsock port 5000 first). Without the device the allocator can't open `refcount`, the composer
  gets no swapchain and SurfaceFlinger aborts ("Can't create AidlComposerClient"). On x86 the
  pipe driver binds only by ACPI (`GFSH0003`) or DT, and QEMU has no such device, so emu carries
  the pipe's registers in BAR0 of a vfio-user PCI function (607d:f154, INTA) at slot 0x1e, and an
  SSDT it generates (`crates/emu-vmm/src/acpi.rs`, QEMU's `-acpitable`) declares `GFSH0003` with a
  `_CRS` that reads that BAR through config I/O (0xCF8/0xCFC) and its IRQ from PIIX3's PIRQ
  route (`pc` routes slot S's INTA to PIRQ `(S - 1) & 3`). The function then hides from the OS
  (vendor `0xffff` once the firmware has placed BAR0 and turned decoding on): otherwise Linux
  finds the BAR overlapping the ACPI device's range, fails to claim it and moves it, away from
  where the pipe driver looks. INTx follows vfio's automasked model: raise, trigger and mask;
  QEMU unmasks when the guest next touches the device, and a line still up triggers again.
  Both goldfish functions need `x-no-posted-writes=true` (`vfio_user::qemu_device`): QEMU posts
  BAR writes by default, so the vCPU runs on before emu has seen a write. The pipe's guest reads a
  command's status from memory right after writing `CMD`, and frees the command page on close;
  posted, emu answered into a page that was by then something else, and guests panicked in
  `zap_huge_pmd` on a PMD of `0xffffffff` (a status of -1).
- **vhost-user memory slots.** With GPU blobs and the goldfish address space mapped, the guest's
  memory outgrows `SET_MEM_TABLE`'s 8 regions (QEMU: "Failed preparing vhost-user memory table
  msg", and every device's memory update fails), so the backend takes regions one at a time
  (`CONFIGURE_MEM_SLOTS`: `ADD_MEM_REG`/`REM_MEM_REG`, 256 slots).
- **Boots to `sys.boot_completed`.** With all of the above, the API 36 image boots under QEMU
  TCG on emu's devices with no KVM and no GPU
  ([benchmarks](benchmarks.md#boot-to-sysboot_completed-with-emus-devices)): 168 s warm, 0 of 5
  boots failed. The SDK emulator's own software mode (`-accel off`, refused without
  `ANDROID_I_WANT_MY_TCG=yes`) runs all vCPUs on one translator thread and took 2302 s (median
  of 3, one of which didn't finish in 40 minutes) on the same host. Open: the launcher's workspace composes black (the navigation bar and
  FallbackHome draw); the launcher once failed to make a bitmap at unlock (`DotRenderer`, null
  `Bitmap`); and under emulation apps can overrun Android's startup timeouts and show "isn't
  responding" dialogs.
- **Rendering: gfxstream on SwiftShader**, both from the SDK's Linux `emulator` package
  (`lib64` carries `libgfxstream_backend.so`, its lavapipe and SwiftShader; 238 MB without the Qt
  UI). gfxstream picks the driver itself (`ANDROID_EMU_VK_ICD`; it refuses the host's own
  lavapipe). The SDK's lavapipe (Mesa 26.2-devel, LLVM 21) crashes in a render thread minutes
  into a boot (a SIGSEGV inside `libvulkan_lvp.so` under `RenderThread::main`, every lavapipe
  boot); SwiftShader ran without one and booted faster.

When the host has KVM, software mode runs the guest on it (above); TCG is the fallback.

## Container backend (Linux with binder and no KVM)

In progress ([#210](https://github.com/kaeawc/simee/issues/210)): Android's userspace in a
container on the host's kernel, as Redroid does, for hosts that have binder and no usable KVM. The
research, environment matrix and the cited Redroid numbers are in
[research/container-backend.md](research/container-backend.md). What `crates/emu-container` has
so far, and what it doesn't:

- **Selection.** Owner decision 2026-11-27: with no `-backend`, KVM first; the container only on
  a host without usable KVM that has what it needs; then TCG software mode. `-backend
  kvm|container|tcg` forces one, and a forced backend that can't run is an error naming why, never a
  fallback. The container is considered only for a guest of the host's own architecture.
- **Host probe.** Required: Linux, binder (binderfs in `/proc/filesystems` that, test-mounted in a
  throwaway user namespace, holds `binder`, `hwbinder` and `vndbinder`: a plain `modprobe
  binder_linux` gives an empty one), memfd, the unified cgroup hierarchy, user namespaces (also for
  root: the container's process runs unprivileged), and, for an unprivileged user, `newuidmap` and
  `newgidmap` with a 65,536-id range in `/etc/subuid` and `/etc/subgid`; overlayfs on Linux 5.11
  or newer (`userxattr`); and a way to give the container a network namespace of its own: `ip`,
  plus `pasta` or `slirp4netns` with `/dev/net/tun`, or root for a veth pair. Reported but not blocking: cgroup memory/cpu/pids controllers, DMA-BUF
  heaps. Each missing piece prints its fix.
- **Image.** One pinned image: `redroid/redroid:15.0.0_64only-250627`, by per-architecture
  manifest digest and layer digest (`image.rs`). It is downloaded only when asked (`skopeo copy` of
  the manifest by digest) and every blob is hashed against the pin before it is unpacked.
- **Launcher.** `unshare` into new user, mount, pid, uts, ipc, cgroup and network namespaces.
  Container root is never host root and never the launching user: an unprivileged user's container
  ids are their `/etc/subuid` range (`newuidmap`), so container root is its first subordinate id
  and the user's own uid is not in the map; run as host root, the container's process drops to a
  range of its own (root's `/etc/subuid` range, else 2,000,000,000 + 65,536) before it creates the
  namespace. Either way the state directory is handed to that range. The unprivileged process has
  an uid the map doesn't contain, so `unshare --keep-caps` keeps its capabilities across `exec`
  and the helper's `become-root` waits for the maps, clears the supplementary groups and becomes
  uid and gid 0, in a first `unshare` that makes every namespace but the pid one; a second
  `unshare --pid --fork` then runs the script. A subordinate range must have 65,536 ids and must
  not contain the user's own uid or gid (all of the user's `/etc/subuid` and `/etc/subgid` lines
  are read, and the first range that qualifies is used); when none does, the fix names a range
  after the highest one in the file. `chown` and `rm` on the container's files run in a short
  admin namespace where the user is root and container id `n` is id `n + 1` (no guest code runs
  there; the user's uid appears in that map only). The script mounts an overlay of the
  unpacked image over a per-device writable layer, a `/dev` tmpfs with the nodes Redroid's init
  expects, binderfs (checked for the three devices, linked at `/dev/*`), `/proc` with runc's masked
  and read-only paths (`kcore`, `/proc/sys`, `sysrq-trigger`...), and the host's `/sys` with every
  mount in it read-only. A helper then `pivot_root`s into the overlay and detaches the old root
  (no `chroot`: root inside one can walk out), and execs `/init` with Redroid's arguments
  (`androidboot.redroid_width|height|dpi|gpu_mode`, `androidboot.use_memfd=true`). The helper is
  `emu` itself under a hidden subcommand (`helper::main`) or the crate's `simee-container-helper`
  binary, and it also sets `PR_SET_PDEATHSIG` so a crashed `emu` takes the container down with it
  (start containers from a thread that outlives them: the kernel ties the signal to the thread).
  The kernel clears that signal on a credential change and on any `exec` that gains capabilities,
  so it is set again in `become-root` (checking the launcher is still the parent) and in `pivot`
  just before `/init` (checking that the launcher's control pipe, which stays open, isn't hung up);
  the launcher-death test runs the whole chain. Dropping a `Container` kills it. Removing a rootfs the container made runs `rm` in the admin
  namespace.
- **Network and adb (`net.rs`).** The pinned image's adbd listens on port 5555 on every address and
  the image ships with adb authentication off (`ro.adb.secure=0`, in
  `/system_ext/etc/build.prop`: "GSI always disables adb authentication"; `ro.secure=1`,
  `ro.debuggable=1`; read from the pinned layer, 2026-11-28), and Redroid's own docs say never to
  expose the port on a public network. So the container's namespace is its own and the host
  reaches adb through `127.0.0.1:<port>` only, with nothing in the host's namespace listening on a
  non-loopback address. Uplink, in order: `pasta` (attached to the container's namespaces by pid,
  `eth0` named as Redroid's init expects, one `-t 127.0.0.1/<port>:5555` rule and every other
  direction off: `-T none -U none -u none --no-map-gw`, because pasta's defaults forward every port the
  guest binds on every host address and splice the guest's loopback to the host's), then
  `slirp4netns` (`--disable-host-loopback`; the forward is added through its API socket), then,
  for root, a veth pair (a /30 per container from the first of 10.233.0.0/16, 10.234.0.0/16,
  10.235.0.0/16, 172.29.0.0/16 and 192.168.233.0/24 that the host has no route into, read from
  `/proc/net/route` and from every policy-routing table (`ip -4 route show table all`, and the
  ranges `ip -4 rule` selects on), so Tailscale's table 52 counts: not Tailscale's 100.64.0.0/10,
  behind which a tailnet peer could be hidden. Each /30 is held in a file under `/run/simee/veth`
  while its plan or container lives, claimed under a host-wide `flock`, so containers planned at
  once never share a subnet; a claim whose process is gone is taken over. A host whose `ip rule` consults a table with a default route before main (a Tailscale exit node's table 52, a full-tunnel VPN) is refused the pair, with the fix, because the pair's traffic would leave through that table. Refused with the list
  when every candidate is routed or held; a proxy thread on the loopback port). Root prefers pasta to the veth pair because it gives the guest an uplink without changing
  the host's routing or firewall. The veth pair has no uplink (the guest reaches the host's end of
  the pair and nothing further; services the host binds on all addresses are reachable from it
  there). Authentication: `AdbAuth::Keys` sets `ro.adb.secure=1` as an init argument and writes the
  host's `adbkey.pub` lines to `/data/misc/adb/adb_keys` before the container starts;
  `AdbAuth::Disabled` keeps the image's setting, which leaves the loopback port open to every
  local user. The caller chooses; there is no default.
- **Verified:** the plan, the script, the probe and the selection against fake hosts; and on a Linux
  VM without binder, as root and as an unprivileged user, a real user namespace with the id maps,
  the overlay, `/dev`, devpts, `/proc` and its masks, `/sys` read-only throughout, and the pivot:
  the container's mount table has the overlay as its only root, no host device, no path to the
  host's files, and uid 0 maps to a non-zero host id; setup stops at binderfs with its message
  there. Also that a helper's child dies when its parent is killed, and that a tree owned by
  subordinate ids is removed from inside the namespace. Unprivileged, container root maps to the
  first subordinate id (`0 165536 65536`, not the user's uid), the process is uid 0, gid 0 with no
  groups, and the unpack and removal go through the admin namespace. As root, with the veth pair
  (this VM has no `/dev/net/tun`): the guest's namespace differs from the host's, it has only `lo`
  and `eth0`, the host listens on the adb port on `127.0.0.1` and nowhere else, a connection from
  the host reaches a listener in the guest over the pair, and the listener is gone when the
  container stops. Killing the launcher takes the whole container tree with it, as root and as an
  unprivileged user (it failed before `pivot` set the signal again: `/init` outlived `unshare`).
- **Not verified:** a boot. No binder host has run this launcher, so whether Redroid's `/init`
  starts unprivileged in this namespace set (as a subordinate id, with `eth0` configured by the
  uplink), and how long it takes, are open; so is whether `ro.adb.secure=1` as an init argument
  overrides the image's `ro.adb.secure=0` and whether adbd reads the seeded key under the image's
  SELinux labels. pasta and slirp4netns were not run end to end (no `/dev/net/tun` on the VM):
  their command lines are asserted as data and pasta's accepted the flags and printed the one
  loopback rule. It is not wired into `emu` yet, so nothing boots through it; there is no display,
  input or console for it, no cgroup limits, and no `docs/benchmarks.md` row (nothing measured). `SIMEE_E2E_CONTAINER=1 cargo
  nextest run -p simee-emu-container` runs the namespace tests against the host's kernel;
  `cargo run -p simee-emu-container --example probe` prints what a host offers.

## Bluetooth and netsimd

By default each emu device's `bluetooth` port is a built-in controller with no peers
([research/bluetooth.md](research/bluetooth.md)). With a netsim group the port is bridged to a
netsimd instead, and devices in one group discover, page and bond with each other through
rootcanal, as stock emulators on one host do (#435, #1454).

- **Opt in**: `emu -bt-netsim GROUP`, or `SIMEE_BT_NETSIM=GROUP`, or a `bt-netsim` link (the link's
  id is the group; emu reads `<avd>/simee/links.json` at boot). Glasses and their phone get one from
  `simee link <glasses> <phone>` (#1455). No group: the built-in controller, no netsimd.
- **One netsimd per group** and host user: instance `1000 + hash(group) % 9000`, its ini file
  `$TMPDIR/netsim_<N>.ini`. emu joins a running one or starts the SDK's `emulator/netsimd`
  (`SIMEE_NETSIMD` names another) in its own process group, with its log `<N>.log` in the user's
  own `~/.simee/run/netsim` (`$XDG_RUNTIME_DIR/simee/netsim` when set; `0700`, appended, never
  opened through a link). A stale ini file (its netsimd's PID gone) is ignored. Each member records
  the netsimd it joined (PID, instance, port, its address) in `<avd>/simee/netsim.json`. netsimd stops itself 15 s after its last device left
  (`--idle-shutdown-timeout`): an emu's connection closes when its process exits, however it exits,
  so nothing has to signal it. A different group is a different netsimd, so unlinked devices never
  see each other, and stock's shared netsimd (`netsim.ini`) is never joined.
- **Transport**: netsimd's TCP packet stream (`--tcp-port`), not stock's gRPC. Every frame is a
  big-endian `u32` length and its bytes; the first is a JSON `InitInfo` (the device, its Bluetooth
  chip and its address), each one after it an H4 packet (`sim_core::netsim`, `emu_vmm::bt::netsim`).
  The address is `BB:BB:BB` and three bytes hashed from the AVD's directory, stable across boots so
  bonds survive; netsimd takes it least significant byte first. `avd_path` is sent empty: netsimd
  writes the address into the file it names (stock's `<avd>/netsim.ini`), and simee never writes
  stock files in an AVD directory.
- **Failure**: a group whose netsimd can't be started or reached prints why and boots with the
  built-in controller. A link that drops (netsimd restarted) reconnects every 500 ms and sends the
  device again; the guest's stack restarts its controller as it does on stock.

### What stock does (evidence, 2026-12-01)

SDK emulator 37.2.13 with netsimd 1.0.23 on this Mac: the stock `qemu-system-aarch64` links netsim's
`packet_streamer_client` and calls gRPC `/netsim.packet.PacketStreamer/StreamPackets`, finding
netsimd through `$TMPDIR/netsim.ini` (`grpc.port`, `pid`, `hci.port`, `tcp.port`). The protos,
decoded from the descriptors embedded in that binary: `PacketRequest {initial_info: ChipInfo, hci_packet:
HCIPacket, packet}`, `ChipInfo {name, chip: Chip {kind, id, manufacturer, product_name, ..., address},
device_info}`. netsimd gives gRPC devices addresses from `BB:BB:BB:00:00:01` up. It also serves the
same devices over the TCP packet stream above (found by probing: a JSON line is "frame size too big",
a length-prefixed JSON missing a field names it), which is what emu uses: no gRPC client in emu.
netsimd's raw HCI port (`--hci-port`) also links devices, but it names them `00:00:00:00:00:0N` in
connect order (the first gets the empty address, and bonds break when the order changes), so emu
doesn't use it.

### Device check (#435, #1455)

2026-12-01, release emu, this Mac (M-series, heavily loaded by other lanes): `d435-phone`
(android-37.0 `google_apis`, tag `ai_glasses_compatible`, no Play Store) and `d435-glasses`
(android-36 `ai-glasses`), both `-bt-netsim d435-test`:

- Both stacks came up on rootcanal (`dumpsys bluetooth_manager`: ON); the glasses advertised (LE
  extended advertising) and showed "Pair phone to this pair of glasses".
- The phone's Settings → Pair new device listed **Glasses Emulator**.
- The phone's Glasses app (`com.google.android.glasses.companion`, on the image; no Google account,
  no Play) → Set up glasses → permissions → Begin pairing → Glasses Emulator → two association
  requests allowed: both devices list the bond (`Bonded devices: 1`, BR/EDR, 16-byte key) and the
  phone has both companion associations (`COMPANION_DEVICE_GLASSES` for the Glasses app,
  `COMPANION_DEVICE_NEARBY_DEVICE_STREAMING` for Glasses Core).
- Through the link API instead of the flag: `simee link d435-glasses d435-phone` (both shut down)
  made a `bt-netsim` link `lnk-27f6c726`; both then booted with no flag and joined its netsimd from
  `links.json`; `simee link-status` said `active` with `paired: false` and the Glasses app steps in
  `needs`; after the Glasses app flow (glasses wiped first, to forget a bond made under the old byte
  order) both list the bond, the phone's association names the glasses' address, and `link-status`
  says `paired: true`, `needs: null`. netsimd stayed up through the glasses' reboot.
- netsimd stopped itself 15 s after both emus exited.
- Once Glasses Core started streaming, the phone's surfaceflinger aborted in RenderEngine
  ("Failed to create a valid texture ... [24,24] ... format:5") and system_server restarted,
  about every 15 s (the bond and the associations survived). Worked around (#1476): RenderEngine
  now stays on Skia GL, and one run streamed 2.5 minutes without an abort; the root cause isn't
  confirmed. See "Glasses Core's BGRA buffers abort SurfaceFlinger on Vulkan" under Performance
  notes.
- The glasses' display stayed black because their video decoder (`media.swcodec`) aborted on
  every frame: the ranchu mapper reads a decoded YUV buffer back only through the host's YUV
  cache ("Assertion failed: !rcEnc->hasYUVCache()"), and emu's renderer didn't offer it. Stock
  37.2.13 turns gfxstream's `YuvCache` on for images that list `YUVCache` (its `-verbose`:
  "gfxstreamFeature:YuvCache = 1" on `ai-glasses` 36), and emu now does the same
  (`sim_core::image_features::FROM_IMAGE`); `EMU_RENDERER_FEATURES=YuvCache:disabled` brings the
  abort back. Every system image installed here (API 29 to 37, canary, TV, Wear, Automotive, XR,
  glasses) lists `YUVCache = on`, so this turns the YUV cache on for all of them except google-xr (below), on the GLES pipe
  (API 29-30), legacy ASG (31-33) and virtio-gpu alike, matching stock; the boot smoke below
  covers it. google-xr images (tag `google-xr`) keep the cache off, the one departure from stock
  here: see the table's last row (`EMU_RENDERER_FEATURES=YuvCache:enabled` forces it on). With the decoder alive, the glasses' projection client still drew nothing on ANGLE
  (`bindTextureImage: clearing GL error: 0x506`, then `EGL_BAD_SURFACE` on every swap), so the
  glasses now default to the GLES encoder, as stock runs them. 2026-12-01, the canary phone
  (`android-canary-20261104` `google_apis_ps16k`) and `ai-glasses` 36 on one link: the glasses
  show the phone's projected clock each time they wake, `media.swcodec` kept one PID through
  2 minutes of streaming, with no tombstones (#1519).
- Pairing notes: the phone's Location must be on; the glasses stop advertising 5 minutes after
  boot (reboot them to pair again); `adb shell input keyevent 266` wakes them, and they sleep
  again about 15 s later.

Boot smoke with the YUV cache on (#1519), 2026-12-01, release emu, one fresh AVD per image
(`-no-golden`), each checked for `sys.boot_completed`, a non-blank launcher screenshot through
`simee screenshot`, `adb logcat -d -b all` aborts and tombstones after opening the camera intent
(no image exposes a camera to emu: `com.android.camera2` throws on an empty camera list, the same
with the cache off), a 4 s `screenrecord` (the software AVC encoder; the file decodes on the host)
and playing that file back through the image's own player:

| Image | Boots | Launcher drew | Aborts with the cache on |
|---|---|---|---|
| android-30 google_apis (GLES pipe) | yes | yes | none; with `YuvCache:disabled` `media.swcodec` SIGSEGVs on playback (2 tombstones). Played frames show solid green (0,136,0) |
| android-33 google_apis (legacy ASG) | yes | yes | none (Photos didn't start decoding) |
| android-35 google_apis | yes | yes | none (Photos didn't start decoding) |
| android-36 google_apis | yes | yes | none (Photos didn't start decoding) |
| android-36 google-tv | yes | yes | none |
| android-37.0 android-wear-signed | yes | yes (watch face) | none |
| android-35-ext15 automotive-playstore | yes | yes | none |
| android-34 google-xr | yes | yes | with the cache on, playback: SurfaceFlinger's RenderEngine aborts ("Failed to create a valid texture ... format:842094169", YV12) and SystemUI restarts; with it off the decoder SIGSEGVs instead (`media.swcodec`), less disruptive. Stock 37.2.13 on the same image (`YuvCache = 1`) shows neither. emu keeps the cache off here |

The cache is on for every image but google-xr, as on stock: without it the software decoder
crashes on each image whose playback was exercised. google-xr images keep it off (the one
departure from stock here), because with it on the abort above takes SystemUI down, which is
worse than the decoder crash it avoids. The abort is RenderEngine (Skia GL on the guest's ANGLE
over its Vulkan) failing to import the decoder's YV12 buffers, the same family as the glasses'
BGRA abort above; the cache goes on for google-xr (`sim_core::image_features::NO_YUV_CACHE_TAG`)
once that import works (the decode check below shows it).

### Video decode check (#1542)

`scripts/android-decode-check.sh <serial> [out-dir]` checks decoded video on a booted device with
no app installed and no network: it makes a 320x240 H.264 clip of SMPTE color bars with ffmpeg,
plays it with the image's own decoder (MediaCodec, from `scripts/android-decode-check/DecodeCheck.java`
compiled with javac and d8 and run by `app_process`) into a SurfaceControl layer of its own above
everything at the display's top-left corner, and while it plays captures the screen from the host
(`simee screenshot`, or the stock console's `screenrecord screenshot`) and from the guest
(`screencap`). It reads the seven bars back from each (`picture`, `green`, `black` or `wrong`)
and lists the `Fatal signal` / `Abort message` lines logcat recorded meanwhile. Photos, the only
video viewer on the google_apis images, needs onboarding and never started decoding in the boot
smoke above; this path doesn't depend on any app.

Results, 2026-12-02, Apple M3 Max (Mac15,9), macOS 26.6.2, release emu, renderer 37.3.10, one fresh AVD per image
(`lane1542-*`). Reproduce each row with `scripts/android-decode-check.sh <serial> [out-dir]`; the rows that name
`EMU_RENDERER_FEATURES` booted the AVD with that variable set, for example
`EMU_RENDERER_FEATURES=HostComposition:disabled cargo run --release -p simee-emu -- -avd <name>`, then ran the script:

| Image | Renderer config | Host frame | Guest `screencap` | Aborts |
|---|---|---|---|---|
| android-30 google_apis, emu (YUV cache on, the default) | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-30 google_apis, stock 37.2.13 | GL composition (`useVulkanComposition: false`) | picture | picture | none |
| android-30 google_apis, emu, `EMU_RENDERER_FEATURES=HostComposition:disabled` | GL + Vulkan composition | black (no host frame) | picture | none |
| android-33 google_apis, emu | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-34 google-xr, emu, `EMU_RENDERER_FEATURES=YuvCache:enabled` | Vulkan only | none (SurfaceFlinger died) | black | SurfaceFlinger's RenderEngine: "Failed to create a valid texture ... [384,240] ... format:842094169" |
| android-34 google-xr, emu, `YuvCache:enabled,VulkanUseDedicatedAhbMemoryType:enabled` (stock's value) | Vulkan only | black | black | the same abort |
| android-35 google_apis, emu (ANGLE guest) | Vulkan only | white (SurfaceFlinger restarting) | white | the same abort, twice (SurfaceFlinger restarts and aborts again) |
| android-36 google_apis, emu (ANGLE guest, `skiavk` HWUI) | Vulkan only | picture | picture | none |

Rerun 2026-12-05, same machine and renderer, release emu with GL composition for guests on the GLES encoder (lane
`lane1542c-*` AVDs; `EMU_VULKAN_COMPOSITION=1` brings back the old setup):

| Image | Renderer config | Host frame | Guest `screencap` | Aborts |
|---|---|---|---|---|
| android-30 google_apis, emu, `EMU_VULKAN_COMPOSITION=1` | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-30 google_apis, emu (default) | GL + GL composition | picture | picture | none from graphics (the audio HAL's `Assertion failed: !mSource` restarts, seen after `input swipe`, are unrelated) |
| android-33 google_apis, emu (default) | GL + GL composition | picture | picture | none |
| android-35 google_apis, emu (ANGLE guest) | Vulkan only | white | white | unchanged: "Failed to create a valid texture ... format:842094169", after skia's "Could not create EGL image, err = (0x300c)" |
| android-36 google_apis, emu (ANGLE guest) | Vulkan only | picture | picture | none |

What this shows:

- **Green host frames are host composition, not the decoder.** The guest's own composition of the
  same layer (`screencap`, RenderEngine drawing the YV12 buffer through the guest's GLES) shows the
  bars, so the decoded frames and the YUV upload reach the renderer's GL texture. The host frame is
  the renderer's Vulkan compositor (`useVulkanComposition: true`, from the `VULKAN_NATIVE_SWAPCHAIN`
  flag emu passes), which reads each color buffer's Vulkan image; for a YUV color buffer that image
  holds zeros, which convert to (0,136,0). Stock runs API 30 with GL composition
  (`VulkanNativeSwapchain = 0`, `useVulkanComposition: false`) and its host frame shows the bars.
  It affects every image whose renderer keeps GL under Vulkan composition (API 30 and 33 measured; 29, 31 and 32
  share the setup but weren't run), not only API 30. Turning host composition off leaves no host frame at all.
  Why the Vulkan image is empty: a YUV color buffer's GL side is an RGBA texture plus the YUV
  converter's plane textures, and the Vulkan side is a real multi-planar image, never shared
  with GL. Before composing, `ColorBuffer::invalidateForVk` reads the planes back with
  `glGetTexImage` (`YUVConverter::readPixels`); on ANGLE gfxstream binds that to
  `glGetTexImageANGLE`, and the renderer's ANGLE doesn't offer `GL_ANGLE_get_image` (a host
  program on its `libGLESv2.dylib`, Metal and GL backends: the extension isn't listed, even
  requested, and the read is GL_INVALID_OPERATION, leaving the zeros the buffer was sized with).
  The Vulkan image is then filled with zeros, without an error.
  **Fixed (#1542): emu composes with GL whenever the renderer has GL, as stock does.** GL
  composition used to hang the first `rcCompose`: on macOS gfxstream's GL post worker runs every
  post, compose and screenshot through the host window's `run_on_ui_thread` (stock: its Qt UI
  thread), and the renderer's default (37.2.13, 37.3.10) is an empty function, so the task was dropped
  and `compose` waited forever. emu now installs a `run_on_ui_thread` that runs the task on the
  post worker's own thread (newer gfxstream's default), and reads the composed frame through
  GL alone (`FrameBuffer::readColorBuffer`, without first flushing the stale Vulkan image into
  it). Host frames match the guest's on API 30 and 33. The hook is installed only for renderer
  revisions whose window-ops table is known to match (37.2.13 and 37.3.10, read from
  `Pkg.Revision` beside the renderer's `lib64`); with any other renderer emu says why and
  composes with Vulkan. The API 29 and 30 boot and idle rows await a quiet-host re-run under
  GL composition ([benchmarks](benchmarks.md#not-yet-measured)).
- **google-xr 34's abort is in the guest's import of a YV12 buffer.** Its RenderEngine is
  `skiaglthreaded` on ANGLE over the guest's Vulkan (not Skia on Vulkan), and it aborts the first
  time the decoder's buffer reaches it, with the cache on; offering stock's
  `VulkanUseDedicatedAhbMemoryType` doesn't change it. The remaining guest-visible difference from
  stock on this image is the transport: stock gives it `gltransport=pipe` (no virtio-gpu,
  `VirtioGpuNext = 0`, `opengles.version=131072`), emu `virtio-gpu-asg` (`196609`). The cache
  stays off for google-xr.
- **API 35 phones abort the same way, by default.** They run on ANGLE under emu (stock runs them
  on the GLES encoder), and their RenderEngine aborts on the first decoded YV12 buffer, so any
  video playback restarts SurfaceFlinger there. API 36's guest driver imports the same buffer and
  shows the bars on both captures, so the failing import belongs to the older images' guest
  graphics stack on ANGLE, not to the renderer alone.

## Automotive

What the AAOS sources show (`device/generic/car/emulator`, `hardware/interfaces/automotive/vehicle`,
the emulator's `qemu-setup.cpp`), what simee does with it, and what still needs a real boot.

**Vehicle HAL.** The emulator VHAL (`vhal_aidl/VehicleEmulator`, API 33–36) opens the qemud
`car` pipe only when `ro.boot.qemu` is set; if the open fails it logs and carries on, and its
property values come from the image's own JSON config. So the pipe doesn't gate boot: it is how
the host drives the car. Stock registers the service only for car images (`build.prop`'s
`ro.product.name`, `ro.product.system.name` or `ro.build.flavor` contains `car`); simee does
the same (`Avd::is_car`, falling back to an `android-automotive*` tag when an image has no
`build.prop`) and refuses the pipe on every other image, as before.

The channel is `libqemud` framing (4 hex digits of length; the guest sends 64 KiB and larger
payloads with a 4-byte big-endian `len | 0x8000_0000` header) around proto2
`vhal_proto.EmulatorMessage`. The guest reads into a 2048-byte buffer and ends its read loop on
a payload that fills it, so host frames carry at most 2047 bytes. It answers every command in
order and sends `SET_PROPERTY_ASYNC` on its own from boot, so simee drains the pipe whether or
not anyone is waiting. `sim_core::vhal` is the protocol (a hand-written codec, no protobuf
dependency, checked against hand-encoded stock commands), `emu_vmm::pipe::car` the pipe.

Stock has no console command for the car (its controls live in the UI and in gRPC's
`sendCarEvent`), so simee adds one, as an extension:

```
car set <property> [<area>] <value>    # SET_PROPERTY_CMD, as stock's car page sends
car get <property> [<area>]            # GET_PROPERTY_CMD
car list                               # GET_PROPERTY_ALL_CMD
car names                              # the property names the console knows
```

Properties are VHAL names (`GEAR_SELECTION`, `PERF_VEHICLE_SPEED`, `IGNITION_STATE`, ...; short
`gear`, `speed`, `ignition`, `night`, `parking-brake`) or numeric ids; values are typed by the
id's type bits (`drive`/`P`, `on`/`acc`, `12.5`, `true`, `2,0` for vectors, hex for bytes).
Value lines read `property=<name> id=<hex> area=<n> status=<s> value=<text>`. simee reaches it
as the `vehicle` API method and CLI command (`simee vehicle <avd> gear drive`), for devices
whose form factor is auto.

**Audio.** From API 35 the car audio HAL (`audio.primary.caremu`) calls `mixer_open(0)` and
then `mixer_get_name()` without a NULL check, so without ALSA card 0 it most likely crash-loops.
simee's virtio-snd card (one output and one input stream, S16/S24/S32/float, 8–48 kHz, mono or
stereo, no jacks; virtio-mmio slot 18, where stock uses PCI) is there for car images and for
every image that enables `VirtioSndCard`, the phone, Wear, TV and XR images included, as on
stock. `EMU_VIRTIO_SND=1` (or `0`) forces the card on (or off) for any image.

How it plays (`crates/emu-vmm/src/virtio/snd.rs`, `crates/emu-vmm/src/audio/`): buffers
complete at the stream's nominal rate on the host's clock, so the HAL's blocking writes keep
their timing whatever the host device does. Playback is decoded into a lock-free ring as the
guest queues it, and the host's CoreAudio callback (`cpal`, macOS only; elsewhere the card is
silent) reads it at the device's own rate and channel count through a linear resampler, so
opening the stream never retunes the host device. A host stream opens on the guest's PCM
START and closes on STOP or RELEASE; `-verbose` logs each with its frame counts (frames
played, frames above -80 dB, dropped, skipped, silence-filled). Capture records the default
input only with `-allow-host-audio`; otherwise it is silence. After the host deschedules the
card's thread for longer than a period, only one overdue buffer completes at once and the rest
follow at the stream's rate: returning every queued period in one burst left the guest's
driver queuing nothing more, and every HAL write then timed out (EIO).

**Capturing playback.** The console copies what the guest plays, with or without `-no-audio`
(`crates/emu-vmm/src/audio/tap.rs`; a second reader on the playback path, ahead of the host ring):

```
audio capture start <path|unix:/socket> [wav|raw]   # a file is a WAV by default, a socket raw
audio capture status                                # running or stopped, format, frames captured, frames dropped
audio capture stop                                  # finishes the file, then the same report
```

The bytes are the guest's own, in the guest's format (rate, channels and sample format are in
the WAV header, and in `status` once the guest has played something; 24-bit samples are a
`WAVE_FORMAT_EXTENSIBLE` WAV, left-justified in a 32-bit word as that format says, so the WAV's samples are the guest's shifted up a byte; a raw capture keeps the guest's words as written). With no capture running a buffer costs
one atomic load. With one running it is copied into a 1 MiB queue that a writer thread drains;
the guest never waits for it, and frames the queue can't take (a slow socket) are dropped and
counted. A capture holds what the guest plays, not wall-clock time: silence the guest doesn't
queue isn't in it. A stream that changes format mid-capture has its new frames dropped and
counted. A socket reader that pauses (a write that times out after 2 s) costs the frames it didn't take, counted as dropped; the capture ends when the peer closes, or when it stays paused for more than about 6 s in the middle of a frame. `stop` and emu's exit wait at most about 2 s for a stalled reader, then drop and count what is still queued. A file's WAV sizes are filled in on `stop`, when emu exits (power-off, `kill`, SIGINT/SIGTERM) and once a second while capturing, so a file from an emu that was killed hard opens with at most about a second of audio missing, plus whatever was still queued; a socket's say "unknown". Software mode
(QEMU) has no tap. The API's `audio_capture_start` and `audio_capture_stop` drive it (#417): a WAV at
the caller's path or in `<avd>/simee/` (removed once measured), the stop's frames, RMS, peak, dBFS
and `peak_hz` read from the file. Checked on API 34 and 36 `google_apis` phones (2026-12-01,
release emu, `-no-audio`): a 3 s 1 kHz mono S16 tone played with `su 0 tinyplay` came back as
48 kHz mono S16, `peak_hz` 999.98, -9.03 dBFS (the tone's level), no frames dropped. A tone played
through AudioFlinger isn't checked yet: these images have no app for an `audio/wav` VIEW intent.

**The audio tee (#1058).** A recording's Android audio comes from a tee beside the capture: while
any holder holds it, emu writes what the guest plays to `<avd>/simee/audio-<pid>-tee.ring`
(`crates/emu-vmm/src/audio/tee.rs`, layout in `crates/sim-core/src/audio_tee.rs`):

```
audio tee start <holder>    # holds the tee (the first hold makes the ring); replies its state and path
audio tee status            # running or stopped, path, holders, records, frames, frames dropped
audio tee stop <holder>     # lets go; the last holder stops it and removes the ring
```

Each buffer is stamped with when its first frame plays by the card's pacing (after everything
queued before it, from the stream's cursor), on the host clock a recording uses
(`sim_hostclock::mono_ns`), and stored as stereo s16 at the guest's rate in fixed 4 KiB slots of a
4 MiB ring (about 10 s of one-period buffers). The tee is a tap listener with its own bounded
queue and thread, so it never delays a buffer's completion: a listener that falls behind loses
buffers (counted), and the next record says it doesn't continue the last, as does one the reader
was lapped on, so the recording starts a new segment there instead of joining across the hole.
Holders are named (`record_start` uses `rec-<pid>-<n>`; no spaces, `,` or `:`), so two takes of one
device share the ring and neither ends the other's. A holder named `rec-<pid>-<n>` whose process
is gone is dropped at the next `audio tee start` or `status` (the tee stops when none remain), so
a recorder that died costs one copy per buffer only until then. A writer that stopped on an error
(a full disk) is replaced by the next `start`, which makes a new ring (a reader of the old one
must reopen), and `start` refuses to name a ring that isn't running. The ring is the user's own
file in the private state directory; emu removes it on an orderly exit (power-off, a signal, `kill`),
and one left by a crashed or force-quit emu is removed by its PID at the next boot, as the
display's rings are. The stock emulator has no tee; software mode (QEMU) builds one but has no
sound card, so `start` answers `KO: this device has no sound card to tee`.

`audio_mute` before API 35 sets the media volume to 0, keeping the index it replaced in the
guest's `/data/local/tmp/simee-media-mute` for the unmute. On API 34 the shell's `cmd
media_session volume` changes nothing (AudioService notes the app op `AUDIO_MEDIA_VOLUME` for the
package `com.android.server.media` on uid 2000, fails and logs a SecurityException), so a set that
didn't apply goes again through `su 0`; checked on an API 34 `google_apis` phone (volume 60, mute,
unmute back to 60, 2026-12-01).

**The gRPC service** (`apps/emu/src/grpc.rs`, #1336). emu serves the part of stock's
`android.emulation.control.EmulatorController` that tools use for audio: `streamAudio` (what
the guest plays, from the tap above, in the caller's rate and channels) and `injectAudio`
(audio the guest records instead of the microphone or silence, one injection at a time, as
stock). Every other method answers `UNIMPLEMENTED`. AutoMobile's `captureAudio` and
`injectAudioInput` use it.

- Off by default, as stock. `-grpc <port>` turns it on for one launch; `SIMEE_EMU_GRPC=1`
  turns it on on the first free port from 8554 to 8653 (`SIMEE_EMU_GRPC=<port>` on that port;
  `0` or unset leaves it off). Without either, emu binds no port in 8554+. simee's own launches
  (`simee boot`, the API) pass the caller's `SIMEE_EMU_GRPC` on and add no `-grpc`;
  `scripts/automobile-harness-android.sh @<avd>` sets it, and warns when a running device it
  attaches to advertises no service.
- Plaintext HTTP/2 on 127.0.0.1 only. Every call needs `authorization: Bearer <token>`. The
  port and a fresh 128-bit token are in the running-instance file
  (`~/Library/Caches/TemporaryItems/avd/running/pid_<pid>.ini`: `grpc.port=`, `grpc.token=`),
  which emu writes 0600 (owner only; on Windows the per-user directory's access list). The
  token is compared in constant time.
- Limits, since anything on the host can connect before it authenticates: 8 connections at
  once (a ninth replaces the oldest connection that hasn't authenticated and is over 500 ms old;
  when all 8 have authenticated or are inside that grace, it is closed on accept. So a peer
  without the token can't lock out a client that has it, and a flood can't evict a client that is
  already connected and authenticates within the grace. It does not help a client that connects
  during a sustained reconnect flood: every slot is then a flooder inside its grace and the
  newcomer is refused at accept, usually every time, until the flood stops); 5 s from connecting to the first authenticated call,
  preface included, or the connection closes; a frame begun must arrive whole within 5 s and a
  write must complete within 5 s (a peer that stops reading is dropped); an authenticated
  connection with no call open closes after 60 s. Per connection: 4 calls at once (announced
  as `SETTINGS_MAX_CONCURRENT_STREAMS`; more get `RST_STREAM(REFUSED_STREAM)`), a header block
  (HEADERS plus CONTINUATIONs) of at most 16 KiB and a decoded header list of at most 16 KiB
  (`SETTINGS_MAX_HEADER_LIST_SIZE`, counted while decoding): past either, `GOAWAY
  (ENHANCE_YOUR_CALM)` and close. Every close after a GOAWAY is staged (RFC 9112 §9.6): emu
  half-closes, then reads and discards what the peer still sends for up to 1 s, so it never
  closes with unread input, which would send a TCP reset that can make the peer's stack discard
  the unread GOAWAY (Windows does). A `SETTINGS_MAX_FRAME_SIZE` outside 2^14..2^24-1 is `GOAWAY(PROTOCOL_ERROR)`, as RFC 9113 says. A writer whose flow-control window stays shut for 10 s
  resets its stream.
- `streamAudio` takes an output rate of 1 Hz to 48 kHz, as stock does. `injectAudio` takes 8 to 48 kHz, at most 1 s of audio per packet (AutoMobile sends 20 ms),
  and paces it into the card at real time with a 300 ms lead on its own thread, never on the
  connection's reader. Its stream window is credited back as the audio is consumed (at most
  64 KiB waiting), so a fast client waits on flow control rather than filling memory. A
  `RST_STREAM`, `GOAWAY` or disconnect ends the injection within about 10 ms and frees the card
  for the next one; at the end of a call, emu waits at most 3 s for the queued audio to play
  before answering.

Checked on API 36 `google_apis` (phone, `android.hardware.audio@7.1-impl.ranchu`): the card
is `/proc/asound` card 0 (`pcmC0D0p`, `pcmC0D0c`); AudioFlinger's primary output (48 kHz,
stereo S16, 1088-frame HAL buffer) plays through it, the HAL setting 544-frame periods in a
2176-frame buffer; a ringtone preview (`am start -a android.intent.action.VIEW -t audio/ogg
-d file:///product/media/audio/ringtones/Andromeda.ogg`) played on the Mac's speakers, about
11 s of it with no underrun on either side and no HAL write errors. Phone API 35 and 37
(`google_apis`), Wear (`android-wear-signed` 37) and TV (`android-tv` 36) boot with the card
(2026-11-25, release emu, `-no-audio -verbose`): each has `/dev/snd/pcmC0D0p`, its audio HAL
opens the playback stream (48 kHz stereo S16, 2176-byte periods in an 8704-byte buffer) for a
UI sound or a ringtone preview, and a minute of logcat after that has no audio HAL errors. The
looping ringtone preview on the phones logs `AudioTrack: pauseAndWait: timeout expired` (a
warning in the player's client, about every 3 s while it loops). Not yet booted with the card:
Automotive, XR; capture from a real microphone.

An I/O buffer may carry at most the stream's buffer and no more than its ring holds (1 s):
longer chains complete as a bad message without being read, so a guest can't make the card
copy, decode or allocate gigabytes.

**Needs a real boot.** Whether the car image reaches the launcher with these two pieces; that
the VHAL connects and `car get gear` answers; that the kernel's `virtio_snd` driver binds on
virtio-mmio and `caremu` opens card 0 (its mixer has no controls, which its init loop
tolerates); and the rest of the car stack (EVS, cluster display, rotary controller), which
simee doesn't model.

**Checked offline** against `system-images;android-34-ext9;android-automotive;arm64-v8a` r5
(`scripts/inspect-image.py`, `emu -avd Car34 -dry-run`): the image ships `build.prop` beside it,
so simee recognizes it as a car and adds `qemud:car` and the sound card; its first-stage fstab
and modules match the board; its VHAL (`android.hardware.automotive.vehicle@V1-emulator-service`)
opens `pipe:qemud:car`, over vsock first; and every property and gear/ignition value in
`sim_core::vhal` exists in the image's own `vehicle-types-meta.json` (a trimmed copy is a test
fixture). Its vendor also runs EVS, CAN, broadcast radio and remote-access HALs, none of which
simee serves.

## Whole-system profiler

emu samples the guest's vCPUs from the hypervisor (#186), on the console as a simee extension:
`profile start [<rate Hz>] [<seconds>]` (default 1000 Hz for 10 s; 10 to 10,000 Hz, up to 600 s)
answers `running <path>`, `profile status` answers `none`, `running <path>`, `done <path>
samples=<n> rounds=<n> missed=<n> unreadable=<n> dropped=<n> rate_hz=<x> slowed=<n>
overhead=<x> per_sample_ns=<n>` or `failed <why>`, and `profile stop` ends a run early. The raw
stacks (`sim_core::profile::raw`) go to `<avd>/simee/profile-<pid>-<n>.samples`; `profile_vm`
(docs/api.md) runs it, reads the guest kernel's kallsyms over adb as root and writes the folded
stacks and a Perfetto trace beside them. Hypervisor.framework only: KVM and software mode answer
`KO: no vCPU sampler here`. Design and what is left: [research/vm-profiler.md](research/vm-profiler.md);
the evidence for kicking rather than sampling at exits is in "Performance notes" below.

## Guest clock

emu controls the guest's time (#187), on the console as a simee extension (stock has no
command for it): `clock status`, `clock freeze`, `clock resume`, `clock step <duration>` (`1h`,
`90s`, `250ms`, `1h30m`) and `clock rate <x>` (0.001 to 1000). Each answers with one line,
`state=running|frozen rate=<x> guest_ns=<n> host_ns=<n> lead_ns=<n> applied=yes|no`
(`sim_core::guest_time::Status`); a step first says `step substeps=<n> deadlines=<n>`.
`clock vtimer` (#1043) answers `offset_ticks=<n> cntfrq_hz=<n> timebase=<numer>/<denom>`
(`sim_core::clock::Vtimer`): the counter offset the vCPUs run with (`host_ticks = CNTVCT +
offset_ticks`), which a `clock` change moves, so it is asked for rather than written to the
running-instance file. Unbound (KVM, software mode) it is a `KO`: a recording there maps the
guest's stamps by its adb pair alone.
The adb pair itself needs root (the kernel's timer list, read through `su 0`): on `user` and
Play Store images it can't be read, a recording says `error: guest clock` and
`clock_unmapped:logcat`, and its logcat lines are placed on arrival (docs/api.md, "Guest
clock"). A root-free guest reader is a follow-up.

How it works (`crates/sim-core/src/guest_time.rs` is the model, `crates/emu-vmm/src/clock.rs`
the runtime):

- The guest reads its counter as the host's less an offset (`CNTVOFF_EL2`). An offset can't stop
  the counter or change its rate, so every change holds all vCPUs out of the guest at a gate they
  pass before each entry, programs the new offset, and releases them. All vCPUs change together,
  so no vCPU reads time going backwards. KVM's VM-wide `KVM_ARM_SET_COUNTER_OFFSET` needs this
  too: it returns `EBUSY` while a vCPU ioctl runs
  ([KVM API 4.138](https://docs.kernel.org/virt/kvm/api.html)).
- **Freeze** keeps the vCPUs held. Nothing runs, so no timer fires, and device interrupts wait
  in the GIC. On resume the counter continues from the value it had when the last vCPU left.
- **Step** advances in sub-steps, stopping at each vCPU's armed vtimer deadline in the window.
  At each stop the guest runs until every released vCPU is idle again with its timer re-armed
  past that time (at most 20 ms), so timers fire in order, each at its own time. Deadlines closer
  than `step / 256` fire together, which bounds a step to 256 sub-steps.
- **Rate** cuts host time into 10 ms quanta. Faster than real time, each quantum ends with a
  forward jump. Slower, the guest runs for `rate × 10 ms` of each quantum and is held for the
  rest. Host-side WFI waits scale with the rate. A frozen guest's timers wait for the resume.
- The **RTC** (PL031) adds the clock's lead (guest time minus host time since boot) to the
  host's wall time. The wall time a guest reads at boot or after a suspend then agrees with its
  counter. While running, Linux's `CLOCK_REALTIME` follows the counter by itself.

Where it applies: Hypervisor.framework (Apple silicon). On KVM and in software mode the clock
stays unbound: `clock status` says `applied=no`, and a change is a `KO` that says nothing was
applied and gives what the model would have done. KVM needs `ClockBackend` (the gate before
each `KVM_RUN`, and `KVM_ARM_SET_COUNTER_OFFSET`). A reboot starts the clock over at real time.

Not yet verified on a device (#187's checks, which need a Mac):

- an alarm 1 h ahead fires after `clock step 1h` in under a second;
- a frozen guest's `SystemClock.elapsedRealtime()` stops;
- `clock rate 10` fires a 60 s timer in about 6 s;
- nothing crashes or drifts after a resume.

Android's network time (NITZ from the modem, NTP when automatic time is on) can still set the
guest's wall clock back to the host's.

## Performance notes

What has mattered so far, measured with `sample` and the `-verbose` exit counters:

- **The whole-system profiler kicks the vCPUs; it can't wait for their exits (#186).** On an API
  35 `google_apis` guest (4 vCPUs, macOS 26, 2026-12-06) `-verbose` counted no WFI and no vtimer
  exits at all: Hypervisor.framework's in-kernel GIC handles both, and an idle vCPU waits inside
  `hv_vcpu_run`. The exits left are device MMIO (vcpu1: about 37,000 in 150 s from boot, bunched at I/O),
  and a CPU-bound vCPU makes almost none, so sampling at exits would see neither busy code nor
  the rate asked for. `profile_vm` instead forces every vCPU out together each round
  (`hv_vcpus_exit`, one call) and each samples itself at that exit; a kick that finds a vCPU just
  past a `wfi` is counted idle (all 40,854 kernel samples in `cpu_do_idle` of a first run were at
  the instruction after its `wfi`). At 1 kHz the time each sample held its vCPU out of the guest
  was 350 to 550 ns (0.04% of the vCPUs' time, emu's own count, which leaves out the exit and
  re-entry); `dd if=/dev/zero of=/dev/null` throughput, four runs each interleaved, was 2.19 s
  median without and 2.24 s with, inside its run-to-run spread (2.08 to 2.38 s). A spike on a busy
  host, not a quiet-host benchmark: nothing in docs/benchmarks.md yet.
- **Thread classes on the frame path (a hypothesis, not yet measured).** Every thread a frame
  crosses, the QoS class and timer tier each gets, and the plan for measuring frame gaps with and
  without a compile running: [research/frame-path-qos.md](research/frame-path-qos.md).
- **Frame trace: where a frame's time goes, per stage, in nanoseconds.** `emu -verbose` and the
  HUD show only the ends (fps, jank, a frame reaching `display.sock`). With
  `SIMEE_FRAME_TRACE=<prefix>` set, `emu` and the desktop each keep a ring of the last 4096 frames'
  stage times (host monotonic clock, `CLOCK_UPTIME_RAW` on macOS, comparable across processes;
  `sim_core::frame_trace`) and write `<prefix>-<process>-<pid>.jsonl` about once a second. Off
  (the default) a mark is one load and a branch: 2.1 ns per call in a release build on a Linux
  x86_64 VM (`cargo test --release -p simee-core --test frame_trace_off -- --nocapture`; a debug
  build 24 ns); on, it is the clock read and a few atomic stores, with no allocation or lock.
  Frames are keyed by the number the emulator counts and the stream already carries, so the two
  files join with no wire change. The stages, in order: `post` (the guest's post noticed,
  `FrameStore`'s stamp), `woken` (the display server's stream thread woke), `paced` (its GCRA
  wait is over), `read_start`/`read_end` (the renderer readback or surface copy; absent when
  another reader already read that frame), `ring_write` (the frame is in the ring slot or socket
  buffer), `sent` (the announcement is on the socket) in `emu`; `recv` (the client took up the
  announcement), `ready` (its pixels copied out of the ring), `handed` (given to the toolkit's
  `Pixels`) and `shown` (the window's view was built with the frame: the nearest the desktop
  sees to the draw, since the draw itself is inside Rune) in the desktop. To capture on the Mac:

  ```bash
  SIMEE_FRAME_TRACE=/tmp/ft emu -avd <name> &            # or: simee start <avd> with it exported
  SIMEE_FRAME_TRACE=/tmp/ft simee-desktop                # same prefix, the same boot
  # ... scroll something for 10 s, then stop both (the files are current to a second)
  cargo run --release -p simee-core --example frame_trace -- $(ls -t /tmp/ft-emu-*.jsonl | head -1) $(ls -t /tmp/ft-desktop-*.jsonl | head -1)
  ```

  Name one file per process, from the same run: frame numbers restart each boot, so the report
  refuses two `emu` files (or two `desktop` ones) rather than joining frames of different runs.
  Each `display.sock` stream stamps `woken` to `sent` on its own lane (a `lane` field in the
  file), so a second client (a recording, a WHIP publisher) doesn't overwrite the desktop's
  times; a stage that more than one stream stamped for a frame is left out of that frame's
  report, since the desktop's stages can't be matched to one of them. The desktop does the same
  on its side: each device's display connection takes a lane when it connects
  (`frame_trace::client_lane`, 1 up in connection order; a reconnect takes a new one) and stamps `recv` to `shown` on it, so
  two devices' frames with one number keep separate times. Joined whole, a desktop file with two
  devices leaves out the stages both stamped for a frame number; `Trace::only_lane` keeps one
  device's lane to join with its `emu` file. Past seven lanes in one process the lane numbers
  keep counting but the rings are shared (lane 8 with lane 1): clients sharing a ring evict each
  other's frames, and rarely a stage can land on the other's lane, so keep a trace to seven
  connections (reconnects count) per desktop process.

  The desktop also names each lane: when a connection takes its lane it writes
  `{"lane_name":N,"device":"<udid>"}` (`frame_trace::name_lane`, the device's AVD name or serial)
  into its file, and the report prints a `lane N: <device>` line for each. Files from before this
  have no such lines and parse as before. `--lane N` keeps one lane of the desktop's file (through
  `Trace::only_lane`; `emu`'s own stream lanes are left whole) and the report then names only that
  device:

  ```bash
  cargo run --release -p simee-core --example frame_trace -- --lane 2 /tmp/ft-emu-<pid>.jsonl $(ls -t /tmp/ft-desktop-*.jsonl | head -1)
  ```

  Name the one `emu` file of that lane's device: with two devices there are two, and the report
  refuses both. The file is named by the emulator's pid: take the pid of the emulator running
  the AVD the `lane N:` line names (for example from `ps`), since emu's own file doesn't carry
  its AVD yet. A `--lane` the desktop's file has no records for is an error.

  The report gives each interval between two stages a frame passed (n, p50/p90/p99/max in ns, its
  share of the end-to-end time, and the frames where that interval alone took over 16.7 ms), the
  end-to-end distribution, and for each stage the frames that reached it more than 16.7 ms after
  their post. Frames seen by one process only still give that process's intervals. The ring holds
  4096 frames (68 s at 60 fps): capture a short window. No number from it is published yet;
  `docs/benchmarks.md` gets rows when a quiet-host run on a Mac exists (this was built and tested
  on Linux, with no device).
- **GLES over the goldfish pipe (API 29–30): the renderer's own render channels.** These
  images' GLES encoder writes its stream to an `opengles` pipe per guest GL thread. The stock
  emulator serves that pipe from `libandroid-emu-shared` (`EmuglPipe`), not from the renderer
  library: `libgfxstream_backend` has no `opengles` service, and its exported
  `android_pipe_guest_*` API only reaches the services it registers (`GLProcessPipe`,
  `refcount`, adb), with no exported hook for host wakeups. What it does export is the class
  `EmuglPipe` sits on, `RenderChannelImpl` (constructor, `tryWrite`, `readBefore`,
  `waitUntilWritable`, `stop`, destructor): one channel is one render thread, and its two
  buffer queues take their own lock. emu constructs one per pipe
  (`crates/emu-gfxstream/src/channel.rs`), after checking the shape it relies on: the size
  `createRenderChannel` allocates, decoded from its code, and the vtable of what it built. Guest
  writes go into the channel from the vCPU (one copy into the channel's buffer); a reader thread
  per pipe sleeps in `readBefore` and hands replies to the pipe device, which wakes the guest.
  The alternatives were worse for a farm: virtio-gpu contexts with `PIPE_BUFFER` transfers
  (`VirtioGpuRenderThreadPipe`) read exactly the size asked, block for it, and must stay on the
  single thread that makes `stream_renderer_*` calls, so every guest process would wait on every
  other; loading `libandroid-emu-shared` would bring AppKit, Qt-era agents and the stock
  emulator's globals into emu. Like stock, each connection has its own render thread running in
  parallel; emu adds one sleeping thread per connection. `GLProcessPipe` tells the renderer when
  a guest process starts and exits (`FrameBuffer::createGraphicsProcessResources`,
  `cleanupProcGLObjects` on a cleanup thread), as the stock pipe does. The renderer offers these
  guests neither the virtio-gpu extensions (`VirtioGpuNext`, `VirtioGpuNativeSync`) nor shared
  host-memory slots: API 29's gralloc takes a shared slot for each color buffer update and fails
  on the large ones ("lockAndWriteDma: ERROR: No DMA context bound!"), so system_server's
  software-drawn windows never post and its watchdog restarts it; stock doesn't offer slots to
  these images either (its `HostComposition ext` line, 2026-11-26).

- **API 29's first boot runs the host GLES on SwiftShader (#94).** On ANGLE's Metal backend a
  fresh API 29 `default` AVD (or `-wipe-data`) stops before the launcher: `sys.boot_completed`
  comes, then system_server's watchdog fires and restarts it, again and again (5 of 5 first
  boots, 2026-11-26; warm boots of the same AVD reach the launcher). A guest `glClear` on a user
  framebuffer (a 16x32 texture attached at `GL_COLOR_ATTACHMENT0`, no EGL surface current;
  lldb on the faulting render thread, 2026-11-26) reaches
  `rx::FramebufferMtl::clearWithLoadOpRenderPassNotStarted` with a color attachment whose Metal
  texture is gone (`EXC_BAD_ACCESS` at `0x38`). gfxstream's Mach exception handler
  (`MacSegvHandler`) answers a fault outside its registered ranges with success, so the thread
  re-runs the faulting load forever at 100% CPU while holding ANGLE's global lock, and every
  other render thread waits on that lock; the composer HAL and bootanimation then spin on their
  `O_NONBLOCK` `opengles` pipes (36.5M goldfish-pipe `CMD` writes in 40 s), a symptom. The fault
  is timing-dependent: with lldb attached from launch the same first boot reached the launcher
  (2 of 2), and the texture and framebuffer are the guest's Skia objects, which emu doesn't
  create or size, so emu has no input to change; the bug is in the SDK's ANGLE build
  (`fbf66f49c7cc`). Stock renders a headless first boot with `swangle` (ANGLE on SwiftShader)
  too. So emu runs ANGLE on SwiftShader for an API 29 image's first boot (no `userdata.img`
  yet, as stock tells a first boot) and on Metal afterwards; `-verbose` says so.
  `ANGLE_DEFAULT_PLATFORM` overrides it (`metal` reproduces the hang). Times to the launcher are
  in [benchmarks](benchmarks.md#api-29-gles-over-the-goldfish-pipe). API 30 `google_apis` and
  API 36 first-boot on Metal to the launcher.

- **API 29–30's reference RIL gets the stock modem's answers (#83).** These images' `rild`
  (the goldfish `libreference-ril`, over `qemud:gsm`) polls `AT+CREG?`, `AT+CGREG?` and
  `AT+CTEC?` and reads a fifth `+CREG` field as the voice radio technology, an Android
  `RIL_RadioTechnology`. emu answered as it answers the radio HAL, with TS 27.007's `<AcT>`
  (`7`, E-UTRAN), which the RIL read as `EVDO_0`: the phone switched to CDMA, the next GPRS
  report switched it back, and the device idled at 149–156% of a host core with
  `com.android.phone` and `system_server` busy. Once a guest opens `qemud:gsm`, the modem answers
  in stock's formats (`crates/emu-vmm/src/modem/mod.rs`): `+CREG` without a technology,
  `+CGREG`/`+CEREG` with the Android one in hex (LTE `000e`), and `+CTEC` with technology
  indices (emu's own values, not stock's GSM-only ones). Idle CPU fell to 2.9% and 2.1% of a core (stock: 5.4% and 3.7%;
  [benchmarks](benchmarks.md#api-29-and-30-first-boots-and-idle-host-cpu)).

- **In-kernel GICv3.** The stock board emulates a GICv2 in userspace. Here interrupt
  acknowledge, EOI and the virtual timer never leave the guest, and an idle vCPU parks inside
  the framework (zero WFI exits in practice).
- **No kick on interrupt (macOS 26 and later).** An earlier macOS left a vCPU idling inside the framework asleep
  until its own timer fired when a device raised an SPI, and kicking vCPUs out of
  `hv_vcpu_run` after raising one cut first-boot `/data` encryption from 22 s to 8 s. On macOS
  26.6 `hv_gic_set_spi` alone wakes the target, as other VMMs on macOS 26 found, and the kicks
  only cost exits. The guest routes every SPI to vCPU0 (Android has no irqbalance), so each
  device completion cost vCPU0 an InterruptStatus read, an InterruptACK write and a kick, and
  the kicks were 28% of its guest entries. A/B on an API 36 phone (720×1280, 4 vCPUs), M3 Max,
  macOS 26.6.2, 2026-11-26, interleaved, `scripts/android-bench.sh`, median boot to
  `sys.boot_completed` (runs), targeted kicks → none. The first-boot row is the runs at a 1-minute
  load of 7.7 to 8.1 on 16 CPUs; an earlier set at load 9.5 to 20 had starved runs in it and is
  not used. The warm row was measured at load 9.6 to 13.2.

  | Boot | Targeted kicks | No kicks | vCPU0 guest entries at boot | emu CPU-s at boot |
  | --- | --- | --- | --- | --- |
  | First (`-wipe-data`: format, `/data` encryption, dexopt) | 11.4 s (11.4, 11.5, 11.4) | 11.6 s (11.8, 11.4) | 348k → 257k | 21.7 → 22.1 |
  | Warm | 4.2 s (4.7, 3.5, 3.6, 3.9, 4.6, 4.4) | 3.7 s (3.7, 3.7, 3.7, 3.7, 5.2, 4.8) | 59.7k → 41.4k | 9.3 → 8.7 |

  First boot is a tie: no kicks is 0.2 s slower on a median of two, inside the spread, with a
  quarter fewer vCPU0 guest entries. Owed: a third low-load `none` run and more of both (the host
  load climbed past 14 during the rest of the rerun, and those boots, 12.6 to 22.8 s, are not
  published). The warm-boot, vCPU0-entry and jank rows are what the default rests on. The
  default is chosen from the macOS version (`Mode::default_for_macos`): `none` on 26 and later,
  `targeted` below 26 and when the version can't be read, because the 22 s to 8 s stall was
  seen on an earlier macOS and nothing here measured those.

  Without kicks vCPU0 had 1 canceled exit per boot instead of about 16k (warm) or 100k (first).
  Launcher swipes (`scripts/android-jank.sh`, a minute after boot, 2 boots per arm, 3 runs
  each, interleaved, host load 5 to 11) didn't move: janky frames median 0.4% with kicks and 0.2%
  without, p90 5 ms in both, emu 28% and 25% of a core. (At host load 16 to 54 both arms were
  janky, 2–66%, in step with the load, not the arm.) No boot or frame got slower, so `none` is
  the default; `EMU_VCPU_WAKE=targeted` brings the targeted
  kicks back (only the SPI's `GICD_IROUTER` target, only while it is in the guest, once per
  entry; `crates/emu-vmm/src/wake.rs`) and `EMU_VCPU_WAKE=all` the old kick-everyone. Moving
  SPIs off vCPU0 or suppressing more notifications would not pay yet: the MMIO handlers took
  0.15 s of vCPU0's 20.7 s over a boot and 15 s of use (`EMU_EXIT_PROFILE=1`), and blk requests
  arrive one at a time, so each is one QueueNotify and one interrupt with or without event-idx.
- **Where a boot's host time goes** (same phone, `sample <pid> 5` during boot and during
  `scripts/android-jank.sh`, 2026-11-26). Nearly all of emu's CPU is the guest running inside
  `hv_trap`; VMM code (MMIO handlers, `preadv`/`pwritev`, the wake bookkeeping) was under 2% of
  the samples. Ranked by what a user waits for:
  1. *The renderer's Metal shader compiles.* With Metal's cache warm the init takes 0.33 s;
     cold it took 4.5 and 5.1 s (2 of 20 launches that day), and the boot waits for it. Mostly
     ANGLE's own Metal shader library, which a renderer without GL no longer compiles (host
     ANGLE on SwiftShader, cold 1.5 s), and why it went cold: "Renderer init and Metal's shader
     cache" below.
  2. *The renderer's ring polling.* gfxstream's render threads yield-spin on the
     address-space-graphics ring (`RingStream::readRaw` → `cthread_yield`) while the guest
     draws. Measured again after the Vulkan-only renderer: about 1% of a core; see "Ring
     polling" below.
  3. *Interrupt round trips on vCPU0*, now without the kicks (above): three exits per block
     request, 0.15 s of handler time per 20 s.
  4. *Teardown.* A stop takes 0.2–0.6 s; releasing the userdata disk took 0.3 s once (its
     worker's last writes). `-verbose` prints every teardown step over 250 ms, and a stop that
     overruns 5 s says which step it was waiting for and prints the exit counts before exiting.
     Once the machine is down, emu flushes stdout, stderr and `console.log`, drops the
     running-instance advertisement and the display socket, then calls `_exit` with the same code
     (#829): the renderer's C++ static destructors no longer run beside threads the guest started
     in it. It moved no time: SIGINT to process gone took 140, 162 and 162 ms before (median
     162) and 140, 170 and 179 ms after (median 170), on an API 36 google_apis phone 20 s after
     `sys.boot_completed` (M3 Max, 2026-11-29, host load 17 to 27, no quiet gate, so not a
     `docs/benchmarks.md` row). Console `kill` and the guest's power-off still exit 0, SIGINT
     130, and none left the advertisement or `display.sock` behind.
- **Teardown on a loaded host (#838): no stop came near 5 s.** Loaded-host smoke numbers, not a
  `docs/benchmarks.md` row (no quiet gate): an API 35 google_apis phone (a throwaway AVD), the
  release `emu -verbose`, stopped 5 s after `sys.boot_completed` with `kill -INT <pid>` or
  `adb -s emulator-<port> emu kill`; M3 Max, 16 CPUs, macOS 26.6, 2026-11-30, with other lanes'
  devices and builds running. A watcher polling every 2 ms (`kill -0 <pid>`, the
  `pid_<pid>.ini` advertisement, `<avd>/simee/display.sock`) timed the stop to each one gone,
  and emu's stderr was timestamped line by line.

  | Host | Stop | Runs | Signal to process gone: min / median / max | 1-min load |
  |---|---|---|---|---|
  | quiet | SIGINT | 8 | 0.128 / 0.147 / 0.158 s | 4.5–7.4 |
  | quiet | console `kill` | 8 | 0.139 / 0.146 / 0.163 s | 5.2–7.2 |
  | 48 CPU spinners and other lanes | SIGINT | 6 | 0.136 / 0.152 / 0.182 s | 20–36 |
  | 48 CPU spinners and other lanes | console `kill` | 6 | 0.146 / 0.165 / 0.196 s | 25–36 |

  Where it goes: about 0.1 s from the signal to the machine down (vCPU joins, device release,
  VM and RAM; no step over 250 ms, so `-verbose` printed none), about 1 ms to flush the logs and
  remove the advertisement and `display.sock`, then 30–40 ms inside `_exit` (the kernel tearing
  the process down). The logcat drain (#964) never waited and no run dropped logcat bytes. No
  run went over 2 s, so there was no slow teardown to `sample`. An earlier 8 timed with a slow
  shell poll (two Python starts per poll) read 0.34–1.46 s at load 9–38, but each saw the
  advertisement, the socket and the process go in the same poll, and in the one with stderr
  timestamps (1.46 s) the machine was down at 0.16 s: that tail is the poll, not emu. The 5 s
  overrun #33 saw (1 stop in 18, during a farm benchmark) did not reproduce in 36 stops.
  `-verbose` now also marks the orderly exit's own steps (flushing the logs, removing the
  advertisement, removing the display socket), so a slow one is printed by name, and a stop
  that overruns names it.
- **Plain `fsync` for guest flushes.** `std`'s `sync_data` is `F_FULLFSYNC` on macOS, which
  drains the drive cache. It was 75% of the userdata disk thread's time, and APEX
  decompression on first boot took more than 270 s; with plain `fsync` it takes about 70 s.
  Writes already sit in the host page cache, so an emulator crash loses nothing either way.
- **Zero-copy disk I/O.** `pread`/`pwrite` go straight between the image and guest RAM, one
  worker thread per disk, so the vCPU that kicked a queue goes back to the guest at once.
- **One syscall per block request, no kicks while draining.** Linux sends a 128 KiB request as
  one indirect table of up to 32 scattered pages; virtio-blk issued a `pread`/`pwrite` per page.
  Now a request is one `preadv`/`pwritev` (guest-adjacent pages merged, at most 1024 iovecs a
  call), an ephemeral disk checks its overlay once per request, and a whole-chunk write to an
  ephemeral disk no longer reads the base chunk it replaces. In-process A/B medians on a loaded
  Mac (`cargo test --release -p simee-emu-vmm disk_vectored_vs_per_segment -- --ignored`), per
  request: persistent read 20 → 7.2 µs, persistent write 62 → 9.9 µs, ephemeral read 20 → 7.5
  µs; the skipped base read takes ephemeral writes to fresh chunks from 16 to 10.5 µs. The
  worker turns notifications off while it drains and back on with a recheck (QEMU's
  `virtio_queue_set_notification`; publish `avail_event`, full barrier, reread `avail.idx`), so
  a guest that publishes while a request is being served doesn't kick. With a driver thread
  racing the worker (`blk_kicks_while_draining`), kicks per request at queue depth 2 went from
  1.0 to 0.001 with event-idx, and at every depth ≥ 2 from 1.0 to under 0.005 without it; at
  depth ≥ 4 with event-idx the old code already rarely kicked. Each saved kick is an MMIO exit
  on a real guest. Popping a 34-entry indirect chain into a reused `Chain`, with the table read
  in one copy, takes 82 ns instead of about 400 (`queue_pop_indirect`).
- **Sparse, lazily committed memory.** Guest RAM is an untouched anonymous mapping and the
  userdata image is a sparse file.
- **Discard punches holes.** virtio-blk `DISCARD`/`WRITE_ZEROES` become `F_PUNCHHOLE` on
  persistent images (an in-memory zeroed-range set on ephemeral ones), so space the guest frees
  goes back to the host: with `/data` mounted `-o discard`, writing then deleting 512 MiB grew
  the image by 525 MB and shrank it by 524 MB. A whole-disk FITRIM takes 90 ms. `/data` sits on
  dm-default-key metadata encryption, which passes discard through but not write-zeroes, and
  zeroes it writes land as ciphertext. So discard is the only way to free space, and a fresh
  first boot (about 610 MB allocated) has only about 2 MB left to trim.
- **AVD disks are copy-on-write clones (#203).** Every disk an AVD is made from (a golden's,
  `-clone-avd`'s, `boot.prop`) goes through one helper, `emu_avd::clone::clone_file`:
  `clonefile(2)` on APFS, `FICLONE` on Linux file systems with reflinks, else a copy of only the
  data extents (`SEEK_DATA`/`SEEK_HOLE`), keeping the source's mode and extended attributes. On
  one APFS volume it was already a clone (`std::fs::copy` tries `fclonefileat` first):
  `-clone-avd` of an AVD with a 6 GiB userdata takes 11 ms and no disk before and after, and
  `-create-avd ... -no-golden` 11 ms and 20 KiB (only the ini files; median of 5, M3 Max, macOS
  26.6.2, 2026-11-27, host load about 7). What changed is the fallback: from an AVD whose disks
  are on another APFS volume (`EXDEV`; a 6 GiB userdata holding 1 GiB of data), `std::fs::copy`'s
  `fcopyfile` filled the holes, 2.97 s and 6.1 GiB per clone; the extent copy takes 0.57 s and
  1.0 GiB (median of 5, same host and day).
  The key is the one disk written at boot, so `emu_avd::clone::clone_file_atomic` copies
  `encryptionkey.img` under `.encryptionkey.img.partial` and renames it into place: a kill mid-copy
  leaves no half-written key at the final name. A symlink at that path, dangling or not, is
  refused with an error naming it (the old `std::fs::copy` wrote through it). The tests run the
  real `FICLONE` where the file system has it; `SIMEE_REFLINK_DIR=<dir on Btrfs or XFS>` points
  them at one (a loop-mounted `mkfs.xfs -m reflink=1` image works).
- **Screenshots: fast PNG, no re-encode, no needless copies.** Automation takes a screenshot
  after nearly every step. On a 2480×1740 screen (`cargo run --release -p simee-core --example
  frame_bench`), PNG encoding at the `png` crate's default level took 74 ms and BGRA→RGBA
  conversion 11 ms; `Fast` (fdeflate) encodes in 11.5 ms for a file 1.7× larger, and a conversion
  loop per pixel format (no per-pixel `match`) takes 7.8 ms: 86 → 19 ms. The API passes the
  emulator's PNG straight through (with `path`, emu writes the file itself) instead of decoding
  and re-encoding it, and the display socket's frame loop no longer clones the whole frame just
  to read its size. The display socket's per-frame downscale (a box filter) went from 22.7 to
  7.2 ms at factor 2 (16.4 to 7.5 ms at 3): const-generic kernels for factors 2–4 and division by
  a reciprocal, identical output.
- **The frame path: no copy per post, one readback per frame, a shared-memory ring.** The path
  is described in [the display design](design/desktop-and-display.md#frame-path-built). Stage by
  stage for the desktop's stream (`hello 1080`) on a 4-core Linux VM (memcpy 5.4 GB/s), medians,
  tablet 2480×1740 / phone 1080×2400:

  | Stage | Before | After | Benchmark (`--ignored --nocapture`) |
  | --- | --- | --- | --- |
  | Post callback (renderer thread) | 3.9 / 1.6 ms copy | 0.0002 ms (size only) | `cargo test --release -p simee-emu-vmm present_cost` |
  | Readback | per stream and per screenshot: Vulkan → CPU → GL → CPU under the FrameBuffer lock | once per frame, shared by streams and screenshots (a full-size ring stream reads straight into its slot): Vulkan → CPU | needs a Mac (below) |
  | Scale (/3 / /1) | 8.0 ms / 1.8 ms copy | 2.0 ms (2.8 on one thread) / none | `cargo test --release -p simee-core downscale_cost` |
  | Emulator → socket (1.9 / 10.4 MB) | 0.86 / 3.7 ms of writes | a 32-byte notice | `cargo test --release -p simee-emu transport_cost` |
  | Emulator CPU per frame besides the readback | ≈12.8 / ≈7.1 ms | ≈2.0 / ≈0 ms | sum of the above |
  | Post → client holds the pixels | — | 8.1–9.0 / 8.0–8.8 ms (ring), 7.8–10.3 / 8.5–9.3 ms (socket), across runs | `CASE=2480,1080,true cargo test --release -p simee-emu frame_path_latency` |

  End to end the ring and the socket tie on this VM: the latency is mostly two memory-bound
  copies, the stand-in readback (a memcpy of the frame) and the client's copy into the buffer it
  hands to `Pixels` (its `pread` costs what a socket read did). What the ring removes is the
  emulator's work: no payload writes, and frames are scaled (or read back) straight into shared
  memory. A new ring is written out in full when it's made (so a full disk is an error rather than a
  `SIGBUS`), which costs its first frames 20–60 ms here, once per ring. Frames scale on one thread below 16 MiB of input and in up to 4
  bands above: two threads were slower than one on this VM (likely SMT siblings), four faster.
  A ring is POSIX shared memory (`/simee-<pid>-<n>`, #1652), so its dirty pages have no file to
  be written back to; where `shm_open` fails it is a file in `<avd>/simee/` as before. It is made
  once for the screen's whole size (width × height, which every turn and every fold posture of
  it fits within), so a rotation or fold reuses it instead of paying the write-out (#1653); only a
  screen that grows past it gets a new ring. The macOS disk-write and first-frame-after-rotation
  measurements are still owed (`docs/benchmarks.md`, "Not yet measured"). With a GL backend the direct Vulkan
  readback is checked against the GL one on its first 3 frames and turned off if they differ
  (`EMU_READBACK=gl` turns it off outright); a Vulkan-only renderer has only the direct one.
- **Vulkan-only renderer.** With a GL backend, gfxstream gives every color buffer a GL texture
  beside its Vulkan image, and after each guest queue submit copies the image into it on the CPU:
  a Vulkan readback, then `glTexSubImage2D`, which Apple's driver retiles on the CPU
  (`agxsTwiddleAddressCommon` was a fifth of a core in `sample` while a tablet animated). Two
  full-frame copies per frame, so the cost grows with the screen: 16 MB each on a 2560×1600
  tablet, whose launcher missed 37% of its frames. The guest's GLES runs on ANGLE over its own
  Vulkan, so nothing reads the GL side, and emu starts the renderer without GL (gfxstream's
  `GuestVulkanOnly`): no GL texture, no copy. Frame pacing then beats stock on the phone and the
  tablet ([benchmarks](benchmarks.md#frame-pacing)). Two things change with it. gfxstream's post
  callback needs GL (registering it and every post read back through GL), so a `PostTicker`
  stands in: each renderer fence pokes it, and while they come it marks a new frame for the
  display store at most every 16 ms, and for 50 ms after the last, which covers the post the
  renderer's post worker makes after the composer's fence; a quiet guest costs nothing. And host
  frames are read only by the direct Vulkan readback, so emu chooses Vulkan-only only when the
  renderer build has it. `EMU_GUEST_EGL=emulation`, `EMU_GL_COMPOSITION`, `EMU_RENDERER_GL=1`
  and `EMU_READBACK=gl` keep GL, and with it they switch a guest on ANGLE to GL composition too
  (#2093; `EMU_VULKAN_COMPOSITION=1` composes with Vulkan anyway). Host screenshots matched the guest's `screencap` on every form factor, the stream ran
  40 fps at full tablet size during swipes (GL: 24–33), and the AutoMobile harness gave the same
  results under both on phone, tablet, foldable, watch, TV, car, XR headset and glasses.
- **A turned device: frames and touches follow the guest's display rotation, turned where it's
  cheapest, never when upright.** The panel never turns; a guest that rotates draws its turned
  layout sideways into the same scanout. Whether it rotates is the guest's call: with
  auto-rotate off, with a portrait-locked app (a phone's launcher) and when a phone is turned
  upside down (it refuses 180°, staying in landscape) the accelerometer turns and the display
  doesn't, and a device lying flat turns nothing. So emu turns frames and touches by the
  rotation the guest reports, not by the accelerometer: each rotation is logged at info, as
  `WindowManager: Display id=0 rotation changed to N` (API 36 and later) and as
  `ActivityTaskManager: Config changes=... mDisplayRotation=ROTATION_N` (API 33 and later), or
  `mRotation=ROTATION_N` in the same line where `mDisplayRotation` isn't (API 31 and 32; checked
  under simee on API 31, 33, 34 and 36, 2026-11-26; on API 33 with auto-rotate on (`simee rotate`) and off (`wm user-rotation`; `simee rotate` left the locked guest upright), `simee screenshot` matched `adb screencap` in each turn, console `rotation` reported it and a `simee tap` at a uiautomator element's center opened it), and emu asks the guest's `goldfish-logcat` for
  those two tags at info (`androidboot.logcat`, beside whatever `-logcat` asks for, which still
  sees only its own lines) and reads them off the logcat console as they arrive
  (`sim_core::rotation::guest_rotation`, only under those two tags, so an app logging the same
  words turns nothing; no polling and no adb). The reader runs inline on the console worker,
  before the spool that feeds `-logcat`'s output (a utility-priority thread that drops chunks
  when it falls behind), so a slow or verbose `-logcat` never loses a rotation line. It is
  still a log: a rotation reaches emu a few milliseconds after the guest relayouts, so a tap at
  bounds read from the turned layout and sent in that window maps with the old turn; a caller
  that rotates then taps should read `rotation` (the console, or `simee screen`) until it shows
  the new turn. `simee rotate` (the API's `rotate`, the desktop's Rotate) reads the guest's
  `dumpsys window displays` over adb before the turn (at most 1 s) and after it, for up to 3 s
  in all: it returns the
  rotation the guest turned to, or says why it stayed ("the guest stayed upright: the app in
  front (`<package>`) doesn't rotate", auto-rotate off, an app kept to landscape or portrait, or
  a turn upside down; `sim_core::window`), which the desktop shows in its status line. It stops
  after one read only when the guest can't turn: the app pins its orientation (portrait,
  landscape, nosensor, their reverses, locked), or auto-rotate is off and the app doesn't ask for
  the sensor over it (sensor, full sensor, sensor landscape and portrait do, as AOSP's
  `DisplayRotation.rotationForOrientation` reads them); any other state is read until it turns
  or the 3 s are over (so a locked guest whose app's orientation can't be read polls the full 3 s: with it unknown, the guest may still turn). It reads display 0, the `Display:` section whose `mDisplayId=0`, wherever the guest dumps it. The two tags add little log: on an API 36 phone (720x1280, 2026-11-26, this Mac at load 19 to 62), 4.3 KB in 17 lines from boot to boot complete, nothing in 2 minutes idle, and 11.4 KB in 50 lines over four rotations and five Settings launches (2 rotation lines each), against 1.9 MB in 10,385 lines that the guest logged under all tags in the same window (`adb logcat -d -s WindowManager:I ActivityTaskManager:I`; one run, not a benchmark). API 29 and 30 aren't followed: their filter
  goes through `qemu.cmdline`, at most 91 bytes, which the two tags would overflow, so emu
  leaves it as the user's and `rotation` says `unknown` there (frames and touches stay as the
  panel lies). Phones, tablets and foldables follow it; TVs, cars, watches and XR headsets and
  glasses never turn (`sim_core::rotation::turns`). A guest reset starts upright again. Screenshots,
  frames, the API's `screen`, `tap`, `swipe`, `touch`, `stylus` and the console's `touch` and
  `pen` are then all in one space, the guest's layout: what `adb screencap` and uiautomator's
  bounds are in, in every case above (the console's `rotation` says how far it is turned).
  Stock differs here: its window and its gRPC and `screenrecord` screenshots follow the
  accelerometer's coarse orientation, so with auto-rotate off or after a phone's 180° they show
  the guest's layout sideways while `adb screencap` doesn't (checked on 37.2.13). The readback is a renderer copy into host memory with no turn of its
  own, so the turn happens after it, once per frame, and only for readers that need it: the
  desktop sends `rotates` and gets frames as the panel lies with an `EMUO` record saying how far
  to turn them, and Rune turns the picture as it draws (a GPU transform; no CPU turn anywhere);
  screenshots and other stream clients get the frame turned upright, from a turned copy the
  store makes once per frame and shares (1.2–1.4 ms for 1080×2400, 1.6–1.9 ms for 2560×1600 on
  this Mac, 32-pixel tiles: `cargo test --release -p simee-core rotate_cost -- --ignored
  --nocapture`), which goes with the other buffers when nobody reads. Upright, readers get the
  capture itself and a full-size ring stream still reads straight into its slot; a unit test
  pins that no turned buffer is made. Touches on the display socket and the console's `touch`
  and `pen` are in the upright screen's (the guest layout's) pixels; emu maps each onto the panel pixel shown there
  (and a folded foldable's view origin), which is what the touch screen, fixed to the panel,
  reports. Stock's gRPC touches, by contrast, stay in panel pixels when turned (checked on
  37.2.13: a `sendTouch` at 300,900 on a turned phone reached the guest as panel 300,900).
- **Gboard's blank keyboard: the UI draws with Skia on Vulkan, as stock's does.** On MoltenVK
  Gboard's keyboard was one flat panel: its buffer came out fully transparent (guest `screencap`
  and host frame alike), on 3 of 3 boots; on KosmicKrisp it drew. emu ran every app's HWUI as
  Skia GL on ANGLE on the guest's Vulkan, and that stack on MoltenVK loses Gboard's drawing.
  Stock 37.2.13 with `-gpu host` drew it, but there the guest's GLES is the `emulation` encoder,
  not ANGLE, so it was not the same stack. Stock with `-feature GuestAngle` (emu's stack) draws it
  too, and its `/proc/bootconfig` showed why: on an API 36 image a `GuestAngle` guest gets
  `androidboot.debug.hwui.renderer=skiavk`, `androidboot.debug.renderengine.backend=skiavkthreaded`
  and `androidboot.hardware.angle_feature_overrides_disabled=exposeN*`, and the renderer runs with
  `VulkanVirtualQueue`, without which HWUI on Vulkan aborts every app (`VulkanManager::initialize`
  asserts its queue family has two queues). Only images that advertise `VulkanVirtualQueue` (API
  36 and newer) take that: API 34 and 35 map `ro.boot.debug.hwui.renderer` but not RenderEngine's
  backend (35 hard-codes `skiaglthreaded`), and on google-xr 34, which enables `GuestAngle` but
  not `VulkanVirtualQueue`, stock gives `hwui.renderer=skiagl` and the `exposeN*` overrides and
  leaves RenderEngine alone. emu now passes the same per image, so on API 36 and newer apps
  draw with Skia on Vulkan and only apps' own GLES goes through ANGLE (SurfaceFlinger's
  RenderEngine stays Skia GL, the image's default, where stock's is `skiavkthreaded`: see
  "Glasses Core's BGRA buffers abort SurfaceFlinger on Vulkan" below); API 35
  phones and Automotive (neither feature) keep Skia GL on ANGLE, and there the bug remains. API
  34 images without `GuestAngle` now take the GLES encoder, as stock does, since their own ANGLE
  draws a black screen on this host (#1290, docs/research/api34-moltenvk.md), and so do
  `ai-glasses` images, whose ANGLE can't draw the phone's decoded stream (#1519); before that, on an
  API 34 phone, Gboard's keyboard and the Settings search page behind it came out blank (one boot). In the recorded A/B on an API
  36 phone (consecutive boots at host load 5), the build before stayed blank on 2 of 2 boots and
  this one drew Gboard on 2 of 2 (`Pipeline=Skia (Vulkan)`), guest `screencap` and host
  screenshot alike. Launcher frame pacing didn't move: `scripts/android-jank.sh` on that
  1080×2400 phone, 3 runs per boot, janky frames median 0% before and after, p90 5 ms, emu 21% →
  22% of a core. A second pair ran while other work loaded the host to 21–37; both arms were
  janky (1–20%) at different loads, so it isn't compared.
- **Glasses Core's BGRA buffers abort SurfaceFlinger on Vulkan, so RenderEngine stays Skia GL (#1476).** With
  stock's `skiavkthreaded`, an API 37 phone's SurfaceFlinger aborted ("Failed to create a valid
  texture. [24,24] ... format:5", in `GaneshBackendTexture` from
  `mapExternalTextureBuffer`) as soon as Glasses Core streamed to paired glasses, and again
  after every restart. Format 5 is `AHARDWAREBUFFER_FORMAT_B8G8R8A8_UNORM`, an input buffer.
  Skia's Vulkan import has no BGRA entry, so it imports the buffer by its external format; the
  image's guest Vulkan driver (`vulkan.ranchu.so`) reports that as `AR24`
  (`format 44, externalFormat 0x34325241`) and then refuses `vkCreateImage` with it
  (`VK_ERROR_VALIDATION_FAILED_EXT`, in the guest: its fourcc table lacks `AR24`; current Mesa
  gfxstream has it). A probe that does Skia's import steps in the guest: BGRA by external
  format fails at `vkCreateImage`; BGRA as `VK_FORMAT_B8G8R8A8_UNORM`, and RGBA either way,
  import (2026-12-01). Nothing reaches the host, so the renderer can't fix it. The image's own
  default, `skiaglthreaded`, imports the buffer through ANGLE: with it set on the same phone,
  SurfaceFlinger ran through 2.5 minutes of streaming with no abort. HWUI stays on Vulkan (the
  Gboard fix above is HWUI's). Stock with `-feature GuestAngle` gives the same driver
  `skiavkthreaded` (not run with glasses); stock's default on macOS (no `GuestAngle`) keeps
  `skiaglthreaded`. Not every BGRA buffer takes the external-format path: a test app
  (a NativeActivity posting 24×24 format-5 `AHardwareBuffer`s, CPU- or GPU-usage, through
  `ASurfaceTransaction`) composited on the same API 37 phone under `skiavkthreaded`, client
  composition forced, with no abort (2026-12-01), so what sets Glasses Core's buffer apart is
  not yet known. SurfaceFlinger's frame cost on GL versus Vulkan is not yet measured.
- **vsock without intermediate copies.** adb (and every qemud pipe) rides vsock. Host bytes were
  copied into the connection's queue, out of it into a packet `Vec`, and then into the guest's
  buffer; now the adb forwarder hands its buffer over, the worker takes it over when nothing is
  queued, and packets are written straight from the queue into the guest's descriptors
  (`Chain::write_parts`). Host→guest through one pipe with the guest posting Linux's 4 KiB
  receive buffers (`cargo test --release -p simee-emu-vmm vsock_throughput -- --ignored`): median of 5,
  284 → 512 MiB/s on a 4-core Linux VM. Guest→host (`vsock_throughput_to_host`, 64 KiB
  packets) runs at about 4 GiB/s, so host→guest's limit is the guest's small receive buffers.
- **vsock backpressure: a stalled client stalls only itself.** One worker thread serves every
  pipe, and the adb forwarder used to `write_all` to its client on it, so an adb client that
  stopped reading (`kill -STOP`) froze sensors, GPS, the vehicle HAL and every other adb session
  once its socket filled. Now the worker advertises `fwd_cnt` only for bytes a pipe has
  delivered (`PipeHandler::backlog`), as Firecracker and Cloud Hypervisor do, and sends the
  credit update itself, because Linux guests never send CREDIT_REQUEST. The forwarder sends
  without waiting and queues the rest for a writer thread, at most the 256 KiB the guest was
  allowed. A guest that sends past its credit is reset, as Linux resets one. The other
  direction is bounded too: a client is read only while less than 1 MiB waits for the guest
  (`guest_took`). The stock emulator's vsock path buffers without limit both ways. Connections
  take turns for rx buffers (a ready queue rather than a scan per buffer), and tx waits while
  a queue's worth of replies waits for rx buffers, as vhost-vsock does. Medians of 10
  interleaved runs on a 4-core Linux VM, before → after: `vsock_throughput` 474 → 597 MiB/s,
  `vsock_throughput_to_host` 5.9 → 6.4 GiB/s (its guest now honors credit),
  `adb_throughput_to_guest` (TCP client → guest, end to end) 498 → 870 MiB/s,
  `adb_throughput_to_host` 1382 → 1433 MiB/s.
- **Renderer init and Metal's shader cache.** A cold renderer init is about 4.3 s of Metal shader
  compiles and a warm one under 0.1 s (`cargo run --release -p simee-emu-gfxstream --example
  renderer_caps -- -emu <lib64>`, which inits as an API 36 boot does: cold 4.31, 4.36, 4.39 s,
  warm 70 to 96 ms, M3 Max, 2026-11-26). `sample` of a cold init: the time is ANGLE's Metal
  backend compiling its built-in shader library (`DisplayMtl::getDefaultShadersLib`, waited on
  by the first context's `ProvokingVertexHelper`), which gfxstream sets up even without a GL
  backend (`EmulationGl::initDispatchers` → the EGL display ANGLE provides); the compositor's
  Vulkan pipelines through MoltenVK are the remaining ~0.9 s. Why it goes cold: Metal keeps its
  cache per bundle identifier, in `$DARWIN_USER_CACHE_DIR/<bundle id>/com.apple.metal/`, and a
  process without one (emu was one) uses the single cache under
  `$DARWIN_USER_CACHE_DIR/com.apple.metal/` that every unbundled process of the user shares:
  CLI tools, test binaries, every lane's emu. On this host that cache held 460 MB in 8 rotating
  shards and rotated several times a day; a fixed `emu` binary that had initialized warm went
  cold again within minutes (4.69 s and 1.01 s inits in 2 of 3 repeat boots of one binary that
  had just initialized warm, and 2 of 3 launches of the probe binary in another 10-minute
  window; [benchmarks](benchmarks.md#emulator-internals)). With its own cache, 4 of 4 such
  boots initialized in 0.33 to 0.36 s and reached `sys.boot_completed` in a median 7.8 s instead
  of 11.7 s (7 boots in all; a third interleaved round had the shared cache warm in its 3 before
  boots too, 7.8 s median, so the gain is the misses, which come and go with what else runs). Entries also seem tied to the executable's location: the first launch of the same
  binary copied or moved to a new directory was cold in 4 of 6 tries (3.86 to 5.42 s, then
  warm), while touching, re-signing, symlinking or another cwd kept it warm; what else keys
  them wasn't established. So `emu` now carries an `Info.plist`
  (`__TEXT,__info_plist`, `apps/emu/build.rs`) naming bundle `dev.simee.emu`: its shaders sit in
  a cache only emu writes (the renderer's init, guest shaders), every emu build and instance at
  one path shares it, and other processes can't rotate it out. And `emu -provision-renderer`
  (and `-provision`) end by initializing the renderer in two children, the probe's GL-backed
  init and an API 36 boot's own (`emu_vmm::warm_renderer`), so the first boot of a fresh install
  finds the cache warm (0.9 s for both when warm). Whether that pays on a fresh install isn't
  established yet: a fresh copy's boot-shaped init took 0.78, 1.00 and 0.78 s after
  `-provision-renderer` from its path, against 5.42, 0.83 and 0.73 s without (`-warm-renderer`
  timed, host load 180 to 210), a win in only one of three rounds; the quiet-host rerun is under
  "Not yet measured" in [benchmarks](benchmarks.md). Still cold
  once, sometimes: the first launch from a new path without provisioning there, and, not yet seen, likely the first after a macOS update
  (the cache's subdirectories look keyed by compiler and GPU: `32024`, `16777235_419`).
  KosmicKrisp wasn't measured.
  A renderer without GL (guests on ANGLE: google-xr 34, and API 35 and newer) doesn't need that library at all:
  nothing draws with the host's GLES, yet gfxstream opens ANGLE's display at init anyway
  and makes one context there (`EglOsEglDisplay`), and on Metal that context's
  `ProvokingVertexHelper` waits for ANGLE's whole built-in shader library. So emu runs the host
  ANGLE on SwiftShader whenever the renderer will run without GL (`emu_vmm::runs_without_gl`,
  which reads the renderer file's direct-readback symbols before it loads, since
  `ANGLE_DEFAULT_PLATFORM` must be set while the process is single-threaded), as it already did
  for an API 29 first boot; `ANGLE_DEFAULT_PLATFORM=metal` brings Metal back. ANGLE's display then
  takes about 30 ms and compiles no Metal shaders, and what a cold cache still costs is the
  compositor's MoltenVK pipelines (`CompositorVk::setUpGraphicsPipelines`, about 0.6 s of the
  rest, in `sample`). Cold, the boot-shaped init went from 4.59 to 1.54 s and an API 36
  phone's boot from 15.06 to 12.10 s; warm, both are unchanged (0.35 s, 7.45 s), as is frame
  pacing during swipes, and the guest still draws on MoltenVK. A cold boot still takes about
  4.6 s longer than a warm one, and only 1.2 s of that is the renderer's init. Numbers in
  [benchmarks](benchmarks.md#emulator-internals). Guests on the GLES encoder (API 31 to 33) keep
  ANGLE on Metal, since their GLES runs there, and so keep the cold 4 s.
- **Ring polling.** When its address-space-graphics ring is empty, `RingStream::readRaw` polls
  it with `ring_buffer_yield()` (`sched_yield`) 30 times per round for 8 rounds, then marks the
  ring as needing a notification and blocks until the guest pings (disassembly of the SDK's
  37.2.13 renderer; the counts are immediates). No renderer flag, feature, `stream_renderer_init`
  parameter or environment variable selects another wait. With the Vulkan-only renderer the
  polling is small: in `sample` of the API 36 phone during launcher swipes, 43 and 51 of about
  4,400 samples per thread were in `swtch_pri` (about 1% of a core) out of 30 to 45% for the
  whole process. The renderer links with a flat namespace, so an executable can supply its own
  `ring_buffer_yield()`; emu tried one that skips the system call for the first 256 calls of a
  streak, and it changed neither emu's CPU during `scripts/android-jank.sh` swipes (30 and 38%
  of a core with it, 28 and 38% without, one run on each of two boots per arm, host load 9 to
  22) nor what `sample` showed (51 samples in `swtch_pri`, now under emu's function), since
  most polling streaks run past the first episode's 240 calls. It was dropped: the renderer's internals would change for no
  measured gain. The SDK's 37.2.13 renderer lists no ring or wait feature either (its
  feature list in `emu -verbose`). Measured again on 2026-11-27 (`sample` during swipes, API 36
  phone): the render threads spend about 0.5% of a core yielding in `readRaw`, and they spend the
  rest of their waits blocked in `MessageChannelBase::beforeRead`. Polling less would mean
  changing `RingStream::readRaw` in gfxstream's source.
- **Launch to first guest instruction.** Most images ship a gzip `kernel-ranchu` (an API 37
  kernel is 16 MiB that inflates to about 40 MiB). It used to be read whole, inflated into a
  `Vec` with miniz_oxide and copied into guest RAM on every launch. QEMU, and so the stock
  emulator, inflates on every launch too, while Firecracker and crosvm take only raw images. Now
  the first launch inflates it in 1 MiB chunks straight into guest RAM with zlib-rs and writes
  the image to `~/Library/Caches/simee/kernel-<path>-<stamp>`, keyed by path, size, mtime,
  inode and the gzip trailer's CRC32 and ISIZE (one 8-byte `pread`, so a kernel rewritten in
  place with its mtime kept is a miss), through a temp file that is synced before the rename. A
  hit must be exactly ISIZE bytes long: a short entry would read as zeros past its end. Older
  versions of the same path, and temp files over a minute old (a launch killed mid-write), are
  removed. Later launches `pread` that file into guest RAM, as they do a raw `Image`. Medians of
  7 interleaved runs on an M3 Max under CI load (`cargo test --release -p simee-emu-vmm kernel_load --
  --ignored --nocapture`): 115 ms before (miniz_oxide), 71–76 ms to inflate with zlib-rs, 86–95
  ms on a miss (the synced cache write adds 15–20 ms), 3.5–3.9 ms on a hit. The gfxstream
  renderer's load and init (about 400 ms, `renderer_init_off_thread`) now starts on its own
  thread once the console port is bound and the boot files are found, and `run` waits for it
  just before it creates the GPU device; a launch that fails before that point waits for the
  init to finish before it exits, so the process never exits mid-dlopen. The thread stays
  parked afterwards, as the main thread did. Reading the 1.8 MiB ramdisk straight into guest RAM instead of through a `Vec` saved
  0.06 ms, so it was left as it was. `-verbose` prints the kernel source and time, how long the
  boot waited for the renderer, and when the vCPUs started relative to launch.
- **Quiet console.** The PL011 traps twice per byte, and a boot printed ~230 KB on it: 88% of
  all vCPU exits. Without `-show-kernel` the cmdline now adds `loglevel=3`: only emergencies,
  alerts and criticals print, and dmesg still has everything. Stock passes `console=0` then and
  prints nothing. Measured with `EMU_EXIT_PROFILE` (`scripts/farm-bench-android.sh`, details in
  docs/farm-android.md): exits to boot_completed 516k → 77–109k, idle 4.5k → 122–154 exits/s.
- **goldfish-logcat.** `init.ranchu.rc` runs `logcat -f /dev/hvc1` all the time. hvc1 had no
  backend, so logcat restarted every ~5 s. The virtio-console's third port (unnamed, so a console
  port, which makes it hvc1) now backs it. Its output is discarded with filter `*:S` unless
  `-logcat TAGS` or `-logcat-output FILE` is given (through a bounded queue that drops rather
  than stall the console worker; FILE rolls over at 4 MiB). Before an exit, emu waits up to
  500 ms for that queue's writer thread; for a regular FILE the exit writes the queue itself: it
  stops the writer thread taking new chunks, waits for the one chunk it may be in (even one
  preempted mid-write), then writes the rest, so a utility-priority thread that gets no turn on a
  loaded host doesn't lose the last lines (#1592, #1674). That drain has no time bound: a FILE on
  a filesystem that stops answering holds the exit up. It never does that for stdout or a FIFO,
  where a reader that stopped would leave the exit stuck. sim-android starts emu with
  `-logcat '*:I' -logcat-output <avd>/simee/logcat.txt`, which `logs` answers from when adb can't
  read the device.
- **Giving guest memory back to the host.** `GuestRam::discard` uses `hv_vm_unmap`, then
  `mmap(MAP_FIXED)`, then `hv_vm_map` on whole 16 KiB pages. It is the only method measured that
  both lowers `phys_footprint` and reads back as zeroes. Measured with a VM in a test (64 MiB,
  half written by the host, half by the guest; Apple M3 Max, macOS 26.6.2, 2026-11-24; run each
  with `cargo test -p simee-emu-hvf --test discard_probe -- --ignored --nocapture --exact <name>`):

  | Method | Footprint | Guest reads after | Host reads after | Host and guest share pages after |
  |---|---|---|---|---|
  | `madvise(MADV_DONTNEED)` | 66.1 → 66.1 MiB | old data | old data | yes |
  | `madvise(MADV_FREE)` | 66.1 → 66.1 MiB | old data | old data | yes |
  | `madvise(MADV_FREE_REUSABLE)` | 66.1 → 34.1 MiB | old data | old data | yes |
  | `mmap(MAP_FIXED)` alone | 66.1 → 34.1 MiB | old data | zeroes | **no** |
  | `hv_vm_unmap` + `mmap(MAP_FIXED)` + `hv_vm_map` | 66.1 → 2.0 MiB | zeroes | zeroes | yes |

  - The shipped method costs 30–80 µs per MiB and 0.6–1.9 ms for 32 MiB (`guest_ram_discard_in_a_vm`).
  - A page that both the host and the guest touched counts twice in `phys_footprint`: the host
    reading the guest-written half raised it from 66 to 98 MiB, with nothing discarded.
  - The goldfish address space's clearing thread now discards freed runs of 1 MiB or more. In a
    model of the device (no guest), freeing 64 MiB of buffers left 64 MiB resident before this
    change and 0 MiB after (`cargo test -p simee-emu-vmm --lib clear_cost -- --ignored --nocapture`).
    Not yet measured with real gralloc traffic.
  - A virtio-balloon or free-page reporting would have to use the same unmap and remap path.
    `madvise` alone either keeps the old data or doesn't lower the footprint of pages the guest
    touched.

- **Thread QoS.** A thread doesn't inherit its spawner's QoS class on Darwin, so emu sets one on
  each thread: user-initiated on vCPUs and device workers, utility on housekeeping (signal
  handling, adb announcements, the logcat writer, the address-space clearer). Lowering works as
  documented: utility threads run at priority 20. Raising doesn't always: launched from an agent's
  shell on this Mac (M3 Max, macOS 26.6.2, 2026-11-24), threads set to user-interactive,
  user-initiated and default all ran at priority 31 (`ps -M`), so the process's QoS ceiling was
  default there. Whether vCPUs reach a higher tier when emu is started from Terminal or a
  launchd job, and whether that changes boot or settle time, is not yet measured.
  Since #1641 emu takes the foreground application role, so the classes hold (vCPUs 47, device
  workers 37).

- **The renderer's threads (#1645).** gfxstream creates its own threads (the render thread per
  guest connection, the thread pool, the sync and post threads) and never calls back into emu on
  most of them, so they ran at the default class (priority 31), level with a host compile. Under
  load the guest's frame work waits on them: each frame makes several guest-to-renderer round
  trips. emu now installs a pthread introspection hook before any thread starts
  (`emu_hvf::host::class_new_threads`): every thread starting without a class makes itself
  user-initiated (37) as its first act, which needs no privilege. emu's threads that set a
  class afterwards keep it (those that never set one, such as the console, gRPC, golden and adb
  pipe threads, move from 31 to 37 too); the vCPUs stay above at 47. `SIMEE_EMU_RENDER_QOS=0` turns it
  off. Smoke A/B (not publishable: the host never passed the quiet gate; M3 Max, 2026-12-05; one
  API 36 google_apis phone, release emu, `-no-window`; 24 busy loops from the lane on top of
  other lanes' load; arms interleaved ABBA, each a fresh boot): under load, cold Settings launch
  medians 322, 273, 354 ms on vs 387, 582, 1153 ms off; `scripts/android-jank.sh` janky frames
  73, 28, 42, 20, 38% on (load 12-59) vs 41, 44, 50, 31, 68% off (load 13-142), medians 38 vs
  44%. The vCPUs don't starve: `sample` during the swipes shows 1475 and 1937 vCPU samples in
  `hv_trap` on vs 2333 and 3464 off. Quiet (load 6-12): jank 0-2% and launch 110-137 ms on, 0-6%
  and 121-159 ms off, so no cost there. The janky-frame spread under load is wider than the
  difference; the launch result is the clearer one.

- **GPU state across guest resets.** The renderer is process-wide and outlives each boot, but a
  reset left the guest's virtio-gpu contexts and resources in it. An orderly `adb reboot` hid
  that, since the guest's processes close their contexts on the way down. A hard reset (a kernel
  panic, a watchdog, `echo b > /proc/sysrq-trigger`) didn't: the next boot's contexts of the same
  ids failed (`Failed to create process resource for puid 1`), SurfaceFlinger never started and
  the boot never completed. Now a reset removes the guest's blob mappings at once and releases
  its resources and contexts when the device next activates, on the GPU worker before the
  guest's first command. Released at the reset instead, a shutdown destroyed contexts just
  before exit: the renderer's cleanup thread was then still destroying their Vulkan instances
  while `exit` ran its static destructors, and one stop in four ended in SIGSEGV. The deferred
  release costs nothing measurable (`-verbose` prints it): a hard reset of a 720×1280 phone
  leaves 50 resources and 14 contexts, released in under 1 ms, and after an `adb reboot` the
  guest has already given back everything (0 and 0). A reset first gives the fences the guest
  still waits on up to 100 ms to signal (none were pending in either kind of reset), and fences
  signaled after the device stopped reach no one. The renderer gets the device's fence ids, from
  a counter that never restarts, not the guest's, which start again at 1 each boot: a fence of
  the last boot that the renderer signals after the next one started (fence 4000 on context 1,
  ring 0) is known by its id and completes nothing, where with the guest's ids it would have
  completed the new boot's requests up to 4000 before their work was done. Between a reset and
  the next boot's first post, host screenshots and streams show black instead of the last boot's
  final frame; a Vulkan-only renderer's post notices are held until the renderer posts a buffer
  of the new boot (a color buffer's handle can be the guest's resource id, which every boot
  allocates alike, so creation of that id counts too), and a notice already under way when the
  hold is set finishes before the screen goes black. Before, once the new boot signaled fences,
  screenshots failed (`Failed to read from ColorBuffer:3, not found`) until its first post. An
  earlier measurement had `adb reboot` 0.3 s slower with this change; that was the benchmark: its
  all-black test (0.3 s a screenshot) ran on every poll of the black screen, and it timed
  `sys.boot_completed` only after the first frame. Numbers in
  [benchmarks](benchmarks.md#emulator-internals).

- **The balloon on stock images (#914).** With `-balloon`, an API 36 google_apis image
  (BE2A.250530.026.F3) boots with the device present and no driver: the guest lists it as
  `virtio:d00000005v554D4551` with no driver bound, and `virtio_balloon.ko` sits in
  `/system_dlkm/lib/modules` with `alias virtio:d00000005v* virtio_balloon` in that directory's
  `modules.alias`. The device id and features are right; nothing loads the module:
  - First stage loads the ramdisk's `modules.load` (virtio_mmio, blk, console, rng, pci, vsock;
    no balloon). The vendor's `dlkm_loader` (Cuttlefish's, started from `init.ranchu.rc` at
    early-init) loads `/vendor/lib/modules/modules.load` (51 modules, no balloon), and
    `/system_dlkm/lib/modules/modules.load` is empty. The ranchu rc's only other `modprobe` is
    for `zram.ko`.
  - ueventd's modalias loading is off: neither `/system/etc/ueventd.rc` nor the vendor's has
    `modalias_handling`. It would only search `/vendor` and `/odm` anyway.
  - The stock emulator never gets this far: its board has no balloon, so no image lists the
    module. A device or device tree change can't make the guest load it.
  So `sim-android`'s `memory` (the API's and MCP's `memory`) loads it. When emu's console says
  `waiting` and the guest has booted, it runs `modprobe -d /system_dlkm/lib/modules
  virtio_balloon` over adb as root (`sim_core::memory::LOAD_DRIVER`; adbd's uid 0 or `su 0`), then
  waits up to 3 s for the device to start. A guest with no `su` (google_play images, user builds)
  or no module reports `balloon: no_driver` instead of waiting for good. emu's console `memory`
  (`adb emu memory`) keeps saying `waiting` until something loads the driver.
- **Balloon statistics.** Linux queues its first statistics buffer and kicks the stats queue in
  `virtballoon_probe`, before DRIVER_OK. The mmio transport ignores notifies until DRIVER_OK, so
  the device never held a buffer to return and `guest_*` stayed `-` for good. The balloon now
  serves every queue's pending buffers when it activates (QEMU re-polls the stats queue on
  DRIVER_OK the same way). Checked on a lane AVD of the same image, 2026-11-29: `memory` went
  `active` with no manual step, and its `guest` totals matched `/proc/meminfo` read right after.
  `MemTotal` matched exactly (2,022,008 kB). On a guest still settling, `MemFree` and
  `MemAvailable` were within 0.5% on two of three calls 5 s apart and within 18% and 4% on the
  third, where free memory moved between the two reads.

- **Where an idle emu's memory goes (#997).** `ps` and `phys_footprint` said about 4 GB for a
  2 GB guest. About half of that is guest RAM counted twice. Measured on a throwaway API 36
  `google_apis` AVD (720x1280, 2048 MB), each emulator about 160 s after `sys.boot_completed`,
  one run each, Apple M3 Max, macOS 26.6.2, stock emulator 37.2.13, 2026-11-30. The host was
  busy (1-minute load about 6, other lanes' emulators running; `scripts/bench/quiet.sh check`
  failed), so these numbers can't be published and aren't in `docs/benchmarks.md`. Commands:
  `emu -avd <avd> -port <p> -memory 2048 -no-audio [-balloon] [-gpu lavapipe]` and
  `emulator -avd <avd> -port <p> -no-window -memory 2048 -no-audio -no-snapshot [-gpu host]`,
  then `footprint <pid>`, `vmmap --summary <pid>` and `vmmap <pid>`. Guest RAM is the
  `shared memory` regions of the guest RAM mapping (from `0x300000000`, 128 MiB each in `vmmap`;
  `footprint` files the same pages under `untagged (VM_ALLOCATE)`). Graphics is
  `IOAccelerator (graphics)` plus `Owned physical footprint (unmapped) (graphics)`, and heap is
  the `MALLOC_*` rows. In MB, from `footprint`'s dirty column, which counts each page once:

  | | emu (default: host GPU) | emu `-gpu lavapipe` | stock `-no-window` (picks lavapipe + SwANGLE) | stock `-no-window -gpu host` |
  |---|---|---|---|---|
  | Guest RAM resident | 1750 | 1708 | 2273 (of 2560) | 1940 (of 2560) |
  | Graphics (Metal, IOAccelerator) | 214 | 0 | 0 | 73 |
  | Heap (`MALLOC_*`) | 55 | 362 | 552 | 329 |
  | The rest (page tables, stacks, `__DATA`, other) | 23 | 40 | 35 | 26 |
  | `footprint` total | **2042** | 2110 | 2860 | 2368 |
  | `ps` RSS | 3907 | 4266 | 5493 | 4894 |
  | `phys_footprint` | 4078 | 4146 | 5421 | 4916 |

  - `ps` RSS and `phys_footprint` count twice any guest page that both the host and the guest
    have touched, once for each mapping. The discard table above found this in a test.
    `phys_footprint` is also Activity Monitor's Memory and `devices_usage`'s `footprint_bytes`;
    `memory`'s `host_rss_bytes` is the RSS. On a running guest that is most of guest RAM, since
    every disk read reaches guest page cache through the host's mapping. Checked on a live
    device: inflating the balloon by 1 GiB released 520 MB (`released_bytes`). `footprint`'s
    total fell 403 MB, while `phys_footprint` fell 800 MB and RSS 838 MB. Stock's QEMU is
    counted the same way. So the RSS comparisons in `docs/benchmarks.md` are like for like, but
    both emulators' figures include their resident guest RAM twice. The second count is
    bookkeeping, not memory the host holds: in a VM in a test, 1 GiB of guest RAM the host
    wrote raised RSS, `phys_footprint` and the host's anonymous pages (`vm_stat`) by 1 GiB each;
    the guest then writing a word in every 4 KiB page raised RSS and `phys_footprint` by another
    1 GiB, and the host's anonymous pages moved by −56, −146 and +116 MiB in three runs (other
    processes' noise, no growth; M3 Max, macOS 26.6, 2026-11-30, host load above 200;
    `cargo test --release -p simee-emu-hvf --test discard_probe -- --ignored --nocapture --exact
    probe_double_count_host_and_guest_touched`).
  - The stock emulator gives an API 36 guest 2560 MB whatever `-memory` says ("Increasing RAM
    size to 2560MB"; `MemTotal` 2,531,868 kB against emu's 2,022,008 kB), so its guest RAM row
    is larger by design. Without a window, stock picks software rendering (lavapipe and
    SwANGLE). That mode's 552 MB of heap is most of what stock uses beyond emu's default mode.
  - With no window, emu's host-GPU renderer holds 214 MB of Metal memory (stock with
    `-gpu host`: 73 MB). Software rendering costs more in heap (362 MB with lavapipe), so the
    host GPU stays the lighter mode. macOS hosts refuse `-gpu swiftshader`, and `-gpu off` draws
    nothing, so neither works for a device someone has to see. Not yet measured: what fills the
    140 MB of Metal memory emu has beyond stock (color buffers, the display server's readback,
    MoltenVK's heaps).
  - Not in the process: the frame ring (shared memory `/simee-<pid>-<n>`, or `<avd>/simee/frames-*.ring`) is mapped only while a
    client asks for it (none did in these runs). Disks are read and written with `preadv` and
    `pwritev`, so their cache is the host's file cache, not emu's footprint.
  - `-balloon` at idle: 2183 MB in total before the driver loaded (guest RAM 1875 MB, on a
    different boot). Inflating to 1 GiB released only 520 MB. The guest gives back 4 KiB pages,
    and a 16 KiB host page goes back only once all four of its frames are in the balloon.
    After deflating, `footprint` read 1718 MB (guest RAM 1413 MB), 465 MB under the first
    reading: the guest dropped page cache to fill the balloon and hasn't read it back yet.
  - `reported_bytes` stays 0 on a settled guest because Linux has nothing to report. The queue
    is served: the reporting queue is served on every notify (`virtio/balloon.rs`,
    `Role::Report`), and the console and API pass the count through unchanged. This kernel
    (6.6, 4 KiB pages) reports only free blocks of `pageblock_order` (`/proc/pagetypeinfo`:
    "Page block order: 10", 4 MiB). `page_reporting_process_zone` reports nothing while a
    zone's free memory is under its low watermark plus 32 such blocks (128 MiB). A settled
    Android guest keeps its RAM in page cache: `MemFree` was 134 MB at idle, under that line,
    and lower still while the balloon held memory. Deflating 1 GiB brought free memory to
    971 MB, and `reported_bytes` rose to 172 MB within 30 s.
  - So loading the driver (`sim_core::memory::LOAD_DRIVER`) now also sets the reporting order
    to the host's 16 KiB page (`page_reporting_order` 2 on a 4 KiB-page guest, 0 on a 16 KiB
    one; the knob is read at each reporting pass). The margin above the low watermark falls from
    128 MiB to 512 KiB, so a settled guest's free memory goes back to the host. Measured on a
    throwaway API 36 `google_apis` phone (1080x2424, 2048 MB, `-balloon -no-window -no-audio`),
    the release emu at 292575ed, M3 Max, macOS 26.6, 2026-11-30, one boot, host load 50 to 110
    with other lanes' devices and CI (`scripts/bench/quiet.sh check` failed, so not in
    `docs/benchmarks.md`). In MB; `footprint` is its dirty total (each page once), guest RAM is
    `guest_ram_resident`, graphics is `IOAccelerator` plus unmapped graphics:

    | When | `ps` RSS | `footprint` | Guest RAM | Graphics | Heap | `reported` | Guest `MemFree` / `Cached` / swap used |
    |---|---|---|---|---|---|---|---|
    | 2 min after boot, driver loaded by `memory` | 4050 | 2228 | 2048 | 284 | 61 | 0 | 145 / 758 / 585 |
    | 6 apps open (Settings, Chrome, Maps, YouTube, Photos, Calendar) | 4093 | 2438 | 2048 | 462 | 80 | 0 | 135 / 655 / 821 |
    | Those apps force-stopped, 20 s later | 4092 | 2352 | 2048 | 375 | 81 | 0 | 153 / 744 / 646 |
    | 2.5 min later, order 10 (the default) | 4093 | 2346 | 2048 | 367 | 82 | 0 | 152 / 769 / 696 |
    | 45 s after setting order 2 | 3911 | 2259 | 1953 | 367 | 82 | 109 | 213 / 770 / 736 |
    | 2 min later, order 2 | 3967 | 2308 | 1981 | 390 | 83 | 143 | 169 / 798 / 725 |
    | 2 min after setting order 10 again | 3864 | 2244 | 1942 | 390 | 83 | 240 | 167 / 812 / 724 |

    - Every page of guest RAM was resident 2 minutes after boot: the guest was already swapping
      to zram (a 1080x2424 phone in 2 GB), so free memory sat near the watermark. Order 2 gave
      back about 100 MB of it (about 4% of the single-counted figure), and the guest takes
      pages back as it needs them (1953 to 1981 MB in 2 minutes). The 97 MB reported after
      returning to order 10 came in the first minute; it then held at 240 MB for 80 s, so a pass
      already running probably finished at order 2.
    - With the new load command, on a second boot of the same AVD: the knob read 2 after
      `memory` loaded the driver, and 396 MB had been reported and given back 90 s later, while
      the AutoMobile harness drove the device.
    - Idle emu CPU was the same either way: 7.6 s of CPU in 2 minutes at order 2, 7.4 s at
      order 10 (`ps -o time`, a loaded host).
    - RSS counts guest RAM twice and leaves out the renderer's unmapped graphics memory: RSS
      minus guest RAM was 226 to 393 MB under `footprint`, which is the unmapped graphics (150 to
      315 MB) plus 73 to 78 MB in every row. No other host buffer holds the gap. Graphics is what moves
      with apps: 284 MB idle, 462 MB with six apps open, 367 to 390 MB once they closed. At this
      screen size it is larger than at 720x1280 (214 MB above).
  - For farm density, an idle emu device here takes about 2.0 GB, and stock takes 2.4 to
    2.9 GB. Admission seeds Android at 2.8 GB and then moves toward the `footprint_bytes` of
    the idle devices it sees, about 4 GB here, so it would admit fewer devices than the host
    can hold. A figure that counts each page once needs the guest RAM's resident size. emu
    takes it with `mincore` over its own mapping (#1004) and reports it as
    `guest_ram_resident` in `memory` (and alone in `memory resident`, which skips the balloon's
    statistics wait). `devices_usage` reads it for each `emu` row and subtracts it from
    `footprint_bytes` (`sim_core::memory::single_count`), so admission's estimate counts each
    device once, about 2.3 GB here instead of 4.1. It is the second count of the resident guest
    pages, so it can sit a little above `footprint`'s own 2.0 GB. A process outside emu would
    need the region walk that `vmmap` does. Not yet checked on a host: boot devices until memory
    pressure and compare the admitted count with what the host holds.

- **CPU profiling in the guest (simpleperf, #745).** The software clock events sample as they do
  on stock; hardware events work on neither. Both emulators ran the same commands on two fresh
  AVDs of the API 36 `google_apis` arm64 image (M3 Max, macOS 26.6.2, stock emulator 37.2.13,
  2026-11-29, 1-minute host load about 11), with a debuggable Compose app scrolled by
  `adb shell input swipe`:

  | Command (`adb shell simpleperf ...`) | emu | stock |
  |---|---|---|
  | `record --app <pkg>` (default event `cpu-cycles`) | `Event type 'cpu-cycles' is not supported` | the same |
  | `list hw` | empty | empty |
  | `record --app <pkg> -e cpu-clock -f 1000 -g --duration 6`, app scrolling | 1,526 samples | 1,917 samples |
  | the same, app idle on its first screen (`--duration 8`) | 0 samples | 0 samples |
  | `record -e cpu-clock -f 1000 -p <busy loop> --duration 3` (root) | 3,009, 3,007 | 3,007, 3,005 |
  | `record -e task-clock`, the same loop | 3,011, 3,008 | 3,005, 2,994 |
  | `record -a -e cpu-clock -f 1000 --duration 3` (4 vCPUs, mostly idle) | 11,818, 11,064 | 12,032, 12,033 |

  - `Samples recorded: 0` means the app used no CPU while recording: an idle Compose screen draws
    nothing, and its process's `utime` and `stime` didn't move over 3 s. Sample counts follow how
    long the app runs, so the scrolling rows differ by run, not by emulator. Under a 1-minute host
    load near 60 both emulators got about a third of the 1 kHz rate for a busy loop (emu 1,168,
    stock 971 in 3 s).
  - `cpu-cycles` needs the guest's armv8 PMU driver, which binds only when `ID_AA64DFR0_EL1.PMUVer`
    is non-zero. Hypervisor.framework's default vCPU reports `PMUVer` 0
    (`hv_vcpu_config_get_feature_reg` gives `ID_AA64DFR0_EL1` = `0x10305006`). Stock's device
    tree has a `pmu` node (`arm,armv8-pmuv3`, PPI 7) and its kernel has `CONFIG_ARM_PMUV3=y`, but
    the driver never binds: `/sys/bus/platform/devices/pmu` has no `driver`, and
    `/sys/bus/event_source/devices` lists no `armv8_pmuv3`. emu's board has no `pmu` node; adding
    one would change nothing while `PMUVer` is 0.
  - The framework emulates a PMU only for a VM with EL2 enabled (`hv_vm_config_set_el2_enabled`,
    macOS 15 and later; this M3 Max's `hv_vm_config_get_el2_supported` says yes). With EL2
    disabled, as both emulators run, PMU registers trap to the VMM, and emu reads them as zero and
    ignores writes. Running guests at EL2 changes the boot contract and puts the guest kernel
    under nested virtualization. Its cost, and whether the emulated counters raise the overflow
    interrupts sampling needs, are not yet measured.
  - Profile apps with `-e cpu-clock` (or `task-clock`) on both emulators. Perfetto's `linux.perf`
    callstack sampling needs the same: a `SW_CPU_CLOCK` timebase, not a hardware counter.

## Whole-system profiler (in progress, #186)

emu can sample its vCPUs from outside the guest: PC, exception level and a frame-pointer stack
walked through the guest's own page tables, symbolized against the kernel's kallsyms and the
native libraries' ELF symbols, out as folded stacks (flame graphs) and a Perfetto trace of
`PerfSample` packets. Nothing runs in the guest, and the guest needs no PMU. The pure core is in
(`emu_vmm::profile`: the stage-1 walk, the unwinder and the sampler's schedule;
`sim_core::profile`: symbols and output). The Hypervisor.framework sampler, a `profile_vm`
method and its measured overhead are not done yet. Design, options compared and limits:
[research/vm-profiler.md](research/vm-profiler.md).

## Development

```bash
cargo c && cargo lint && cargo t    # check, clippy -D warnings, tests (no hypervisor needed)
make run AVD=<name>                 # boot with the console on stdout
cd desktop && cargo test            # headless Rune view tests
```
