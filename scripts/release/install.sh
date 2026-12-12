#!/bin/sh
# simee's install line for macOS (Apple silicon) and Linux (x86_64, arm64), with no sudo (#3672):
#
#   curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh
#   curl -fsSL .../install.sh | sh -s -- --no-setup --prefix ~/bin
#
# It picks this host's release archive, downloads it and its `.sha256` with curl, refuses an
# archive whose SHA-256 doesn't match before unpacking anything, puts `simee`, `emu` and
# `emulator/emu` in ~/.simee/bin (or --prefix), adds that directory to PATH through the shell's
# startup files, then runs `simee setup`, which asks before it downloads, accepts a license or
# needs sudo. This script does none of those.
#
# On macOS curl sets no quarantine attribute, so the ad-hoc signed `emu` runs with no Gatekeeper
# step; the script removes one an archive carried anyway and checks `emu` has the hypervisor
# entitlement (what `simee doctor` checks).
#
# Options:
#   --no-setup        install only; don't run `simee setup`
#   --no-modify-path  leave the shell's startup files alone
#   --prefix DIR      install into DIR instead of ~/.simee/bin
#   --version V       install release V (0.5.1) instead of the latest; or SIMEE_VERSION=V
#   -h, --help        this text
#
# SIMEE_RELEASE_URL names the directory the archives are fetched from (any URL curl takes,
# file:// included) instead of the GitHub release; it needs a version. release.yml's `install`
# job and scripts/release/test-install.sh use it. docs/install.md documents the user's side.
#
# Everything is inside main, called on the last line, so a download cut short runs nothing.
set -u

repo=https://github.com/auto-mobile-oss/simee

say() { printf 'simee-install: %s\n' "$*"; }
err() {
  printf 'simee-install: error: %s\n' "$*" >&2
  exit 1
}
usage() {
  cat <<'USAGE'
usage: install.sh [--no-setup] [--no-modify-path] [--prefix DIR] [--version V]

Installs simee and emu into ~/.simee/bin (or DIR), checked against the release's SHA-256, adds
that directory to PATH in your shell's startup files, then runs `simee setup`. No sudo.

  --no-setup        install only; don't run `simee setup`
  --no-modify-path  leave the shell's startup files alone
  --prefix DIR      install into DIR instead of ~/.simee/bin
  --version V       install release V (0.5.1) instead of the latest; or SIMEE_VERSION=V
USAGE
}

# The release target for this host, or an error that says why there is none.
target() {
  os=${SIMEE_INSTALL_OS:-$(uname -s)}
  arch=${SIMEE_INSTALL_ARCH:-$(uname -m)}
  case "$os" in
    Darwin)
      # A shell under Rosetta reports x86_64 on an Apple silicon Mac: install the arm64 build.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
        arch=arm64
      fi
      case "$arch" in
        arm64 | aarch64) echo aarch64-apple-darwin ;;
        x86_64) err "Intel Macs can't boot Android devices yet ($repo/issues/242), so this script doesn't install there. The x86_64-apple-darwin archive on $repo/releases has the command line for iOS simulators." ;;
        *) err "unsupported Mac architecture: $arch" ;;
      esac
      ;;
    Linux)
      if ldd --version 2>&1 | grep -qi musl; then
        err "this Linux uses musl libc; simee's Linux builds need glibc. Build from source: cargo install --locked simee simee-emu"
      fi
      case "$arch" in
        x86_64 | amd64) echo x86_64-unknown-linux-gnu ;;
        aarch64 | arm64) echo aarch64-unknown-linux-gnu ;;
        *) err "unsupported Linux architecture: $arch (simee builds x86_64 and arm64)" ;;
      esac
      ;;
    MINGW* | MSYS* | CYGWIN* | Windows_NT)
      err "on Windows, run install.ps1 in PowerShell: irm $repo/releases/latest/download/install.ps1 | iex"
      ;;
    *) err "unsupported operating system: $os (simee runs on macOS and Linux; Windows has install.ps1)" ;;
  esac
}

# The latest release's version, from where GitHub's /releases/latest redirects (no API token, no
# rate limit).
latest_version() {
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$repo/releases/latest") ||
    err "couldn't reach $repo/releases/latest; set SIMEE_VERSION to install a given release"
  v=${url##*/tag/v}
  case "$v" in
    "" | */*) err "couldn't tell the latest release from $url; set SIMEE_VERSION" ;;
    *) echo "$v" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    err "neither sha256sum nor shasum is installed, so the download can't be checked"
  fi
}

# The line that puts DIR on PATH, for sh, bash and zsh, and fish.
write_env() { # dir
  cat >"$1/simee-env.sh" <<EOF
# Added by simee's install.sh: puts simee on PATH. Remove the line that sources this file to undo.
case ":\${PATH}:" in
  *:"$1":*) ;;
  *) export PATH="$1:\$PATH" ;;
esac
EOF
}

add_line() { # file, line
  if [ -f "$1" ] && grep -qF -- "$2" "$1"; then
    return 0
  fi
  mkdir -p "$(dirname "$1")"
  printf '\n%s\n' "$2" >>"$1"
  say "added simee to PATH in $1"
}

modify_path() { # dir
  write_env "$1"
  line=". \"$1/simee-env.sh\""
  shell=$(basename "${SHELL:-sh}")
  add_line "$HOME/.profile" "$line"
  # bash reads .bash_profile (or .bash_login) instead of .profile when one exists, and .bashrc
  # for interactive non-login shells.
  for f in .bash_profile .bash_login; do
    if [ -f "$HOME/$f" ]; then add_line "$HOME/$f" "$line"; fi
  done
  if [ -f "$HOME/.bashrc" ] || [ "$shell" = bash ]; then add_line "$HOME/.bashrc" "$line"; fi
  zdot=${ZDOTDIR:-$HOME}
  if [ -f "$zdot/.zshrc" ] || [ "$shell" = zsh ]; then add_line "$zdot/.zshrc" "$line"; fi
  fish=${XDG_CONFIG_HOME:-$HOME/.config}/fish
  if [ -d "$fish" ] || [ "$shell" = fish ]; then
    mkdir -p "$fish/conf.d"
    printf '# Added by simee'"'"'s install.sh: puts simee on PATH.\nfish_add_path --global --path "%s"\n' "$1" >"$fish/conf.d/simee.fish"
    say "added simee to PATH in $fish/conf.d/simee.fish"
  fi
}

# macOS: no quarantine on what was installed, and emu carries the hypervisor entitlement.
check_macos() { # dir
  if command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$1" 2>/dev/null || true
    for f in "$1/simee" "$1/emu" "$1/emulator/emu"; do
      if xattr -p com.apple.quarantine "$f" >/dev/null 2>&1; then
        err "$f is still quarantined; remove it with: xattr -d com.apple.quarantine $f"
      fi
    done
  fi
  if command -v codesign >/dev/null 2>&1 &&
    ! codesign -d --entitlements - "$1/emu" 2>/dev/null | grep -q com.apple.security.hypervisor; then
    say "warning: $1/emu lacks the com.apple.security.hypervisor entitlement, so it can't boot Android devices; reinstall, or see simee doctor"
  fi
}

main() {
  setup=1
  path=1
  prefix=${HOME:?HOME is not set}/.simee/bin
  version=${SIMEE_VERSION:-}
  while [ $# -gt 0 ]; do
    case "$1" in
      --no-setup) setup=0 ;;
      --no-modify-path) path=0 ;;
      --prefix)
        [ $# -ge 2 ] || err "--prefix needs a directory"
        prefix=$2
        shift
        ;;
      --prefix=*) prefix=${1#--prefix=} ;;
      --version)
        [ $# -ge 2 ] || err "--version needs a version, like 0.5.1"
        version=$2
        shift
        ;;
      --version=*) version=${1#--version=} ;;
      -h | --help)
        usage
        exit 0
        ;;
      *) err "unknown option $1 (--help lists them)" ;;
    esac
    shift
  done
  if [ "$(id -u 2>/dev/null)" = 0 ] && [ -z "${SIMEE_INSTALL_AS_ROOT:-}" ]; then
    err "don't run this as root: simee installs for your user, with no sudo (SIMEE_INSTALL_AS_ROOT=1 to do it anyway)"
  fi
  command -v curl >/dev/null 2>&1 || err "curl is not installed"
  command -v tar >/dev/null 2>&1 || err "tar is not installed"

  t=$(target) || exit 1
  version=${version#v}
  if [ -z "$version" ]; then
    [ -z "${SIMEE_RELEASE_URL:-}" ] || err "SIMEE_RELEASE_URL needs SIMEE_VERSION (or --version)"
    version=$(latest_version) || exit 1
  fi
  base=${SIMEE_RELEASE_URL:-$repo/releases/download/v$version}
  name=simee-v$version-$t
  case "$prefix" in
    /*) ;;
    *) prefix=$(pwd)/$prefix ;;
  esac

  tmp=$(mktemp -d "${TMPDIR:-/tmp}/simee-install.XXXXXX") || err "couldn't make a temporary directory"
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' INT TERM HUP

  say "downloading simee $version for $t"
  curl -fSL --retry 3 --proto '=https,file' -o "$tmp/$name.tar.gz" "$base/$name.tar.gz" ||
    err "couldn't download $base/$name.tar.gz"
  curl -fsSL --retry 3 --proto '=https,file' -o "$tmp/$name.tar.gz.sha256" "$base/$name.tar.gz.sha256" ||
    err "couldn't download $base/$name.tar.gz.sha256"

  want=$(cut -d' ' -f1 <"$tmp/$name.tar.gz.sha256" | tr '[:upper:]' '[:lower:]')
  got=$(sha256_of "$tmp/$name.tar.gz") || exit 1
  case "$want" in
    *[!0-9a-f]* | "") err "$name.tar.gz.sha256 holds no SHA-256; nothing was installed" ;;
    *) ;;
  esac
  [ ${#want} -eq 64 ] || err "$name.tar.gz.sha256 holds no SHA-256; nothing was installed"
  if [ "$want" != "$got" ]; then
    err "$name.tar.gz's SHA-256 is $got, but $name.tar.gz.sha256 says $want: the download is damaged or was altered, so nothing was installed"
  fi
  say "SHA-256 checked: $got"

  mkdir "$tmp/x" || err "couldn't make a temporary directory"
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp/x" || err "couldn't unpack $name.tar.gz"
  src=$tmp/x/$name
  if [ ! -x "$src/simee" ] || [ ! -x "$src/emu" ]; then err "$name.tar.gz has no simee and emu"; fi

  mkdir -p "$prefix" || err "couldn't create $prefix"
  # Renames, not copies: a running simee keeps its old file, and macOS never sees a signed binary
  # change in place. emulator/emu stays a hard link of emu (tar keeps it one).
  for f in "$src"/*; do
    n=$(basename "$f")
    case "$n" in
      LICENSE | README.md | CHANGELOG.md) continue ;;
      *) ;;
    esac
    if [ -d "$f" ]; then rm -rf "${prefix:?}/$n"; fi
    mv -f "$f" "$prefix/$n" || err "couldn't install $n into $prefix"
  done
  if [ "${SIMEE_INSTALL_OS:-$(uname -s)}" = Darwin ]; then check_macos "$prefix"; fi
  say "installed simee $version in $prefix"

  if [ "$path" = 1 ]; then
    modify_path "$prefix"
  fi
  case ":${PATH}:" in
    *:"$prefix":*) ;;
    *) say "open a new terminal, or run: . \"$prefix/simee-env.sh\"" ;;
  esac
  PATH=$prefix:$PATH
  export PATH

  "$prefix/simee" --version || err "the installed simee doesn't run"
  if [ "$setup" = 0 ]; then
    say "next: simee setup (it asks before it downloads anything)"
    return 0
  fi
  if ! "$prefix/simee" setup --help >/dev/null 2>&1; then
    say "simee $version has no setup command yet; next: simee doctor, then docs/android.md's quick start"
    return 0
  fi
  # Piped into sh, stdin is the script: setup's questions read the terminal.
  if [ -r /dev/tty ] && (: </dev/tty) 2>/dev/null; then
    "$prefix/simee" setup </dev/tty
  else
    "$prefix/simee" setup
  fi
}

main "$@"
