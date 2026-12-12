#!/usr/bin/env bash
# One run of emu on an arm64 Linux host with KVM (#2240): what the host is, whether the KVM backend
# boots, and how Android boots on it. Meant to run once per host kind (a Lima VM on an M3+ Mac,
# Graviton, Axion, Ampere), not as a recurring job.
#
#   scripts/arm64-kvm-run.sh [--apis "36 33 30"] [--rounds N] [--no-quiet-gate] [--skip-deps]
#                            [--skip-smoke] [--kind NAME] [--out DIR]
#
# On a fresh Ubuntu 24.04 arm64 host, from a checkout of simee:
#   1. host.txt      uname, lscpu, memory, the GIC and KVM lines of the kernel log, whether this is
#                    a VM (systemd-detect-virt) and `emu -accel-check`; profile.json from
#                    scripts/bench/host-profile.sh.
#   2. deps          apt packages for the build and the distro `adb` (Google ships no arm64 Linux
#                    platform-tools: #2236, #2237, #2238), and rustup with the pinned toolchain.
#   3. smoke         scripts/kvm-smoke.sh --native: a Linux guest on the stock board under KVM.
#   4. per API       `emu -provision API -no-renderer` (no arm64 Linux renderer yet: #2239), then
#                    scripts/bench/android-boot.sh --arms emu: cold and warm boots to
#                    sys.boot_completed, peak RSS and the guest microbenchmarks, --rounds rounds.
#                    A KVM boot is refused without `emu -no-renderer` (#2239), so the boot step
#                    fails fast until a renderer exists for arm64 Linux; the smoke step is unaffected.
# Everything lands in <out>/arm64-kvm-<kind>-<time>/ (out: bench/results), with summary.md.
#
# The SDK is $ANDROID_HOME (default ~/Android/Sdk). Until #2236 lands, `emu -provision` installs
# Google's x86_64 adb here; this script replaces it with a link to the distro's arm64 adb and says
# so in host.txt. --kind names the host in the directory (default: the DMI product name, else the
# virt kind). Exits non-zero when a step fails; later steps still run where they can.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1

argv=("$@")
apis="36 33 30"
rounds=3
gate=()
skip_deps=0
skip_smoke=0
kind=""
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --apis)
      apis=$2
      shift
      ;;
    --rounds)
      rounds=$2
      shift
      ;;
    --no-quiet-gate) gate=(--no-quiet-gate) ;;
    --skip-deps) skip_deps=1 ;;
    --skip-smoke) skip_smoke=1 ;;
    --kind)
      kind=$2
      shift
      ;;
    --out)
      out=$2
      shift
      ;;
    -h | --help)
      sed -n '2,22p' "$0"
      exit 0
      ;;
    *)
      echo "arm64-kvm-run: unknown option $1" >&2
      exit 2
      ;;
  esac
  shift
done

[ "$(uname -s)-$(uname -m)" = Linux-aarch64 ] || {
  echo "arm64-kvm-run: needs an arm64 Linux host" >&2
  exit 2
}
repo=$(cd "$(dirname "$0")/.." && pwd)
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Android/Sdk}
export ANDROID_SDK_ROOT=$ANDROID_HOME
virt=$(systemd-detect-virt 2>/dev/null || echo unknown)
if [ -z "$kind" ]; then
  kind=$(tr ' /' '--' </sys/class/dmi/id/product_name 2>/dev/null | tr -cd 'A-Za-z0-9._-' || true)
  [ -n "$kind" ] || kind=$virt
fi
dir=${out:-$repo/bench/results}/arm64-kvm-$kind-$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$dir"
status=0
step() { printf '\n== %s\n' "$*" | tee -a "$dir/steps.log"; }
fail() {
  echo "FAILED: $*" | tee -a "$dir/steps.log"
  status=1
}

if [ $skip_deps = 0 ]; then
  step deps
  sudo apt-get update -q >/dev/null
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends \
    build-essential pkg-config clang curl unzip python3 perl dpkg-dev git adb file libssl-dev \
    2>&1 | cat >>"$dir/deps.log" || fail "apt-get install (deps.log)"
  if ! command -v cargo >/dev/null && [ ! -x "$HOME/.cargo/bin/cargo" ]; then
    curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none >>"$dir/deps.log" 2>&1 || fail rustup
  fi
fi
export PATH=$HOME/.cargo/bin:$PATH

# emu needs /dev/kvm without root: join its group and rerun under it (no new login needed).
if [ -e /dev/kvm ] && ! { [ -r /dev/kvm ] && [ -w /dev/kvm ]; }; then
  if [ -z "${ARM64_KVM_REEXEC:-}" ] && sudo -n usermod -aG "$(stat -c %G /dev/kvm)" "$USER" 2>/dev/null; then
    echo "added $USER to $(stat -c %G /dev/kvm); rerunning under it" | tee -a "$dir/steps.log"
    rm -rf "$dir"
    exec sg "$(stat -c %G /dev/kvm)" -c "ARM64_KVM_REEXEC=1 $(printf '%q ' "$0" "${argv[@]}") --skip-deps"
  fi
  fail "this user can't open /dev/kvm: sudo usermod -aG $(stat -c %G /dev/kvm) \$USER, log in again, rerun"
  exit 1
fi

step build
(cd "$repo" && cargo build --release --locked -p simee-emu) >"$dir/build.log" 2>&1 || { fail "cargo build (build.log)"; }
emu=${CARGO_TARGET_DIR:-$repo/target}/release/emu

step host
{
  echo "date: $(date -u +%FT%TZ)"
  echo "kind: $kind"
  echo "virt: $virt"
  echo "uname: $(uname -a)"
  echo "commit: $(git -C "$repo" rev-parse HEAD 2>/dev/null)"
  echo
  lscpu
  echo
  free -m
  echo
  echo "kernel log (kvm, gic, el2):"
  sudo dmesg 2>/dev/null | grep -iE 'kvm|gic|el2|hyp mode' || journalctl -k -b 2>/dev/null | grep -iE 'kvm|gic|el2|hyp mode'
  echo
  ls -l /dev/kvm 2>&1
  echo
  echo "emu -accel-check:"
  "$emu" -accel-check 2>&1
} >"$dir/host.txt" 2>&1
"$repo/scripts/bench/host-profile.sh" >"$dir/profile.json" 2>>"$dir/steps.log" || true

if [ $skip_smoke = 0 ]; then
  step "kvm-smoke --native"
  if (cd "$repo" && scripts/kvm-smoke.sh --native) >"$dir/kvm-smoke.log" 2>&1; then
    echo ok | tee -a "$dir/steps.log"
  else
    fail "kvm-smoke (kvm-smoke.log)"
  fi
fi

# The adb this host can run: Google's platform-tools archive is x86_64 only (#2236).
fix_adb() {
  local a=$ANDROID_HOME/platform-tools/adb
  if [ -e "$a" ] && ! grep -q aarch64 <<<"$(file -L "$a")"; then
    mv "$a" "$a.x86_64" && ln -s "$(command -v adb)" "$a"
    echo "adb: replaced Google's x86_64 adb with a link to $(command -v adb) ($(adb version | head -1)) (#2236)" | tee -a "$dir/host.txt" "$dir/steps.log"
  elif [ ! -e "$a" ]; then
    mkdir -p "$(dirname "$a")" && ln -s "$(command -v adb)" "$a"
  fi
}

for api in $apis; do
  step "API $api: provision"
  "$emu" -provision "$api" -no-renderer >"$dir/provision-$api.log" 2>&1 || {
    fail "provision $api (provision-$api.log)"
    continue
  }
  fix_adb
  step "API $api: boot"
  "$repo/scripts/bench/android-boot.sh" --arms emu --rounds "$rounds" ${gate[@]+"${gate[@]}"} \
    --image "system-images/android-$api/google_apis/arm64-v8a" --out "$dir/api-$api" \
    >"$dir/boot-$api.log" 2>&1 || fail "android-boot API $api (boot-$api.log)"
  tail -30 "$dir/boot-$api.log" >>"$dir/steps.log"
done

step summary
{
  echo "# arm64 KVM run: $kind ($virt), $(date -u +%F)"
  echo
  echo '```'
  sed -n '1,4p' "$dir/host.txt"
  grep -E 'Model name|^CPU\(s\)' "$dir/host.txt"
  echo '```'
  echo
  grep -E '^(== |FAILED|ok$|adb:)' "$dir/steps.log" | sed 's/^/- /'
  for f in "$dir"/api-*/*.md; do [ -e "$f" ] && {
    echo
    cat "$f"
  }; done
  echo
  for j in "$dir"/api-*/*[0-9].json; do
    [ -e "$j" ] || continue
    v=$(python3 -I "$repo/scripts/bench/summarize.py" check "$j" 2>&1) || status=1
    echo "- ${v/$j/$(basename "$j")}"
  done
} >"$dir/summary.md"
cat "$dir/summary.md"
echo "results: $dir"
exit $status
