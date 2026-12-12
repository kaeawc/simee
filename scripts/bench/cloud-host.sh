#!/usr/bin/env bash
# One command for a cloud agent's VM (a Claude cloud session, a Hive worker, a CI runner): what the
# host is, and what simee's software mode does on it. #454, docs/research/cloud-hosts.md.
#
#   scripts/bench/cloud-host.sh [--kind NAME] [--skip-boot] [--skip-encode] [--plan]
#                               [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
#                               [-- SOFT-HOST OPTIONS]
#
# Writes everything into one directory, <out>/cloud-host-<kind>-<time>/ (out: bench/results):
#   env.json         what kind of host this is (--kind, or detected: claude-cloud from
#                    CLAUDE_CODE_REMOTE, github-actions from GITHUB_ACTIONS, else unknown), the
#                    host's uptime at the start and the end and the run's wall time (a lower bound
#                    on how long a session may run), and the network: the pinned QEMU tarball
#                    (the version and SHA-256 soft-host.sh and software-mode.yml pin) downloaded
#                    once, its seconds and MB/s, and whether its SHA-256 matched.
#   profile.json     scripts/bench/host-profile.sh at the start (and profile-end.json at the end):
#                    the host record plus CPU flags, disk, /dev/kvm, GPU, cgroup limits, steal and
#                    the container backend's prerequisites (#210).
#   soft-host-*.json scripts/bench/soft-host.sh --build-qemu: the release build, QEMU from its pinned
#                    tarball, the image (`emu -provision`: Google's repository, SHA-1 checked), cold
#                    and warm software-mode boots, peak and settled RSS, idle CPU, screenshot and
#                    tap latency. Options after `--` go to it (--memory, --image, --port, ...).
#   encode-linux-*.json  scripts/bench/encode-linux.sh: the OpenH264 encoder `stream_start` runs on
#                    Linux (#390, #263), on synthetic screens. --skip-encode leaves it out.
#   summary.md       the fingerprint as a table, each benchmark's table, and
#                    `summarize.py check`'s verdict per result: paste it into a PR or an issue.
# --rounds, --quick and --no-quiet-gate go to both benchmarks. --skip-boot builds only (no QEMU, no
# image, no boot). --plan prints the kind and the commands, and runs nothing.
#
# The VM's load is the agent's own: start this as one background command and do nothing else in
# the VM until it exits. Each benchmark waits for the quiet-host gate (scripts/bench/quiet.sh)
# before every phase and exits 4 when the host stays busy; this script then stops and exits 4.
# It exits 1 when a result is not publishable (docs/research/bench-protocol.md), 3 when soft-host.sh
# skips (it says why; nothing was measured), soft-host.sh's or encode-linux.sh's own code when one
# fails (2: usage or a build, boot or provisioning error), else 0. The Network row of summary.md is
# one ungated download: it says the host reaches the network, and is not a publishable number.
# A full run (3 rounds) takes about two hours on 4 vCPUs and needs about 20 GB free.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
dir=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$dir/../.." && pwd)
out=${BENCH_OUT:-$repo/bench/results}
kind=
plan=0
skip_encode=0
pass=()
soft=()
while [ $# -gt 0 ]; do
  case $1 in
    --kind)
      [ $# -ge 2 ] || {
        echo "cloud-host.sh: --kind needs a name" >&2
        exit 2
      }
      kind=$2
      shift 2
      ;;
    --skip-boot)
      soft+=(--skip-boot)
      shift
      ;;
    --skip-encode)
      skip_encode=1
      shift
      ;;
    --plan)
      plan=1
      shift
      ;;
    --rounds)
      [ $# -ge 2 ] || {
        echo "cloud-host.sh: --rounds needs a number" >&2
        exit 2
      }
      pass+=(--rounds "$2")
      shift 2
      ;;
    --quick | --no-quiet-gate)
      pass+=("$1")
      shift
      ;;
    --out)
      [ $# -ge 2 ] || {
        echo "cloud-host.sh: --out needs a directory" >&2
        exit 2
      }
      out=$2
      shift 2
      ;;
    --)
      shift
      soft+=("$@")
      break
      ;;
    -h | --help)
      awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
      exit 0
      ;;
    *)
      echo "cloud-host.sh: unknown option $1 (--help lists them; soft-host.sh's go after --)" >&2
      exit 2
      ;;
  esac
done
if [ -z "$kind" ]; then
  if [ "${CLAUDE_CODE_REMOTE:-}" = true ]; then
    kind=claude-cloud
  elif [ "${GITHUB_ACTIONS:-}" = true ]; then
    kind=github-actions
  else
    kind=unknown
  fi
fi
case $kind in
  '' | *[!a-z0-9-]*)
    echo "cloud-host.sh: --kind is lowercase letters, digits and dashes" >&2
    exit 2
    ;;
  *) ;;
esac
stamp=$(date -u +%Y%m%d-%H%M%S)
run="$out/cloud-host-$kind-$stamp"
soft_cmd=("$dir/soft-host.sh" --build-qemu --out "$run" ${pass[@]+"${pass[@]}"} ${soft[@]+"${soft[@]}"})
enc_cmd=("$dir/encode-linux.sh" --out "$run" ${pass[@]+"${pass[@]}"})
if [ "$plan" = 1 ]; then
  echo "kind: $kind"
  echo "out: $run"
  echo "profile: $dir/host-profile.sh --window 5"
  echo "soft-host: ${soft_cmd[*]}"
  if [ "$skip_encode" = 1 ]; then echo "encode: skipped"; else echo "encode: ${enc_cmd[*]}"; fi
  exit 0
fi
if [ "$(uname -s)" != Linux ]; then
  echo "cloud-host.sh: a cloud agent host is Linux; this is $(uname -s)" >&2
  exit 3
fi
mkdir -p "$run"
log() { printf '%s cloud-host: %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
log "kind $kind; results in $run"
log "the agent must stay idle until this exits: its own work is the load the gate looks for"
uptime_s() { awk '{ printf "%d\n", $1 }' /proc/uptime; }
up0=$(uptime_s)
t0=$(date +%s)

"$dir/host-profile.sh" --window 5 >"$run/profile.json" || log "host-profile.sh failed"

# The network: one download of a file the repository pins, checked. A stalled connection gives up
# after 10 minutes rather than holding the run.
qemu_version=$(sed -n 's/^QEMU_VERSION=//p' "$dir/soft-host.sh")
qemu_sha=$(sed -n 's/^QEMU_SHA256=//p' "$dir/soft-host.sh")
net=$(mktemp -d "${TMPDIR:-/tmp}/cloud-host-net.XXXXXX")
net_line=$(curl -sSfL --max-time 600 -o "$net/qemu.tar.xz" -w '%{time_total} %{size_download} %{speed_download}' \
  "https://download.qemu.org/qemu-$qemu_version.tar.xz" 2>"$net/err") || net_line="failed $(tr '\n' ' ' <"$net/err")"
net_sha=$( (sha256sum "$net/qemu.tar.xz" 2>/dev/null || true) | cut -d' ' -f1)
rm -rf "$net"
log "network: $net_line"

rc_soft=0
rc_enc=
log "soft-host: ${soft_cmd[*]}"
"${soft_cmd[@]}" | tee "$run/soft-host.out"
rc_soft=${PIPESTATUS[0]}
if [ "$rc_soft" = 4 ]; then
  log "soft-host.sh refused: the host stayed busy (exit 4)"
elif [ "$rc_soft" = 3 ]; then
  log "soft-host.sh SKIPPED (exit 3): it could not run on this host; see its output above"
elif [ "$rc_soft" != 0 ] && [ "$rc_soft" != 1 ]; then
  log "soft-host.sh FAILED (exit $rc_soft); see its output above"
fi
if [ "$rc_soft" = 4 ]; then
  :
elif [ "$skip_encode" = 0 ]; then
  log "encode: ${enc_cmd[*]}"
  "${enc_cmd[@]}" | tee "$run/encode-linux.out"
  rc_enc=${PIPESTATUS[0]}
fi

"$dir/host-profile.sh" --window 5 >"$run/profile-end.json" || log "host-profile.sh failed"
up1=$(uptime_s)
t1=$(date +%s)
results=()
for f in "$run"/soft-host-*.json "$run"/encode-linux-*.json; do
  case $f in *.host.json | *.profile.json | *.profile-end.json) continue ;; *) ;; esac
  [ -f "$f" ] && results+=("$f")
done
verdict=$(cd "$run" && python3 -I "$dir/summarize.py" check ${results[@]+"${results[@]##*/}"} 2>&1)
rc_check=$?
[ ${#results[@]} = 0 ] && verdict="no result was written" && rc_check=1

python3 -I - "$run" "$kind" "$up0" "$up1" "$t0" "$t1" "$net_line" "$net_sha" "$qemu_sha" "$qemu_version" \
  "$rc_soft" "${rc_enc:-}" "$verdict" <<'PY'
import json, os, sys
run, kind, up0, up1, t0, t1, net_line, net_sha, want_sha, qver, rc_soft, rc_enc, verdict = sys.argv[1:]
net = {'url': f'https://download.qemu.org/qemu-{qver}.tar.xz', 'sha256_ok': net_sha == want_sha}
parts = net_line.split()
if len(parts) == 3 and parts[0] != 'failed':
    secs, size, speed = (float(p) for p in parts)
    net.update(seconds=round(secs, 2), mb=round(size / 1e6, 1), mb_per_s=round(speed / 1e6, 1))
else:
    net['error'] = net_line
env = {'kind': kind, 'uptime_start_s': int(up0), 'uptime_end_s': int(up1), 'run_s': int(t1) - int(t0),
       'network': net, 'soft_host_exit': int(rc_soft), 'encode_linux_exit': int(rc_enc) if rc_enc else None,
       'check': verdict.splitlines()}
json.dump(env, open(os.path.join(run, 'env.json'), 'w'), indent=1)

def load(name):
    try:
        return json.load(open(os.path.join(run, name)))
    except (OSError, ValueError):
        return {}

p = load('profile.json')
def g(*path):
    v = p
    for k in path:
        v = v.get(k) if isinstance(v, dict) else None
    return v
flags = g('cpu_flags') or {}
cont = g('container') or {}
rows = [
    ('Kind', kind),
    ('CPU', f"{g('cpus')} x {g('cpu')} ({', '.join(k for k, v in flags.items() if v) or 'no flags read'})"),
    ('Virtualization', f"{g('virtualization')}, kernel {g('kernel')}"),
    ('OS', g('os_version')),
    ('Memory', f"{g('mem_gb')} GB, swap {g('swap_gb')} GB, cgroup limit {g('cgroup', 'memory_limit_gb')} GB, CPU limit {g('cgroup', 'cpu_limit_cores')}"),
    ('Disk', f"{g('disk', 'repo', 'total_gb')} GB {g('disk', 'repo', 'fstype')} on {g('disk', 'repo', 'block_device')}, {g('disk', 'repo', 'free_gb')} GB free"),
    ('/dev/kvm', 'usable' if g('kvm_usable') else (g('kvm_detail', 'why') or 'absent')),
    ('GPU', 'software only' if g('gpu', 'software_only') else json.dumps(g('gpu'))),
    ('Container backend (#210)', ', '.join(f"{k} {'yes' if v else 'no'}" for k, v in cont.items())),
    ('Steal', f"{g('steal', 'since_boot', 'steal_pct')}% since boot, {g('steal', 'window', 'steal_pct')}% over {g('steal', 'window_s')} s"),
    ('Network (one ungated download, not publishable)', f"{net.get('mb')} MB (QEMU {qver}) in {net.get('seconds')} s, {net.get('mb_per_s')} MB/s, SHA-256 {'matched' if net['sha256_ok'] else 'did not match'}" if 'seconds' in net else f"failed: {net.get('error')}"),
    ('Session', f"host up {int(up0)} s at the start, {int(up1)} s at the end; this run took {int(t1) - int(t0)} s"),
]
lines = [f'# simee on a cloud agent host: {kind}', '', '| | |', '| --- | --- |']
lines += [f'| {k} | {v} |' for k, v in rows]
for name in ('soft-host.out', 'encode-linux.out'):
    try:
        body = open(os.path.join(run, name)).read().strip()
    except OSError:
        continue
    lines += ['', f'## {name[:-4]}', '', body]
lines += ['', '## Publishable (summarize.py check)', '', '```text', verdict, '```', '']
open(os.path.join(run, 'summary.md'), 'w').write('\n'.join(lines))
PY
log "summary: $run/summary.md"
if [ "$rc_soft" = 4 ] || [ "${rc_enc:-0}" = 4 ]; then exit 4; fi
# A skipped (3) or failed (2, ...) benchmark is not a clean run, whatever the other one wrote.
if [ "$rc_soft" = 3 ]; then
  log "exit 3: soft-host.sh skipped, no software-mode result"
  exit 3
fi
if [ "$rc_soft" != 0 ] && [ "$rc_soft" != 1 ]; then exit "$rc_soft"; fi
if [ -n "$rc_enc" ] && [ "$rc_enc" != 0 ] && [ "$rc_enc" != 1 ]; then exit "$rc_enc"; fi
[ "$rc_check" = 0 ] || exit 1
exit 0
