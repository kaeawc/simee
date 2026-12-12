# Release packages

What [release.yml](../.github/workflows/release.yml)'s `desktop` job uploads beside `build`'s CLI
archives (#2083), how each is signed, and the Homebrew, Scoop and winget changes that follow a release in
their own repositories. What a user does with them: [install.md](install.md).

Homebrew and Scoop install the desktop with the CLI, and `simee ui` opens it: it looks beside the
CLI (`<exe dir>/../simee.app`, `<exe dir>/../libexec/simee.app`), then in `/Applications` and
`~/Applications`.

## Assets

Per release, each with a `.sha256` in `shasum -a 256` format:

| Asset | Targets | Holds |
| --- | --- | --- |
| `simee-v<version>-<target>.tar.gz` / `.zip` | every target | the CLI, unchanged: `simee`, `emu`, `emulator/emu` (and `simee-desktop.exe` in the Windows zip, for Scoop, when the desktop job's Windows leg succeeds) |
| `simee-desktop-v<version>-<target>.tar.gz` | `aarch64-apple-darwin`, `x86_64-apple-darwin` | `simee.app/` at the root |
| `simee-desktop-v<version>-<target>.tar.gz` | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `simee-desktop` at the root |
| `simee-desktop-v<version>-x86_64-pc-windows-msvc.zip` | Windows | `simee-desktop.exe` at the root |
| `simee-v<version>-<target>.dmg` | both macOS targets | `simee.app` and an `Applications` link (`scripts/release/make-dmg.sh`, `hdiutil -format UDZO`) |
| `install.sh`, `install.ps1` | macOS (Apple silicon) and Linux; Windows | the install line (`scripts/release/`, #3672): picks this host's CLI archive, checks its `.sha256`, installs per user and runs `simee setup`; release.yml's `install` job runs both on fresh runners before publishing ([install.md](install.md#the-install-line)) |
| `simee-v<version>-x86_64-pc-windows-msvc.msi` | Windows | per-user install of `simee.exe`, `emu.exe`, `emulator\emu.exe`, `simee-desktop.exe` ([simee.wxs](../packaging/windows/simee.wxs)) |

`simee.app` comes from `scripts/desktop-app.sh --target <target>`. The MSI is built with WiX v5
(pinned in release.yml), installs to `%LOCALAPPDATA%\Programs\simee`, adds that folder to the
user's `PATH` and a Start menu "simee" shortcut to the desktop, and keeps one `UpgradeCode`
(`78C2D2E8-1A76-4C69-8DC6-751D13301D15`, never change it) so `MajorUpgrade` replaces an older
install. MSI versions are numeric, so a prerelease `0.3.0-rc.1` installs as `0.3.0`; the final
`0.3.0` still replaces it because `MajorUpgrade` sets `AllowSameVersionUpgrades` (that setting
draws ICE61, a validation warning only `wix msi validate` reports: `wix build`, in
`scripts/release/windows-msi.sh`, runs no ICEs and refuses `-sice`).

The desktop is its own job so it can't hold up the crates.io publish: `publish` needs `build` and
`package` only, and `github-release` runs after `publish` whatever the desktop job did. It
attaches every desktop asset that job uploaded, prints a warning for each one missing, and ships
build's CLI-only Windows zip if the Windows leg didn't replace it. Rerunning the failed desktop
legs, then `github-release`, attaches the rest (`gh release upload --clobber`).

A `workflow_dispatch` run of release.yml (a dry run on any branch) builds all of it and uploads it
as the `dist-<target>` (CLI) and `desktop-<target>` artifacts; a release also attaches it to the
GitHub release. That dry run is the real test of these jobs: none of them runs on a pull request.

## Signing

Every signing step runs only when its secrets exist (repository secrets, read by the `build`
and `desktop` jobs). A missing secret prints a `::notice::` and the build goes on unsigned; it never fails.

macOS, `scripts/release/macos-sign.sh`:

| Secret | What |
| --- | --- |
| `APPLE_DEVELOPER_ID_P12` | base64 of the "Developer ID Application" certificate with its private key (`.p12`) |
| `APPLE_DEVELOPER_ID_P12_PASSWORD` | the `.p12`'s export password |
| `APPLE_NOTARY_KEY` | base64 of an App Store Connect API key (`AuthKey_<id>.p8`, Developer role) |
| `APPLE_NOTARY_KEY_ID` | that key's id |
| `APPLE_NOTARY_ISSUER_ID` | the key's issuer id |

With the certificate, `simee`, `emu`, the app's nested dylibs, `simee.app` and the `.dmg` are
signed with `codesign --options runtime --timestamp`. Entitlements:

- `emu`: [emu.entitlements](../packaging/macos/emu.entitlements), the hypervisor and
  `com.apple.security.cs.disable-library-validation`. The hardened runtime's library validation
  only loads code signed by Apple or by the same Team ID, and `emu` `dlopen`s the gfxstream
  renderer emu-sdk downloads on demand (`crates/emu-gfxstream/src/loader.rs`), which is neither.
  `scripts/hypervisor.entitlements` (the hypervisor alone) stays for ad-hoc and development
  builds, which have no hardened runtime.
- `simee.app`: [desktop.entitlements](../packaging/macos/desktop.entitlements), camera and
  microphone. The desktop needs no library-validation exception: on macOS it `dlopen`s only
  Apple-signed frameworks (CoreSimulator, SimulatorKit, AVFoundation's, the private frameworks
  `sim-coresim` names), draws with Metal, and its own dylibs (the iOS camera shims) are signed
  with the app's identity before the bundle.

With the notary key too, the app and the `.dmg` go through `notarytool submit --wait --timeout
20m` and are stapled, and the bare `simee` and `emu` are notarized in a zip (a bare binary can't
carry a ticket). The macOS desktop legs have 150 minutes for two submissions; `build`'s macOS legs
60. Without the certificate, `emu` stays ad-hoc signed with the hypervisor entitlement and
`simee.app` keeps `desktop-app.sh`'s ad-hoc signature.

Windows, `scripts/release/windows-sign.sh` (signtool from the runner's Windows SDK, SHA-256 with
an RFC 3161 timestamp), over `simee.exe`, `emu.exe`, `simee-desktop.exe` before they are zipped,
then the `.msi`:

| Secret | What |
| --- | --- |
| `WINDOWS_CERT_PFX` | base64 of the code-signing certificate with its private key (`.pfx`) |
| `WINDOWS_CERT_PASSWORD` | its password |

The timestamp server defaults to DigiCert's; set `WINDOWS_TIMESTAMP_URL` in the step's
environment to change it. A certificate held in a cloud HSM (Azure Trusted Signing) instead of a
`.pfx` would replace this script's `signtool sign` with that service's action.

## Homebrew formula

The tap, `kaeawc/homebrew-tap`, is a separate repository that release.yml does not update; its
`update-simee.yml` rewrites `Formula/simee.rb` after a release. The formula installs the desktop
with the CLI from the release's desktop archive, as a `resource` per platform and architecture,
so the CLI tarball stays as it is. On macOS `simee.app` goes into the keg's prefix
(`Cellar/simee/<version>/simee.app`), the `<exe dir>/../simee.app` that `simee ui` checks first,
since the CLI runs from `libexec`. On Linux x86_64 `simee-desktop` goes into `libexec` beside
`simee`; the formula has no Linux arm64 desktop resource yet (`simee ui` downloads that one). The change to `Formula/simee.rb`:

```ruby
  on_macos do
    on_arm do
      url "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-v0.4.0-aarch64-apple-darwin.tar.gz"
      sha256 "<sha256 of simee-v0.4.0-aarch64-apple-darwin.tar.gz>"

      resource "desktop" do
        url "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-desktop-v0.4.0-aarch64-apple-darwin.tar.gz"
        sha256 "<sha256 of simee-desktop-v0.4.0-aarch64-apple-darwin.tar.gz>"
      end
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-v0.4.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "<sha256 of simee-v0.4.0-aarch64-unknown-linux-gnu.tar.gz>"
    end
    on_intel do
      url "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-v0.4.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "<sha256 of simee-v0.4.0-x86_64-unknown-linux-gnu.tar.gz>"

      resource "desktop" do
        url "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-desktop-v0.4.0-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "<sha256 of simee-desktop-v0.4.0-x86_64-unknown-linux-gnu.tar.gz>"
      end
    end
  end

  def install
    # simee finds emu beside itself (and stages it as emulator/emu), so the release's files stay
    # together in libexec. bin gets scripts that exec them there: a symlink would make simee look
    # for emu in bin. emu keeps the release's signature with the Hypervisor.framework entitlement.
    libexec.install Dir["*"]
    bin.write_exec_script libexec/"simee"
    bin.write_exec_script libexec/"emu"

    # The desktop, where `simee ui` looks: <libexec>/../simee.app on macOS, beside simee on Linux.
    # Not every platform has one (Linux arm64), so the resource is optional here.
    return unless resources.any? { |r| r.name == "desktop" }

    resource("desktop").stage do
      if OS.mac?
        # The archive's one entry is simee.app/, and Homebrew stages inside a lone top-level
        # directory: what is here is the bundle's Contents.
        (prefix/"simee.app").install Dir["*"]
      else
        libexec.install "simee-desktop"
      end
    end
  end
```

The `test` block can add `assert_predicate prefix/"simee.app", :exist? if OS.mac?`. Before
this snippet goes into the tap, `update-simee.yml` needs a desktop pass of its own: today its URL
pattern (`/download/v[^/]+/simee-v[^-]+-`) doesn't match `simee-desktop-v…`, and its sha256
pattern would give each desktop resource the CLI tarball's digest, so the next bump would leave
the resource on the old version with a wrong checksum. The pass rewrites each `resource "desktop"`
url to `simee-desktop-v<version>-<target>.tar.gz`, takes its sha256 from that asset's own
`.sha256` file, and skips the bump when a desktop asset is missing from the release. If the formula gains an Intel macOS CLI, its
`on_intel` block takes the `x86_64-apple-darwin` desktop archive as its resource.

Check a first install with `codesign --verify --deep --strict "$(brew --prefix simee)/simee.app"`:
Homebrew rewrites the install names of Mach-O files in a keg it pours from source, which would
break the signature of the app's camera shim dylibs. If it fails there, the cask below is the
way to a signed app until the shims' install names are ones Homebrew leaves alone.

## Homebrew cask (optional)

For people who want the app in `/Applications`, the tap can also carry `Casks/simee-desktop.rb`
with the two `.dmg` hashes. It installs beside the formula (`simee ui` finds either copy, the
formula's first):

```ruby
cask "simee-desktop" do
  arch arm: "aarch64", intel: "x86_64"

  version "0.4.0"
  sha256 arm:   "<sha256 of simee-v0.4.0-aarch64-apple-darwin.dmg>",
         intel: "<sha256 of simee-v0.4.0-x86_64-apple-darwin.dmg>"

  url "https://github.com/auto-mobile-oss/simee/releases/download/v#{version}/simee-v#{version}-#{arch}-apple-darwin.dmg"
  name "simee"
  desc "Desktop window for iOS simulators and Android emulators"
  homepage "https://github.com/auto-mobile-oss/simee"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :ventura"

  app "simee.app"

  # ~/Library/Application Support/simee is shared with the CLI (devices, recordings, the perf
  # store: crates/sim-core/src/state_dir.rs), so zap takes only the desktop's own files there:
  # its settings (desktop/src/settings.rs) and the copies it sets aside of a bad one.
  zap trash: [
    "~/Library/Application Support/simee/desktop.json",
    "~/Library/Application Support/simee/desktop.json.*.bak",
    "~/Library/Preferences/dev.simee.desktop.plist",
    "~/Library/Saved Application State/dev.simee.desktop.savedState",
  ]
end
```

While the app is unsigned the cask installs it quarantined, so the first launch asks as
[install.md](install.md#macos-the-disk-image) says.

## Scoop shortcut

The bucket, `kaeawc/scoop-simee`, is a separate repository too. The Windows CLI zip carries
`simee-desktop.exe` beside `simee.exe` and `emu.exe` (#2013); after the first release with the
desktop, change `bucket/simee.json` there:

```diff
-    "bin": ["simee.exe", "emu.exe"],
+    "bin": ["simee.exe", "emu.exe"],
+    "shortcuts": [["simee-desktop.exe", "simee"]],
```

`bin` stays as it is (the CLI and the emulator); `simee ui` finds `simee-desktop.exe` beside the
`simee.exe` that Scoop's shim runs. `shortcuts` adds a "simee" entry to the Start
menu that opens the desktop, and `scoop uninstall simee` removes it. `autoupdate` and `hash`
need no change: the zip keeps its name and layout, and the desktop is inside it. If the manifest
lists files in `bin` by a `simee-v$version-x86_64-pc-windows-msvc` subdirectory, the shortcut
target takes the same `extract_dir`-relative path as `simee.exe`.

`windows-install.yml` installs each release through the bucket's manifest on a fresh runner
(#2252). The bucket's update workflow writes `shortcuts` when the release zip carries
`simee-desktop.exe`; the check fails when the published manifest lacks it for such a zip. It
adds the entry to its own copy so the later steps still run.

## winget

Owner decision on #2013 (2026-12-08): winget installs the Windows CLI zip as a portable package,
one manifest set per release. MSIX and code signing wait until enterprise users or the Windows
desktop need them (MSIX's package identity would give notifications and a clean uninstall, but
needs a signed package; SmartScreen warns about an unsigned `simee.exe` either way).

`scripts/winget-manifest.sh` renders the three files winget-pkgs takes, from the release's
version and its `simee-v<version>-x86_64-pc-windows-msvc.zip` with that zip's `.sha256`:

```bash
gh release download v0.4.0 --repo auto-mobile-oss/simee \
  --pattern 'simee-v0.4.0-x86_64-pc-windows-msvc.zip.sha256'
scripts/winget-manifest.sh --version 0.4.0 \
  --sha256-file simee-v0.4.0-x86_64-pc-windows-msvc.zip.sha256 --release-date 2026-12-01
```

They land under `dist/winget/manifests/a/AutoMobileOSS/simee/0.4.0/` (`--out` moves the root):

| File | Holds |
| --- | --- |
| `AutoMobileOSS.simee.yaml` | the version manifest: identifier, version, `DefaultLocale: en-US` |
| `AutoMobileOSS.simee.installer.yaml` | `InstallerType: zip`, `NestedInstallerType: portable`, `simee.exe` and `emu.exe` inside the zip's `simee-v<version>-<target>` folder with the `simee` and `emu` aliases, the x64 URL and the uppercase sha256 |
| `AutoMobileOSS.simee.locale.en-US.yaml` | publisher, name, Apache-2.0, description, tags, the release's notes URL |

`--url` takes another location for the zip (the GitHub release's by default), `--sha256` a
digest instead of the file, `--id` another `Publisher.Package` identifier. Manifest schema
1.9.0. `scripts/test-winget-manifest.sh` checks the output and the inputs it refuses.

winget extracts the whole zip into its package folder and links the two aliases into its
`Links` folder on the `PATH`. `simee ui` resolves the `simee` link and finds `simee-desktop.exe`
beside the real `simee.exe`; a boot finds `emu` through its alias. winget's portable packages
make no Start menu shortcut: the desktop opens with `simee ui` (Scoop's bucket adds the shortcut).
`winget uninstall AutoMobileOSS.simee` removes the package folder and the links, but likely not
the emulator copy a boot leaves. Before starting `emu`, simee copies it to `emulator\emu.exe`
beside the `simee` it was started as (`stage_emulator_copy` in `crates/sim-android/src/lib.rs`,
so the stock emulator's gRPC run can't remove its advertisement). Started through winget's link,
that is `%LOCALAPPDATA%\Microsoft\WinGet\Links\emulator\emu.exe` (`%ProgramFiles%\WinGet\Links`
for a machine-scope install), a folder winget didn't create and doesn't remove. This is
unconfirmed until checked on a Windows host. After uninstalling, with no emulator running:

```powershell
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Microsoft\WinGet\Links\emulator"
```

Publishing a release by hand: render the files, check them with `winget validate --manifest
<dir>` on Windows, try them with `winget install --manifest <dir>` (after `winget settings
--enable LocalManifestFiles`), then open a pull request adding the folder to
`microsoft/winget-pkgs`. The first version goes through winget's manual review; later ones are
usually merged by its bots once validation passes. release.yml doesn't run the script yet:
rendering the files from the release's `.sha256` and opening the winget-pkgs pull request is
#2995, as is CI running the script's test (`scripts/check.sh` and `cargo xtask check` do).
