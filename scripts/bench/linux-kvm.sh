#!/usr/bin/env bash
# Linux with KVM (GitHub's x86_64 Ubuntu runner): boot, memory, idle CPU, screenshot, frame pacing.
#
#   scripts/bench/linux-kvm.sh [--image DIR | --api N [--tag TAG]] [--cores N] [--ram MB] [--gpu MODE]
#                              [--arms "emu stock"] [--lcd WxH@DPI] [--port N] [--settle S] [--window S]
#                              [--shots N] [--jank N] [--budget MIN] [--dry-run] [--no-quiet-gate] [--rounds N] [--quick]
#                              [--out DIR]
#
# Each arm gets a new AVD every round (emu -create-avd -no-golden, --cores vCPUs (4), --ram MB
# (2048)), booted with `-accel on` (KVM or fail, so a run that fell back to TCG is an error, never
# a slow number), then:
#   cold boot    the AVD's first boot: seconds until adb lists the device and until
#                sys.boot_completed, peak RSS of the process tree
#   warm boot    a second boot of the same AVD (the stock emulator with -no-snapshot-load, so both
#                do a full boot), the same two times, then, once --settle s (60) have passed:
#   memory       RSS and PSS of the emulator and everything under it (/proc/<pid>/smaps_rollup), MB
#   idle CPU     the tree's user + system CPU over the next --window s (60), as % of one core
#   screenshot   --shots (30) `simee screenshot` calls (emu only), each a process of its own through
#                the display socket: p50 and p95 in ms; the same for `adb exec-out screencap -p`
#                (every arm)
#   frame pacing scripts/android-jank.sh: 10 launcher app-drawer swipes up and down, then the
#                launcher's `dumpsys gfxinfo`: janky frames %, frame time p50/p90/p99; in the first
#                --jank rounds only (every round by default; 0 for none: about 45 s an arm)
# then deletes the AVD. --rounds defaults to 5 here (lib.sh's default is 3). The runner's host
# profile (lscpu, memory, /dev/kvm, load) is recorded before anything is measured and merged into
# the result JSON under "runner". Also written beside it: linux-kvm-summary.md, the table.
#
# Arms: `emu` (the default; its column is `emu-kvm`) and `stock`, the SDK emulator at
# $ANDROID_HOME/emulator/emulator (column `SDK emulator`). With both, each round runs every
# arm in turn, the order alternating from round to round (emu, stock; stock, emu; ...), so drift on
# the runner falls on both arms alike. --api/--tag pick system-images/android-N/TAG/x86_64 (TAG
# default); --gpu MODE passes -gpu MODE to every arm's boots (emu renders on SwiftShader in software
# mode either way; the stock emulator picks its own renderer without it).
#
# --budget MIN: a wall-clock budget for the rounds (0, the default: none). A round is started only
# when the time used plus the longest round so far fits in MIN, so a slow cell stops at fewer
# rounds than --rounds, measured, instead of being cut off by the job's timeout; the first round
# always runs. Every finished round is written to the result file (the JSON and linux-kvm-summary.md)
# as it ends, so a run that is cancelled or times out anyway keeps the rounds it finished, and
# summarize.py check judges them: fewer than 3 are not publishable, as ever. A call that hangs
# (simee screenshot, adb screencap, the jank run) is killed after BENCH_CALL_TIMEOUT s (60) and
# counts as a failed call.
#
# --dry-run prints the plan (what would run, with which ports, image and timings) and exits before
# building or booting anything. --no-quiet-gate skips the quiet-host gate (scripts/bench/quiet.sh,
# when it exists): a hosted runner is never idle, so the workflow passes it and the load is
# recorded instead; these numbers are labeled "GitHub runner", never mixed into a quiet-host row.
#
# Defaults: --image system-images/android-36/default/x86_64 (emu -provision 36 -tag default -abi
# x86_64), --lcd 720x1280@320, --port 5700 (adb 5701; ports 5700 and up). Needs an x86_64 Linux host
# with a usable /dev/kvm, QEMU 11 or newer ($EMU_QEMU) and the renderer, as
# .github/workflows/software-mode.yml sets them up. Run by .github/workflows/bench-linux.yml (emu
# only) and .github/workflows/bench-linux-matrix.yml (both arms, one configuration per job).
# Reproduces docs/research/linux-kvm-bench.md.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/default/x86_64
lcd=720x1280@320
port=5700
settle=60
window=60
shots=30
jank=""
api=""
tag=default
cores=4
ram=2048
gpu=""
arms=emu
dry=0
budget=0
BENCH_ROUNDS=5
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --lcd)
      lcd=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --window)
      window=$2
      shift 2
      ;;
    --shots)
      shots=$2
      shift 2
      ;;
    --jank)
      jank=$2
      shift 2
      ;;
    --api)
      api=$2
      shift 2
      ;;
    --tag)
      tag=$2
      shift 2
      ;;
    --cores)
      cores=$2
      shift 2
      ;;
    --ram)
      ram=$2
      shift 2
      ;;
    --gpu)
      gpu=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --budget)
      budget=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  settle=10
  window=10
  shots=5
fi
[ -n "$jank" ] || jank=$BENCH_ROUNDS
for v in port settle window shots jank cores ram budget; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
if [ -n "$api" ]; then
  case $api in *[!0-9.]*) bench_die "--api $api: expected an API level such as 35" ;; *) ;; esac
  case $tag in '' | *[!a-z0-9_]*) bench_die "--tag $tag: expected an image tag such as default or google_apis" ;; *) ;; esac
  image=system-images/android-$api/$tag/x86_64
fi
case $gpu in *[!a-z0-9_]*) bench_die "--gpu $gpu: expected a mode such as swiftshader_indirect" ;; *) ;; esac
read -r -a arm_list <<<"$arms"
[ ${#arm_list[@]} -gt 0 ] || bench_die "--arms needs emu, stock or both"
for a in "${arm_list[@]}"; do
  case $a in emu | stock) ;; *) bench_die "--arms: $a is not emu or stock" ;; esac
done
[ "$port" -ge 5700 ] || bench_die "--port $port: benchmarks use ports 5700 and up"
bench_refuse_protected_port "$port"

if [ "$dry" = 1 ]; then
  cat <<EOF
linux-kvm.sh plan (dry run: nothing is built, created or booted)
  image         $image
  arms          ${arm_list[*]}$([ ${#arm_list[@]} -gt 1 ] && echo " (order alternating each round: ${arm_list[*]}, then reversed)")
  AVD           bench-kvm-<pid>-<round>-<arm>, one per arm per round: emu -create-avd -no-golden -cores $cores -memory $ram -lcd $lcd
  ports         console $port, adb $((port + 1))
  rounds        $BENCH_ROUNDS$([ "$budget" -gt 0 ] && echo ", fewer when ${budget} min would be exceeded (the longest round so far must fit)")
  accel         -accel on (KVM or fail)$([ -n "$gpu" ] && echo "; -gpu $gpu on every arm")
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh, when present)" || echo "off (--no-quiet-gate): load is recorded, not gated")
  each round    1. cold boot to sys.boot_completed (adb listing time, peak RSS)
                2. stop, warm boot of the same AVD (same two times)
                3. settle ${settle} s, then RSS and PSS of the process tree
                4. idle host CPU over ${window} s
                5. ${shots} x simee screenshot (emu), ${shots} x adb screencap (every arm): p50, p95
                6. scripts/android-jank.sh: janky %, frame time p50/p90/p99 (rounds 1 to $jank)
                7. stop (console kill, then SIGINT/SIGTERM by recorded PID), delete the AVD
  results       $BENCH_OUT/linux-kvm-<time>.json (+ linux-kvm-summary.md)
  runner profile  $(uname -m) $(getconf _NPROCESSORS_ONLN) CPUs, load $(load1), /dev/kvm $([ -e /dev/kvm ] && echo present || echo absent)
EOF
  exit 0
fi

[ "$(uname -s)" = Linux ] || bench_skip "needs Linux with /dev/kvm"
if ! { [ -r /dev/kvm ] && [ -w /dev/kvm ]; }; then bench_skip "no usable /dev/kvm (the workflow's enable-kvm step opens it)"; fi
android_env
image_dir "$image"
case " ${arm_list[*]} " in *" stock "*) stock_ready ;; *) ;; esac
android_port "$port"
bench_start linux-kvm
emu_ready
simee_ready

# The runner's profile, before the first measurement. Everything is read from /proc, /sys and lscpu.
profile="$BENCH_WORK/runner.json"
python3 -I - "$profile" <<'EOF'
import json, os, subprocess, sys

def sh(*cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.SubprocessError):
        return ''

lscpu = {}
for line in sh('lscpu').splitlines():
    k, _, v = line.partition(':')
    lscpu[k.strip()] = v.strip()
mem = {}
for line in open('/proc/meminfo'):
    k, _, v = line.partition(':')
    mem[k] = int(v.split()[0])
kvm = os.path.exists('/dev/kvm')
p = {
    'runner_name': os.environ.get('RUNNER_NAME', ''),
    'runner_image': os.environ.get('ImageVersion', ''),
    'github_run_url': (f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
                       if os.environ.get('GITHUB_RUN_ID') else ''),
    'cpu_model': lscpu.get('Model name', ''),
    'arch': lscpu.get('Architecture', ''),
    'cpus': os.cpu_count(),
    'threads_per_core': lscpu.get('Thread(s) per core', ''),
    'hypervisor_vendor': lscpu.get('Hypervisor vendor', ''),
    'mem_total_gb': round(mem.get('MemTotal', 0) / 2**20, 1),
    'mem_available_gb': round(mem.get('MemAvailable', 0) / 2**20, 1),
    'kvm_device': kvm,
    'kernel': os.uname().release,
    'load_avg': open('/proc/loadavg').read().split()[:3],
    'top_cpu_processes': sh('ps', '-eo', 'pcpu,comm', '--sort=-pcpu').splitlines()[1:6],
}
json.dump(p, open(sys.argv[1], 'w'), indent=1)
print(json.dumps(p))
EOF
bench_log "runner profile recorded (load $(load1))"

# The arms' columns: emu keeps `emu-kvm`, the name the nightly history records.
label_of() {
  if [ "$1" = stock ]; then echo "SDK emulator"; else echo emu-kvm; fi
}
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# pss_mb PID...: proportional set size of each process and its descendants, MB.
pss_mb() {
  local p
  for p in $(tree_pids "$@"); do
    [ -r "/proc/$p/smaps_rollup" ] && awk '/^Pss:/ { s += $2 } END { print s + 0 }' "/proc/$p/smaps_rollup"
  done | awk '{ s += $1 } END { printf "%d\n", s / 1024 }'
}
# pct P: the P-th percentile (linear interpolation) of the numbers on stdin, one per line.
pct() {
  sort -n | awk -v p="$1" '{ v[NR] = $1 } END { if (!NR) exit; r = (NR - 1) * p / 100; lo = int(r); hi = (lo + 1 < NR) ? lo + 1 : lo; printf "%.1f\n", v[lo + 1] + (v[hi + 1] - v[lo + 1]) * (r - lo) }'
}
# time_calls N CMD...: runs CMD N times (output discarded) and prints each call's wall ms, one per line.
time_calls() {
  local n=$1 i t0 bad=0
  shift
  for i in $(seq 1 "$n"); do
    t0=$(now)
    if ! with_timeout "$@" >/dev/null 2>&1; then
      echo "$*: failed" >&2
      # A wedged guest answers none of them: don't wait out every call.
      bad=$((bad + 1))
      [ "$bad" -lt 3 ] || break
      continue
    fi
    bad=0
    since "$t0" 4 | awk '{ printf "%.1f\n", $1 * 1000 }'
  done
}
gpu_args=()
[ -n "$gpu" ] && gpu_args=(-gpu "$gpu")
# boot ARM AVD PHASE: one boot with `-accel on`; records its two times and peak RSS under PHASE.
# Returns 1 on no boot.
boot() {
  local arm=$1 avd=$2 phase=$3 label how extra=() log
  label=$(label_of "$arm")
  how="emu${EMU_QEMU:+:EMU_QEMU=$EMU_QEMU}"
  if [ "$arm" = stock ]; then
    how=stock
    [ "$phase" = warm ] && extra=(-no-snapshot-load)
  fi
  log="$BENCH_WORK/$phase-$BENCH_ROUND-$arm.log"
  if ! android_boot "$how" "$avd" "$port" "$log" -accel on ${gpu_args[@]+"${gpu_args[@]}"} ${extra[@]+"${extra[@]}"}; then
    bench_sample "$label" "$phase boot: launch until sys.boot_completed, s" failed
    android_stop "$BOOT_PID" "$port"
    return 1
  fi
  [ "$arm" = stock ] || grep -q 'guest CPU on KVM' "$log" || bench_log "round $BENCH_ROUND $phase: no 'guest CPU on KVM' line in the log"
  bench_sample "$label" "$phase boot: launch until sys.boot_completed, s" "$BOOT_S"
  bench_sample "$label" "$phase boot: launch until adb lists the device, s" "$ADB_S"
  bench_sample "$label" "$phase boot: peak RSS of the process tree, MB" "$PEAK_RSS_MB"
  return 0
}
# measure ARM: one round of one arm, on a new AVD of its own that is deleted at the end.
measure() {
  local arm=$1 label avd kind n c0 c1 u0 u1 jank_line
  label=$(label_of "$arm")
  avd="bench-kvm-$$-$BENCH_ROUND-$arm"
  avd_create "$avd" "$IMAGE_DIR" -cores "$cores" -memory "$ram" -lcd "$lcd"
  if boot "$arm" "$avd" cold; then android_stop "$BOOT_PID" "$port"; fi
  if ! boot "$arm" "$avd" warm; then
    avd_delete "$avd"
    return 0
  fi
  bench_log "round $BENCH_ROUND $arm: settling ${settle} s"
  sleep "$settle"
  bench_sample "$label" "memory: RSS of the process tree, MB" "$(rss_mb "$BOOT_PID")"
  bench_sample "$label" "memory: PSS of the process tree, MB" "$(pss_mb "$BOOT_PID")"
  # Idle host CPU: CPU seconds of the tree over the window, as % of one core (wall time from /proc/uptime).
  c0=$(cpu_s "$BOOT_PID")
  u0=$(cut -d' ' -f1 /proc/uptime)
  sleep "$window"
  c1=$(cpu_s "$BOOT_PID")
  u1=$(cut -d' ' -f1 /proc/uptime)
  bench_sample "$label" "idle host CPU over ${window} s, % of one core" \
    "$(awk -v a="$c0" -v b="$c1" -v t0="$u0" -v t1="$u1" 'BEGIN { printf "%.1f", (b - a) * 100 / (t1 - t0) }')"
  # `simee screenshot` reads emu's display socket, so it is measured on emu only; adb on every arm.
  : >"$BENCH_WORK/shots-simee.txt"
  if [ "$arm" = emu ]; then
    # A first call warms the path (the server's first frame); it isn't counted.
    with_timeout "$BENCH_SIMEE" screenshot "$avd" "$BENCH_WORK/shot.png" >/dev/null 2>&1
    time_calls "$shots" "$BENCH_SIMEE" screenshot "$avd" "$BENCH_WORK/shot.png" >"$BENCH_WORK/shots-simee.txt"
  fi
  time_calls "$shots" "$BENCH_ADB" -s "emulator-$port" exec-out screencap -p >"$BENCH_WORK/shots-adb.txt"
  for kind in simee adb; do
    [ "$kind" = simee ] && [ "$arm" != emu ] && continue
    n=$(wc -l <"$BENCH_WORK/shots-$kind.txt")
    if [ "$n" -gt 0 ]; then
      bench_sample "$label" "screenshot via $kind: p50, ms" "$(pct 50 <"$BENCH_WORK/shots-$kind.txt")"
      bench_sample "$label" "screenshot via $kind: p95, ms" "$(pct 95 <"$BENCH_WORK/shots-$kind.txt")"
    else
      bench_sample "$label" "screenshot via $kind: p50, ms" failed
    fi
  done
  if [ "$BENCH_ROUND" -le "$jank" ]; then
    jank_line=$(ANDROID_HOME=$BENCH_SDK BENCH_CALL_TIMEOUT=${BENCH_JANK_TIMEOUT:-300} with_timeout "$BENCH_REPO/scripts/android-jank.sh" "emulator-$port" "$BOOT_PID" 2>/dev/null | tail -1)
    bench_log "round $BENCH_ROUND $arm jank: $jank_line"
    bench_sample "$label" "janky frames, %" "$(field janky_pct "$jank_line")"
    bench_sample "$label" "frame time p50, ms" "$(field p50 "$jank_line")"
    bench_sample "$label" "frame time p90, ms" "$(field p90 "$jank_line")"
    bench_sample "$label" "frame time p99, ms" "$(field p99 "$jank_line")"
    bench_sample "$label" "frames rendered" "$(field frames "$jank_line")"
  fi
  android_stop "$BOOT_PID" "$port"
  avd_delete "$avd"
}

# write_result [NOTE]: the result of the rounds finished so far, written (JSON, host record, summary
# table) after every round and again at the end, to one file. Prints the table.
write_result() {
  local columns="" arm pacing config table result
  for arm in "${arm_list[@]}"; do columns="${columns:+$columns,}$(label_of "$arm")"; done
  if [ "$jank" -ge "$BENCH_ROUNDS" ]; then pacing="every round"; elif [ "$jank" = 0 ]; then pacing="no round"; else pacing="rounds 1 to $jank"; fi
  config="$IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), $lcd, $cores vCPUs, $ram MB${gpu:+, -gpu $gpu}"
  # Not in a command substitution: that subshell would lose BENCH_RESULT, which names the file.
  bench_checkpoint "$columns" "GitHub runner, Linux with KVM (-accel on); image $config; ${settle} s settle, ${window} s idle window, ${shots} screenshots per round, frame pacing in $pacing. Not comparable with a quiet-host row.${1:+ $1}" >"$BENCH_WORK/table.txt"
  table=$(<"$BENCH_WORK/table.txt")
  result=$BENCH_RESULT
  python3 -I - "$result" "$profile" <<'EOF'
import json, os, sys
r = json.load(open(sys.argv[1]))
r['runner'] = json.load(open(sys.argv[2]))
tmp = sys.argv[1] + '.tmp'
json.dump(r, open(tmp, 'w'), indent=1)
os.replace(tmp, sys.argv[1])
EOF
  {
    echo "### Linux with KVM (GitHub runner)"
    echo
    printf '%s\n' "$table"
  } >"$BENCH_OUT/linux-kvm-summary.md"
  printf '%s\n' "$table"
}

# The rounds. With --budget, a round starts only when the longest round so far still fits.
started=$SECONDS
longest=0
done_rounds=0
stopped=""
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  if ! bench_budget_allows "$budget" $((SECONDS - started)) "$longest" "$done_rounds"; then
    stopped="Stopped after $done_rounds of $BENCH_ROUNDS rounds: the ${budget} min budget leaves no room for another (the longest round took $((longest / 60)) min $((longest % 60)) s)."
    bench_log "$stopped"
    break
  fi
  round_start=$SECONDS
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for arm in "${order[@]}"; do measure "$arm"; done
  done_rounds=$BENCH_ROUND
  [ $((SECONDS - round_start)) -le "$longest" ] || longest=$((SECONDS - round_start))
  # A partial result, in case the job is cancelled or times out before the next round ends.
  if [ "$BENCH_ROUND" -lt "$BENCH_ROUNDS" ]; then
    write_result "PARTIAL: $BENCH_ROUND of $BENCH_ROUNDS rounds finished when this was written." >/dev/null
  fi
done

write_result "$stopped"
bench_log "result: $BENCH_RESULT"

# A run that measured nothing must not look green: every arm needs a number from at least one
# round (a failed or empty cell is not one) for every metric it measures, and some boot must have
# succeeded.
missing=()
for arm in "${arm_list[@]}"; do
  label=$(label_of "$arm")
  metrics=("cold boot: launch until sys.boot_completed, s" "warm boot: launch until sys.boot_completed, s"
    "memory: RSS of the process tree, MB" "memory: PSS of the process tree, MB"
    "idle host CPU over ${window} s, % of one core" "screenshot via adb: p50, ms")
  [ "$arm" = emu ] && metrics+=("screenshot via simee: p50, ms")
  [ "$jank" -gt 0 ] && metrics+=("frame time p50, ms")
  for metric in "${metrics[@]}"; do
    awk -F'\t' -v a="$label" -v m="$metric" '$2 == a && $3 == m && $4 ~ /^-?[0-9.]+$/ { ok = 1 } END { exit !ok }' "$BENCH_SAMPLES" ||
      missing+=("$metric ($label)")
  done
done
if [ ${#missing[@]} -gt 0 ]; then
  printf 'linux-kvm.sh: no sample in any round for: %s\n' "${missing[@]}" >&2
  exit 1
fi
