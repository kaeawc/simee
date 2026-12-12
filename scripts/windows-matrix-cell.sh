#!/usr/bin/env bash
# One cell of windows-matrix.yml: provisions the x86_64 system image of one (tag, API level) with
# `emu -provision` (uncached: docs/development.md "CI cache"), boots its `kernel-ranchu` with
# `x86_boot` under the Windows Hypervisor Platform and records how far it got. Reporting only: the
# exit status is 0 whatever the cell reached, so a cell that doesn't boot yet never fails the run;
# a cell the script can't run at all (bad arguments) exits 2.
#
#   scripts/windows-matrix-cell.sh <tag> <api> <out dir> [emu.exe] [x86_boot.exe]
#   scripts/windows-matrix-cell.sh --timed-out <tag> <api> <out dir>
#
# The second form runs after the first in the workflow (`if: always()`): when the first was killed
# by its step's time limit it left no row, or only the "booting" one written once the image was
# provisioned, and this writes the cell as `timed-out` (keeping which part hung in its stage).
# Writes <out dir>/<tag>-<api>.tsv (one line, see windows-matrix-summary.sh for its fields) and
# <out dir>/<tag>-<api>.log (the provisioning output and the serial console).
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
if [[ "${1:-}" == "--timed-out" ]]; then
  tag="${2:?usage: windows-matrix-cell.sh --timed-out <tag> <api> <out dir>}"
  api="${3:?missing API level}"
  out="${4:?missing out dir}"
  mkdir -p "$out"
  f="$out/$tag-$api.tsv"
  if [[ ! -f "$f" ]]; then
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$tag" "$api" "timed-out" "provisioning" "-" "$tag-$api" >"$f"
  elif IFS=$'\t' read -r _ _ _ stage _ <"$f" && [[ "$stage" == booting ]]; then
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$tag" "$api" "timed-out" "boot (image provisioned)" "-" "$tag-$api" >"$f"
  fi
  exit 0
fi
tag="${1:?usage: windows-matrix-cell.sh <tag> <api> <out dir> [emu] [x86_boot]}"
api="${2:?missing API level}"
out="${3:?missing out dir}"
emu="${4:-target/release/emu.exe}"
boot="${5:-target/release/examples/x86_boot.exe}"
here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$out"
id="$tag-$api"
log="$out/$id.log"
: >"$log"

record() { # <provision> <stage> <seconds>
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$tag" "$api" "$1" "$2" "$3" "$id" >"$out/$id.tsv"
}

start=$SECONDS
prov="$("$emu" -provision "$api" -tag "$tag" -abi x86_64 -no-renderer 2>&1)"
prc=$?
printf '== emu -provision %s -tag %s -abi x86_64 (exit %s)\n%s\n' "$api" "$tag" "$prc" "$prov" >>"$log"
if ((prc != 0)); then
  if grep -q "no package '" <<<"$prov"; then
    record "no-image" "-" "$((SECONDS - start))"
  else
    record "failed" "-" "$((SECONDS - start))"
  fi
  exit 0
fi

# The SDK location is ANDROID_HOME (the workflow sets it), as emu reads it.
kernel="$(cygpath -u "${ANDROID_HOME:?ANDROID_HOME is not set}" 2>/dev/null || echo "$ANDROID_HOME")/system-images/android-$api/$tag/x86_64/kernel-ranchu"
if [[ ! -f "$kernel" ]]; then
  # A level with an extension version (android-36.1) or a suffix lands in another directory.
  kernel="$(find "$(cygpath -u "$ANDROID_HOME" 2>/dev/null || echo "$ANDROID_HOME")/system-images" -path "*/$tag/x86_64/kernel-ranchu" 2>/dev/null | sort | tail -n 1)"
fi
if [[ -z "$kernel" || ! -f "$kernel" ]]; then
  echo "no kernel-ranchu under the provisioned image" >>"$log"
  record "no-kernel" "-" "$((SECONDS - start))"
  exit 0
fi

# Left behind if the step is killed while the guest runs: --timed-out reads it.
record "ok" "booting" "$((SECONDS - start))"
booted=$SECONDS
"$boot" "$kernel" --timeout 120 --mem 1024 --expect simee-x86-boot-ok --expect 'ttyS0 at I/O 0x3f8' >>"$log" 2>&1
brc=$?
stage="$(bash "$here/x86-boot-stage.sh" "$log" | sed -n 's/^furthest stage: //p')"
record "ok" "${stage:-none} (x86_boot exit $brc)" "$((SECONDS - booted))"
exit 0
