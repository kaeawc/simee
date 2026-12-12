# Installing simee

Each [release](https://github.com/auto-mobile-oss/simee/releases) carries the command-line tools and the
desktop window for every host it supports. Every file has a `.sha256` beside it
(`shasum -a 256 -c <file>.sha256` checks it).

## The install line

One command per host installs the command line (`simee`, `emu`) for your user, with no sudo,
administrator, Gatekeeper or SmartScreen step:

```sh
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh    # macOS (Apple silicon), Linux x86_64 and arm64
```

```powershell
irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex           # Windows x86_64 (Android only)
```

Releases after v0.5.1 carry both scripts. Each one:

1. picks this host's archive and refuses a host with no build, saying why (Intel Macs:
   [#242](https://github.com/auto-mobile-oss/simee/issues/242); Windows on arm64:
   [#3671](https://github.com/auto-mobile-oss/simee/issues/3671); Linux with musl libc);
2. downloads it and its `.sha256` and stops before unpacking anything when they don't match;
3. installs into `~/.simee/bin` (macOS, Linux) or `%LOCALAPPDATA%\Programs\simee` (Windows, the
   MSI's folder: it refuses to overwrite an MSI install);
4. adds that folder to `PATH`: a line sourcing `~/.simee/bin/simee-env.sh` in `~/.profile`, and in
   `~/.bashrc` and `~/.zshrc` when you use or have them (fish: `conf.d/simee.fish`); on Windows,
   the user `PATH` in the registry. Open a new terminal to pick it up;
5. runs `simee setup`, which asks before it downloads anything, accepts a license or needs sudo.
   The script does none of those itself. A release without `setup` yet prints the next step instead.

On macOS curl sets no quarantine attribute, so the ad-hoc signed `emu` runs with no Open Anyway;
the script also clears one an archive carried and checks `emu` has the hypervisor entitlement.

| Option | `install.sh` | `install.ps1` |
| --- | --- | --- |
| Install only, no `simee setup` | `--no-setup` | `-NoSetup` |
| Leave `PATH` and the shell's files alone | `--no-modify-path` | `-NoModifyPath` |
| Another folder | `--prefix DIR` | `-Prefix DIR` |
| A given release | `--version 0.5.2` or `SIMEE_VERSION=0.5.2` | `-Version 0.5.2` or `$env:SIMEE_VERSION` |

Options reach a piped script like this:

```sh
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh -s -- --no-setup
```

```powershell
& ([scriptblock]::Create((irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1))) -NoSetup
```

To read a script before running it, download it and its `.sha256` from the
[release](https://github.com/auto-mobile-oss/simee/releases), check it, then run it (`sh install.sh`,
`powershell -ExecutionPolicy Bypass -File install.ps1`). To uninstall, delete the folder and the
line the script added to your shell's files (or the entry in the user `PATH`). Install one way per
host: the install line, Homebrew and Scoop each put their own `simee` on `PATH`. Every release
runs both scripts on fresh macOS, Linux x86_64 and arm64, and Windows runners before it publishes
(release.yml's `install` job), and a `.sha256` with one digit changed must make them fail.

## Packages and downloads

`simee ui` opens the desktop window. If the install didn't include it, `simee ui` asks, then
downloads the release's desktop archive (`simee ui --yes` skips the question). Scoop's zip carries
the desktop, so it also gets a "simee" Start menu entry:

```sh
brew install kaeawc/tap/simee && simee ui     # macOS (Apple silicon), Linux x86_64
scoop install simee && simee ui               # Windows
```

| Host | Install (command line `simee`, `emu`; the desktop where the package has it) | Other downloads |
| --- | --- | --- |
| macOS, Apple silicon | `brew install kaeawc/tap/simee` | `simee-v<version>-aarch64-apple-darwin.tar.gz` (command line), `simee-v<version>-aarch64-apple-darwin.dmg` (desktop), or `brew install --cask kaeawc/tap/simee-desktop` for the app in `/Applications` |
| macOS, Intel | `simee-v<version>-x86_64-apple-darwin.tar.gz` | `simee-v<version>-x86_64-apple-darwin.dmg` (desktop) |
| Linux x86_64 | `brew install kaeawc/tap/simee` | `simee-v<version>-x86_64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `brew install kaeawc/tap/simee` (the desktop: `simee ui` downloads it) | `simee-v<version>-aarch64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-aarch64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 (Android only) | `scoop install simee` (and a "simee" Start menu entry) | `simee-v<version>-x86_64-pc-windows-msvc.zip`, or `simee-v<version>-x86_64-pc-windows-msvc.msi` |

`simee ui` looks for the desktop beside the CLI first (where a package that includes it puts it), then in
`/Applications` and `~/Applications` on macOS. The `simee-desktop-v<version>-<target>` archives
(`.tar.gz`, `.zip` on Windows) hold the desktop alone, at the archive's root: `simee.app` on
macOS, `simee-desktop` on Linux, `simee-desktop.exe` on Windows; you rarely need them by hand.

## From source

```sh
rustup update stable          # cargo install ignores rust-toolchain.toml; the workspace needs Rust 1.99 or newer
cargo install --locked simee simee-emu                                    # from crates.io
cargo install --locked --git https://github.com/auto-mobile-oss/simee simee simee-emu   # or from main
```

This installs the command line (`simee`, `emu`); `simee ui` then offers to download the desktop.
Each host needs a C toolchain first:

- macOS: the Xcode command line tools (`xcode-select --install`).
- Linux: a C and C++ compiler (Debian and Ubuntu: `build-essential`).
- Windows: the MSVC build tools (Visual Studio Build Tools, "Desktop development with C++").
  aws-lc's assembly comes prebuilt, so NASM, CMake, clang and Perl aren't needed.

## macOS: the disk image

Open the `.dmg` and drag `simee` onto the Applications folder beside it.

Releases are not yet signed with an Apple Developer ID or notarized, so the first launch is
blocked. On macOS 15 and later:

1. Open `simee` from Applications. macOS says it can't verify the developer; choose **Done**.
2. Open **System Settings → Privacy & Security**, scroll to Security, and choose **Open Anyway**
   beside the message about `simee`. Confirm with your password.
3. Open `simee` again and choose **Open**. macOS remembers the choice.

macOS 14 and earlier also accept Control-click → **Open** in Finder. A Homebrew cask install skips
none of this while the app is unsigned; the formula's copy (`brew install kaeawc/tap/simee`, opened
with `simee ui`) is not quarantined, so it opens without asking. The command-line `emu` from a tarball can need the same
Open Anyway the first time it runs (it is ad-hoc signed with the hypervisor entitlement), or
`xattr -d com.apple.quarantine emu` on the extracted file. [The install line](#the-install-line)
downloads with curl, which sets no quarantine, so its `emu` needs neither.

## Windows: the installer

The `.msi` installs for the current user only, with no administrator prompt, into
`%LOCALAPPDATA%\Programs\simee`: `simee.exe`, `emu.exe`, `emulator\emu.exe` and
`simee-desktop.exe`. It adds that folder to your user `PATH` (open a new terminal to pick it up)
and a **simee** entry to the Start menu, which opens the desktop. A newer `.msi` replaces the
installed version; **Settings → Apps → Installed apps → simee → Uninstall** removes it, its
Start menu entry and its `PATH` entry. Uninstalling (the MSI or `scoop uninstall simee`) leaves
`%LOCALAPPDATA%\simee`, simee's state folder (your devices' records, recordings, the desktop's
settings): delete it by hand to remove everything. CI installs, opens and uninstalls each release
both ways on a fresh Windows runner ([development.md](development.md#developing-on-windows)).

The installer and the programs are not yet code-signed, so SmartScreen stops the first run with
"Windows protected your PC": choose **More info**, then **Run anyway**. The same applies to
`simee-desktop.exe` from a zip a browser downloaded. [`install.ps1`](#the-install-line) downloads
through PowerShell and clears the Mark of the Web from what it installs, so its `simee.exe` and
`emu.exe` start without asking.

Scoop installs the same programs from the zip; don't install both ways, or two `simee` folders
end up on `PATH`.

## Linux: Android in software mode

On Linux, `emu` runs x86_64 Android images: in QEMU on KVM where `/dev/kvm` is usable, in QEMU's
software translation (TCG) where it isn't. arm64 AVDs are refused in software mode, and
`emu -provision` picks `x86_64` on its own there. This needs **QEMU 11.1 or newer** as
`qemu-system-x86_64`. Distro packages are older (6.2 panics this guest), so build one with the
script in the simee source tree: it downloads the pinned release (SHA-256 checked), applies
simee's patches and prints the binary's path.

```sh
sudo apt install build-essential ninja-build python3-venv python3-tomli pkg-config \
  libglib2.0-dev libpixman-1-dev libslirp-dev          # Debian and Ubuntu
git clone https://github.com/auto-mobile-oss/simee && cd simee
export EMU_QEMU=$(scripts/qemu-build.sh)               # cached under ~/.cache/simee/qemu
emu -accel-check                                       # says which QEMU runs the guest, and on what
emu -provision 36 -tag google_apis                     # platform-tools, the x86_64 image, the renderer
simee create Pixel --platform android --system-image 36
simee boot Pixel --timeout 900                         # TCG boots take minutes; the default wait is 120 s
adb -s emulator-5554 shell
```

Without a QEMU that is new enough, `emu -avd` and `emu -accel-check` stop with a message that
names this build script, or that says which QEMU it found and that 11.1 is the minimum. TCG is
slow (a boot to `sys.boot_completed` took 168 s on a 4-vCPU Xeon VM, 2026-11-26, and frames are drawn on
the CPU): numbers in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm), design in
[android.md](android.md#software-mode-linux-without-kvm).

## Linux: the desktop

Extract `simee-desktop` and run it. It needs Vulkan and xkbcommon at run time (Debian and
Ubuntu: `libvulkan1 libxkbcommon0`, and a Vulkan driver such as `mesa-vulkan-drivers`).

How releases are built, signed and published to Homebrew and Scoop:
[release-packages.md](release-packages.md).
