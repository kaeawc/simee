#!/usr/bin/env bash
# Tests for scripts/release/install.sh (#3672) against fixture release archives served over
# file://, with stub `simee` and `emu`: where it installs, the hard link it keeps, the PATH lines
# it writes once, the `.sha256` it refuses before unpacking, the hosts it refuses, and when it
# runs `simee setup`. macOS's quarantine and entitlement checks run against stub `xattr` and
# `codesign`. release.yml's `install` job runs the script on each host against the real archives.
#
#   scripts/release/test-install.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script=$here/install.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-install.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }
contains() { grep -qF -- "$2" <<<"$1"; } # text, fixed string

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi; }

# A release directory holding simee-v<version>-<target>.tar.gz and its .sha256. The stub simee
# knows `setup` only when $3 is "setup".
release() { # dir, version, setup|nosetup, target
  local dir=$1 v=$2 t=$4 name
  name=simee-v$v-$t
  mkdir -p "$dir/$name/emulator"
  cat >"$dir/$name/simee" <<EOF
#!/bin/sh
case "\$1" in
  --version) echo "simee $v" ;;
  setup)
    if [ "$3" != setup ]; then echo "error: unrecognized subcommand 'setup'" >&2; exit 2; fi
    if [ "\${2:-}" = --help ]; then exit 0; fi
    echo "setup ran" >"\$HOME/setup-ran" ;;
  *) exit 0 ;;
esac
EOF
  printf '#!/bin/sh\necho "emu %s"\n' "$v" >"$dir/$name/emu"
  chmod +x "$dir/$name/simee" "$dir/$name/emu"
  ln "$dir/$name/emu" "$dir/$name/emulator/emu"
  echo license >"$dir/$name/LICENSE"
  (cd "$dir" && tar czf "$name.tar.gz" "$name" && sha256 "$name.tar.gz" >"$name.tar.gz.sha256")
  rm -r "${dir:?}/$name"
}

linux=x86_64-unknown-linux-gnu
release "$work/r1" 1.0.0 nosetup "$linux"
release "$work/r2" 1.1.0 setup "$linux"
release "$work/mac" 1.0.0 nosetup aarch64-apple-darwin

# Stub `id` (the tests run as root in some containers), `xattr` and `codesign`; logs in $work.
stubs=$work/stubs
mkdir -p "$stubs"
# shellcheck disable=SC2016 # expanded by the stub
printf '#!/bin/sh\necho "${FAKE_UID:-1000}"\n' >"$stubs/id"
cat >"$stubs/xattr" <<EOF
#!/bin/sh
echo "\$*" >>"$work/xattr.log"
case "\$1" in -p) [ -n "\${FAKE_QUARANTINED:-}" ] ;; *) exit 0 ;; esac
EOF
cat >"$stubs/codesign" <<'EOF'
#!/bin/sh
if [ -z "${FAKE_NO_ENTITLEMENT:-}" ]; then echo '<key>com.apple.security.hypervisor</key><true/>'; fi
EOF
chmod +x "$stubs"/*

# Runs install.sh under sh (dash on Debian) with a fresh HOME unless one is given; prints
# its output and leaves its status in $rc.
run() { # home, args...
  local home=$1
  shift
  mkdir -p "$home"
  out=$(env -i PATH="$stubs:/usr/bin:/bin" HOME="$home" SHELL=/bin/bash TMPDIR="$work" \
    ${SIMEE_VERSION+SIMEE_VERSION="$SIMEE_VERSION"} \
    ${SIMEE_RELEASE_URL+SIMEE_RELEASE_URL="$SIMEE_RELEASE_URL"} \
    ${SIMEE_INSTALL_OS+SIMEE_INSTALL_OS="$SIMEE_INSTALL_OS"} \
    ${SIMEE_INSTALL_ARCH+SIMEE_INSTALL_ARCH="$SIMEE_INSTALL_ARCH"} \
    ${FAKE_UID+FAKE_UID="$FAKE_UID"} ${FAKE_QUARANTINED+FAKE_QUARANTINED=1} \
    ${FAKE_NO_ENTITLEMENT+FAKE_NO_ENTITLEMENT=1} \
    sh "$script" "$@" 2>&1)
  rc=$?
}

export SIMEE_INSTALL_OS=Linux SIMEE_INSTALL_ARCH=x86_64

# A fresh install, no setup.
h=$work/home1
SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/r1 run "$h" --no-setup
bin=$h/.simee/bin
check "installs with --no-setup (exit 0)" "$(is test "$rc" -eq 0)"
check "says the SHA-256 was checked" "$(is contains "$out" "SHA-256 checked")"
check "simee and emu land in ~/.simee/bin" "$(is test -x "$bin/simee" -a -x "$bin/emu" -a -x "$bin/emulator/emu")"
check "emulator/emu stays a hard link of emu" "$(is test "$bin/emu" -ef "$bin/emulator/emu")"
check "the archive's docs stay out of the bin directory" "$(is test ! -e "$bin/LICENSE")"
check "runs the installed simee" "$(is contains "$out" "simee 1.0.0")"
check "tells what to run next" "$(is contains "$out" "next: simee setup")"
check "setup did not run" "$(is test ! -e "$h/setup-ran")"
line=". \"$bin/simee-env.sh\""
check ".profile sources the env file" "$(is grep -qxF "$line" "$h/.profile")"
check ".bashrc sources it (SHELL is bash)" "$(is grep -qxF "$line" "$h/.bashrc")"
check "no .zshrc for a bash user without one" "$(is test ! -e "$h/.zshrc")"
envpath=$(env -i PATH=/usr/bin:/bin sh -c ". \"$bin/simee-env.sh\"; . \"$bin/simee-env.sh\"; echo \$PATH")
check "the env file puts the directory on PATH once" "$(is test "$envpath" = "$bin:/usr/bin:/bin")"

# Again, a newer release over it (an upgrade): files replaced, PATH lines not repeated.
touch "$h/.zshrc"
mkdir -p "$h/.config/fish"
SIMEE_VERSION=1.1.0 SIMEE_RELEASE_URL=file://$work/r2 run "$h" --no-setup
check "upgrades in place (exit 0)" "$(is test "$rc" -eq 0)"
check "the upgrade replaced emu" "$(is grep -q 'emu 1.1.0' "$bin/emulator/emu")"
check "emulator/emu is still a hard link after the upgrade" "$(is test "$bin/emu" -ef "$bin/emulator/emu")"
check ".profile has the line once" "$(is test "$(grep -cxF "$line" "$h/.profile")" -eq 1)"
check "an existing .zshrc gets the line" "$(is grep -qxF "$line" "$h/.zshrc")"
check "fish gets conf.d/simee.fish" "$(is grep -qF "fish_add_path --global --path \"$bin\"" "$h/.config/fish/conf.d/simee.fish")"

# Setup: run when the CLI has it, with the --prefix given; skipped with a note when it doesn't.
h=$work/home2
SIMEE_VERSION=1.1.0 SIMEE_RELEASE_URL=file://$work/r2 run "$h" --prefix "$h/tools" --no-modify-path
check "--prefix installs there" "$(is test -x "$h/tools/simee" -a ! -e "$h/.simee")"
check "simee setup runs at the end" "$(is test -f "$h/setup-ran")"
check "--no-modify-path writes no startup file" "$(is test ! -e "$h/.profile" -a ! -e "$h/.bashrc")"
check "--no-modify-path says how to put it on PATH" "$(is contains "$out" "simee-env.sh")"
h=$work/home3
SIMEE_VERSION=v1.0.0 SIMEE_RELEASE_URL=file://$work/r1 run "$h" --no-modify-path
check "a release without setup still installs (exit 0)" "$(is test "$rc" -eq 0)"
check "says the release has no setup yet" "$(is contains "$out" "no setup command yet")"

# A tampered or empty .sha256, or a missing archive: nothing is unpacked or installed.
cp -R "$work/r1" "$work/bad"
f=$work/bad/simee-v1.0.0-$linux.tar.gz.sha256
# The first hex digit changed, the rest kept: still a well-formed SHA-256 line.
first=$(head -c1 "$f")
if [ "$first" = 0 ]; then other=1; else other=0; fi
sed "s/^./$other/" "$f" >"$f.new" && mv "$f.new" "$f"
h=$work/home4
SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/bad run "$h" --no-setup
check "a tampered .sha256 fails" "$(is test "$rc" -ne 0)"
check "it says the download was altered" "$(is contains "$out" "damaged or was altered")"
check "nothing was installed" "$(is test ! -e "$h/.simee" -a ! -e "$h/.profile")"
check "nothing was left unpacked" "$(is test -z "$(find "$work" -maxdepth 1 -name 'simee-install.*')")"
: >"$f"
SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/bad run "$h" --no-setup
check "an empty .sha256 fails" "$(is test "$rc" -ne 0 -a ! -e "$h/.simee")"
SIMEE_VERSION=9.9.9 SIMEE_RELEASE_URL=file://$work/r1 run "$h" --no-setup
check "a missing archive fails, naming it" "$(is contains "$out" "couldn't download file://$work/r1/simee-v9.9.9-$linux.tar.gz")"

# Hosts with no build, each refused with the reason.
refused() { # os, arch, expected text
  SIMEE_INSTALL_OS=$1 SIMEE_INSTALL_ARCH=$2 SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/r1 run "$work/home5" --no-setup
  check "refuses $1 $2" "$(is test "$rc" -ne 0)"
  check "  and says: $3" "$(is contains "$out" "$3")"
}
refused Darwin x86_64 "issues/242"
refused MINGW64_NT-10.0 x86_64 "install.ps1"
refused FreeBSD amd64 "unsupported operating system"
refused Linux riscv64 "unsupported Linux architecture"
check "a refused host installs nothing" "$(is test ! -e "$work/home5/.simee")"

SIMEE_RELEASE_URL=file://$work/r1 run "$work/home6" --no-setup
check "SIMEE_RELEASE_URL without a version is refused" "$(is contains "$out" "needs SIMEE_VERSION")"
FAKE_UID=0 SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/r1 run "$work/home6" --no-setup
check "refuses to run as root" "$(is contains "$out" "don't run this as root")"
run "$work/home6" --bogus
check "an unknown option is refused" "$(is contains "$out" "unknown option --bogus")"
run "$work/home6" --help
check "--help prints the usage" "$(is test "$rc" -eq 0 -a -n "$(grep '^usage: install.sh' <<<"$out")")"

# macOS: quarantine removed, then checked; the entitlement checked.
export SIMEE_INSTALL_OS=Darwin SIMEE_INSTALL_ARCH=arm64
h=$work/home7
SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/mac run "$h" --no-setup
check "installs the arm64 Mac build (exit 0)" "$(is test "$rc" -eq 0 -a -x "$h/.simee/bin/emu")"
check "removes quarantine from the install directory" "$(is grep -qxF -- "-dr com.apple.quarantine $h/.simee/bin" "$work/xattr.log")"
check "checks emu for quarantine" "$(is grep -qxF -- "-p com.apple.quarantine $h/.simee/bin/emu" "$work/xattr.log")"
check "no entitlement warning when emu has it" "$(is test -z "$(grep 'lacks the' <<<"$out")")"
FAKE_NO_ENTITLEMENT=1 SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/mac run "$h" --no-setup
check "warns when emu lacks the hypervisor entitlement" "$(is contains "$out" "lacks the com.apple.security.hypervisor entitlement")"
FAKE_QUARANTINED=1 SIMEE_VERSION=1.0.0 SIMEE_RELEASE_URL=file://$work/mac run "$h" --no-setup
check "fails when a file stays quarantined" "$(is test "$rc" -ne 0)"
check "  and says how to clear it" "$(is contains "$out" "xattr -d com.apple.quarantine")"

if [ "$fails" -gt 0 ]; then
  echo "test-install: $fails failed"
  exit 1
fi
echo "test-install: all passed"
