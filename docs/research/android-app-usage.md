# Android per-app CPU and memory without an adb poll (#678)

An iOS app is a host process, so the resource monitor (#666) reads its CPU, footprint and energy
from the libproc pass simee already makes. An Android app lives in the guest, so its numbers have
to come out of the guest. This records what each route gives and costs, and what was built.

All numbers here are smoke numbers: a loaded shared host, the guest's 10 ms tick, one image. None
is a benchmark row ([benchmarks-pending.md](../benchmarks-pending.md)).

## Routes

Checked 2026-12-04 on an API 36 `google_apis` arm64 AVD (Android 16, userdebug, 4 guest CPUs,
`adb shell` as uid `shell`, no root), idle home screen (the host check on #678).

| Route | Gives | Verdict |
|---|---|---|
| cgroup v2, `/sys/fs/cgroup/apps/uid_<uid>/pid_<pid>/` | `cpu.stat` (`usage_usec`), `memory.current`, `memory.stat`, `memory.peak`, readable by `shell`; the `uid_` level sums its processes, exited ones included | Usable. `memory.current` is charged pages, not RSS or PSS (29.7 MB against `VmRSS` 123 MB and PSS 44.1 MB for one process), so a series from it needs its own name (`mem.cgroup`). CPU matched `/proc/<pid>/stat` within 0.5%. |
| `/proc/<pid>/stat` and `statm` | CPU ticks and resident pages per process, readable by `shell` | Usable; what #666 reads today. `smaps_rollup` (PSS) is denied; PSS needs `dumpsys meminfo`. |
| eBPF time-in-state (`/sys/fs/bpf/map_timeInState_*`) | per-uid CPU time | Denied to `shell` (so is `/proc/pressure/cpu`). Dropped. |
| emu reading guest kernel structures from the host | everything, with no guest process | Needs the image's BTF or symbols and breaks across kernels. Not tried, not recommended. |

Cost of one pass over all 96 app pid cgroups (2 files each), from the same check:

| Sampler | Guest CPU per pass |
|---|---|
| `sh` loop forking `cat` for each file, 1 Hz | about 5.5 ms (0.55% of one core) |
| the same over `/proc/[0-9]*/stat` and `statm` (357 processes) | about 5.5 ms |
| a small native reader (opendir, open, read; no fork), 1 Hz | 1.5 ms (0.15% of one core) |
| the same at 5 Hz | 3.4 ms per pass (1.7% of one core) |

Total guest CPU over 30 s windows with and without a sampler ranged 1.34 to 2.46 s with no
ordering between modes: a sampler is below the guest's own noise, so only the sampler's own CPU
time is a usable measure.

The owner's decision (2026-12-08): push a small native sampler into the guest, as the Compose
inspector agent is, built for each guest ABI and kept in step with simee's version, so per-app CPU
and memory can be sampled above 0.2 Hz within the budget (under 0.1% of one guest core). A
zero-binary shell pass stays as the fallback when the push fails.

## What was built first: one resident session

The native sampler needs a transport that keeps one adb session open, so that came first, with
the zero-binary pass behind it (`sim_core::app_usage::stream_command`, `sim-api`'s
`app_series`): `simee serve`'s sampler (`SIMEE_PERF_SAMPLE`) starts one `adb shell` per Android
device that runs #666's `/proc` pass every 5 s, prints `@end` after each pass, and waits with
mksh's `read -t` on the session's input (no `sleep` process per pass). The host holds that input
open and never writes to it; when the host's adb client goes, the guest's `read` sees the end of
input (status 1; a timeout is 142) and the loop exits, so no pass outlives its reader. A device
whose stream can't start (a host with only simee's own adb client) or has ended gets the one-shot
call per pass, as before, and the stream is retried every 30 s. The metrics are unchanged
(`cpu.pct`, `mem.footprint` as resident memory).

Measured 2026-12-12 on an API 36 `google_apis` arm64 AVD (emu, 4 guest CPUs, 365 processes, Settings
in front), host load 90 to 120 on 16 CPUs: smoke numbers.

| Path | Guest CPU per sample | Host CPU per sample | Wall per sample |
|---|---|---|---|
| One `adb shell` per sample (#666 today): adbd's own and its children's ticks over 20 calls, twice | 33.0 and 34.5 ms | about 11 ms (the adb client) | 51 to 54 ms |
| Resident session, 20 passes at 1 s, twice: the loop shell's own and its children's ticks | 24.0 ms (adbd: under 0.5 ms) | 3 to 3.5 ms | none on the sampler's thread |
| Resident session under `simee serve`, 5 s, 3 minutes | 89 ticks over about 36 passes, 24.7 ms | 0.06 s over 3 minutes | none |

Of a pass's 24 ms, the shell's 730 `read`s of `stat` and `statm` are about 14 ms and the `ps` it
forks about 5.5 ms (20 passes in one shell, `times`). So the session saves about 10 ms of guest
CPU and about 8 ms of host CPU per sample, and takes adb off the sampler's thread; at 0.2 Hz the
pass is still about 0.5% of one guest core, five times the budget. Reaching the budget is the
native sampler's job: it removes the `ps` fork and reads only the app uids' cgroups (2 files each)
instead of every process's `/proc` files.

## Next

1. The native sampler (owner decision above), printing the same `@end`-framed passes over this
   session, built per ABI like `native/compose_inspector.c` and named by its source hash.
2. `mem.cgroup` from `memory.current` beside `mem.footprint`, under its own name.
3. Check API 30 and 33 for `/sys/fs/cgroup/apps/uid_*/pid_*` before relying on it; `/proc` stays
   the fallback.
4. The budget check (sampler CPU from `/proc/<sampler>/stat`) and the `settle` farm bench with and
   without it, under the quiet-host protocol.
