# Session broker

The design for #2460 (epic #2421, under #2415). AutoMobile's daemon session broker moves into
simee whole (owner decision, 2026-12-08, #2415): requirements, device pools and sizing,
admission, leases and ownership, a per-device mutation journal with revert on release,
keep-awake, receipts and plan execution. AutoMobile becomes a client of it. This document fixes
the model, the API, storage and recovery so the implementation issues in milestone 21 (#2461 to
#2469) can be built in order without re-deciding them. The owner's answers to its open questions
(three rounds, 2026-12-08, on #2538), an architecture review and two concept re-reviews are folded
in below.

What AutoMobile has, and what is not ported:

| AutoMobile | Where (`kaeawc/auto-mobile`) | In simee |
| --- | --- | --- |
| Requirements: pure parsing, normalization, defaults, pool matching | `src/daemon/sessionBroker/requirementCapability.ts`, `brokerPoolMatch.ts`, `docs/how-it-works/session-requirements.md` | `sim_core::broker::requirement` |
| Admission: reuse, create, evict, wait, refuse; session and device caps | `sessionBroker/admission.ts`, `brokerAdmission.ts` | `sim_core::broker::admission`, fed by `sim-host` |
| Sessions, receipts, timing, stats, exports, request replay | `sessionBroker/{broker,service,store,sqliteStore,sqliteReceipts,timing*}.ts` | `sim-broker` (store, service), `session_*` methods |
| Device claims, owner liveness, observers, per-device serial queue | `deviceClaims.ts`, `registry/ownerLiveness.ts`, `observerSessionRegistry.ts`, `socketServer/keyedSerialQueue.ts` | Leases (`device_lease*`) and the per-device lock |
| Pool: warm devices, idle expiry, replacement, quarantine, autostart | `devicePool.ts`, `devicePoolParts/*`, `idleDeviceReaper.ts`, `poolConfig.ts`, `deviceAutoStart.ts` | `sim_core::broker::pool` (policy), `sim-broker` (mechanics) |
| Mutation journal, baselines, keep-booted cleaning, resets | `deviceMutation*.ts`, `session*Cleanup.ts`, `sessionBroker/android*Reset*.ts`, `ios*Reset.ts`, `docs/how-it-works/session-broker-device-mutation-journal*.md` | `journal*` methods, `reset` |
| Keep-awake, autolock, appearance sync | `utils/KeepScreenAwakeManager.ts`, `deviceAutolockManager.ts`, `appearanceManager.ts` | `screen_awake`, `appearance {follow_host}` (journaled) |
| Plan execution and timings | `server/planTools.ts`, `planExecutionOrchestrator.ts`, `ExecutionTracker*` | `sim_plan::plan`, `plan_*` methods |
| Receipt and registry storage | `src/db/*`, `sessionBroker/registry/*` (SQLite, 17 migrations) | One SQLite database under the state directory |
| MCP proxy, reconnect, auth tokens, daemon start/stop, slot retirement | `daemonMcpProxy.ts`, `mcpProxy/*`, `daemonCore/*`, `manager/*` | Not ported: `simee serve` and `simee mcp` already are these |

What simee already has and this builds on:

| Mechanism | Where | What the broker takes from it |
| --- | --- | --- |
| The method table, effects, toolsets | `crates/sim-api/src/methods.rs` (`METHODS`), `catalog.rs` (`Effect`) | Every broker capability is a method; `Effect::Read` versus the rest decides what a lease guards |
| Host verdict and admission, the farm queue and ceiling | `crates/sim-host/src/{verdict,admission,farm}.rs`, `sim-api`'s `admitted`, `farm.rs`; [farm.md](../farm.md) | Every device the broker boots goes through them |
| OS file locks as liveness | the farm queue's `.lock` files, the recorder's `owner.lock` ([api.md](../api.md) "Recordings") | A process holding a lock is alive; the kernel drops it on any exit |
| Leases with a secret token | `record_start`'s `lease_s` and `lease_token` | Renew-by-token, never echoed |
| The host clock | `crates/sim-hostclock` (`mono_ns`, `CLOCK_UPTIME_RAW` on macOS) | Lease expiry, on a clock that agrees across processes and stops while the host sleeps |
| Goldens, clones, parking, erase | `golden_ensure`, `clone`, `boot_many {clone_from}`, `park`/`unpark`, `erase` | Pool warm-up and reset |
| Creator tags | `create`/`clone`'s `created_by` (#1495) | Pool devices are tagged, so `reclaim` and `devices` see who made them, and the reset ladder knows which devices it may rebuild |
| The per-connection `Session` | `sim_api::Session` | Where a connection-bound lease lives; renamed internally (below) to avoid two meanings of "session" |
| MCP policy and confirmation | [mcp-safety.md](../mcp-safety.md) | Force takeover confirms; `@leased` joins `@created` |

## Where it lives

- **`sim-core`** (`broker/` and `plan/` modules, pure, unit-tested on every host, the website's
  wasm target included): the device key and its canonical encoding, the requirement model and
  matching, the lease state machine and token parsing, the journal's kind enum and entry
  versions, the admission decision, the pool policy, the journal's planning (what to revert, in
  what order, what makes a device dirty, the host keys' holder stacks), the recovery decisions,
  percentiles for stats, and the plan format (#2467, with a pure-Rust YAML parser that reports
  line and column, chosen there). No I/O, no clock, no randomness: every function takes `now`
  and a snapshot. This follows AGENTS.md's rule for pure logic.
- **`crates/sim-broker`** (new, owner decision): the SQLite store and its migrations, the
  service (transactions, the maintainer pass, liveness probes, timers), lease token generation
  (`getrandom`, which `sim-core` leaves out on wasm), the lease gate (below), the per-process lease
  cache, and a `DevicePort` trait through which it asks for device work (`call(method, params,
  held) -> Result<Value>`). No FFI and no `unsafe`; it builds on macOS, Linux and Windows. It
  does not depend on `sim-api`.
- **`sim-api`**: the `METHODS` rows, `schema.rs` types, the catalog effects, `journal::COVERAGE`,
  and the dispatcher's calls into the gate. It implements `DevicePort` with its own dispatcher, so
  a pool boot, a revert or a plan step runs exactly as a client's call would, with the same
  `backend` selection, events track and watcher pokes.
- **Front ends**: nothing broker-specific in `sim-mcp` beyond `tools::LONG_RUNNING` entries and
  the policy's `lease` argument; the CLI gets subcommands that call the methods; the desktop
  calls the gate on its direct input paths and shows ownership (#2494).

`sim_api::Session` (per-connection backend state) is renamed `Conn` inside `sim-api` when #2461
lands, so "session" means one thing in simee: the broker's.

## Concepts and their lifetimes

```text
requirement ──session_open──▶ session ──holds──▶ lease ──on──▶ device ◀──member of── pool
                                 │                 │
                                 │                 └──owns──▶ journal entries (prior and applied values)
                                 ├──runs──▶ plan run ──▶ steps (method calls under the lease)
                                 └──ends──▶ receipt (acquisition and release timing, outcome)
```

### Device key and incarnation

Every table that names a device (leases, sessions, journal, members, incidents) stores its
key, typed `{platform, home, id}`:

- Android: `home` is the AVD home directory, canonicalized (absolute, symlinks resolved, and on
  a case-insensitive volume the case the filesystem reports), `id` the AVD name.
- iOS: `home` is the device set's canonical path, `id` the UDID.

An adb serial (`emulator-5554`) is never stored: console ports are reassigned at each boot, so a
serial names whichever device booted last on it. The per-device lock file is
`devices/<key>.lock`, where `<key>` is the first 32 hex digits of the SHA-256 of the key's
canonical encoding (`sim_core::broker::device_key`), so names with any characters map to safe
file names and two spellings of one home are one device.

The incarnation tells a device from one re-created under the same key:

- Android: a 128-bit nonce in `<avd>/simee/incarnation`, written by simee when it creates the
  AVD or first leases one that has none, and written anew by `clone` and `golden_ensure` (a clone
  copies the source's directory, nonce included, so it regenerates it). An AVD deleted and
  re-created has no nonce, or a new one. `config.ini`'s mtime is not used: editing the config
  would make a new incarnation, and copying a directory can keep the mtime.
- iOS: the UDID, which the simulator service never reuses.

Nothing recorded for one incarnation applies to another. A reboot keeps the incarnation;
journal entries for boot-volatile state carry the boot id they were made under.

### Requirement

What a client needs, never which device: `{platform, form_factor?, sub_platform?, hardware?, os?,
apps?, state?}`. `hardware` is `{exact: <device type or AVD profile>}`, `{archetype: phone |
tablet | foldable | duo | watch | tv | ...}` (simee's form factors, validated with `Kind::new`) or
omitted; `os` is `{exact | major | minimum: "<dotted version>"}` or omitted, compared
numerically as AutoMobile does (`27.0` equals `27.0.0`; API levels and QPR labels are not
versions). `apps` are installed after acquisition, `state` names a baseline (a golden or
snapshot). Host defaults fill omitted fields (`broker_config`'s `defaults`: omitted hardware to an
archetype to an exact model; omitted OS to a predicate), never "the newest installed".

A requirement exists only inside a request: it is stored with the session it produced, with its
normalized form, the defaults version and catalog revision used, and which fields were defaulted
(AutoMobile's provenance). `sim_core::broker::requirement::from_automobile_v1` converts
AutoMobile's `SessionDeviceRequirement` (`schemaVersion: 1`), so `session_open` accepts either,
and AutoMobile's documented examples are its test fixtures.

As built (#3325, `sim_core::broker::requirement`):

- A request that names neither a form factor nor hardware takes the platform's default form factor;
  a form factor alone means "any device of it". An exact `hardware` is a simulator device type
  identifier, product model or alias (iOS), or an installed, classified AVD profile id (Android),
  and normalization rewrites it to the canonical id, so `iPhone18,2` and its device type id are one
  requirement. `sub_platform` is checked against the one `Kind::new` derives, so a tvOS foldable is
  refused; every (platform, form factor) pair exists today, so `Kind::new` itself refuses none.
- The digest is SHA-256 of the canonical JSON (sorted keys) of platform, form factor, sub-platform,
  hardware, OS and `state`. Provenance is not in it (two spellings of one requirement share a pool),
  and neither are `apps`, which are installed after acquisition and must not split a pool.
- `from_automobile_v1` refuses what simee has no spelling for instead of dropping it: `model-type`
  hardware (`unsupported_hardware`; name the device type or an archetype), `watchos` specs, and
  `deviceProfile` (a simulated OEM effect that never selects a device). AutoMobile's `duo`
  archetype is the foldable form factor. Per-profile `memoryMb` is not carried yet.
- Refusals are `invalid_requirement`, `unsupported_hardware`, `missing_runtime` and
  `runtime_incompatible`, never retryable. AutoMobile's `unsupported_version_precision` is
  `missing_runtime` (the message says the image cannot prove the release).

### Lease

Exclusive write access to one device by one holder. Fields: `id` (`lse-` and 12 hex digits), the
device key, `incarnation`, `owner` (a label: `automobile:<run>`, an MCP client's name,
`desktop`, `pool:<name>`, `quarantine`), the token's digest, `bind` (`ttl`, `connection` or
`pool`), `journal`
(whether its writes are journaled), `expires_at` (below), `session` (if a session made it),
`state`.

The token is `sl1.<lease id>.<secret>`: a version prefix, the lease's id so the gate finds its
row without a scan, and 128 random bits (base32, from `getrandom` in `sim-broker`). It is
returned once by the call that made the lease; the store keeps only the secret's SHA-256 and
compares digests in constant time. Each rotation (below) bumps the lease's `token_gen`, and the
store keeps the previous generation's digest beside the current one, so a token of the previous
generation fails as `lease_token_rotated` and any other wrong secret as `lease_token_invalid`. A token of an unknown version is refused as
`lease_token_unknown`, never parsed as another. A client holding several devices passes the one
token for the call, or `SIMEE_LEASE` holds several separated by commas and the gate uses the one
whose lease is on the named device.

**Delivery on replay.** A token can be lost with the reply that carried it (a dropped connection,
a client that crashed after `session_open` committed), and a session that was pending becomes
ready after the reply. So `session_open` replayed with its `request_id`, or called with
`{request_id, reissue: true}` (which never acquires: no session for the id is
`session_not_found`), rotates the secret when its session is ready: the session is `ready` and its
lease `held` and not past `expires_at`. It generates a new secret, stores its digest as the
current generation, and returns the new token; the old one then fails with `lease_token_rotated`.
Rotation is a write (`session_open`'s effect is `Act`), so a build below `min_writer` can't
reissue. `session_status` is `Read`: it never rotates and never returns a token, so a status poll
or a retry racing the first reply can't kill the live token. The `request_id` is a credential for
its session: it is stored as a digest, never listed or logged, and must carry at least 122 bits
of the client's randomness (a UUIDv4 or 26 base32 characters). AutoMobile's broker validates
session ids with zod's `.uuid()`; `from_automobile_v1` accepts its v4 UUIDs (122 random bits) and
refuses any other version as `invalid_request_id`, with a message naming the 122-bit floor, as it
does a shorter id. `device_lease` has no replay: a lost reply leaves a lease
nobody can present, which lapses at its TTL.

```text
           acquire               expires_at           maintainer claims
 (none) ──────────▶ held ─────────────────▶ lapsed ───────────────────▶ releasing ──▶ released
                    │ ▲                                                  ▲   (revert fails: device
                    └─┘ renew (any call with the token)                  │    dirty, disposition
                    │                                                    │    escalates)
                    ├── release / holder gone ───────────────────────────┤
                    └── force (another client; old holder gets `lease_taken`)
```

- `bind: "ttl"` (the default): lives until `expires_at` (`ttl_s`, default 300, at most 86400).
  Every call that presents the token renews it, but the gate writes the renewal only once more
  than half the TTL has passed, so an active client never renews by hand and a busy one doesn't
  write on every call. It survives a `simee serve` restart, because it belongs to the client,
  not the process that served it.
- `bind: "connection"`: also ends when the connection that made it closes or its process exits
  (the holder lock, below). Refused from a one-shot CLI call, whose connection ends at once.
- `bind: "pool"`: a pool holds an idle member under a lease owned by `pool:<name>`, so every
  other client sees it as taken and the broker hands it over by transferring the lease. A
  quarantined device is held the same way by `quarantine`. These leases have no `expires_at`, no
  boot id and no holder process: the maintainer owns them, and only `session_open`'s transfer,
  `pool_drain`, `pool_delete` or `reset` (for quarantine) ends them. `force` on one is refused as
  `device_pool_member` or `device_quarantined`, naming the pool or the reason; a client that
  wants the device opens a session on the pool.
- **Lapsed.** Past `expires_at` a lease is `lapsed` until the maintainer has released it (revert
  done, disposition run). A lapsed lease still blocks every other writer: the gate refuses them
  with `device_owned_by_other` and `lapsed: true`, so no one writes over a device whose revert
  hasn't run. Its own token no longer works either: a late call or renew gets `lease_expired`,
  and the lease is never revived. Reviving would race the maintainer's claim (whether a late
  renew wins would depend on when the pass ran), and a revert started on a device its holder is
  still writing to would be wrong either way; the client opens a new session instead.
- **Expiry and host sleep.** `expires_at` is a pair: the host's boot id and a time on
  `sim-hostclock`'s uptime clock, which agrees across processes and doesn't count sleep
  (`CLOCK_UPTIME_RAW` on macOS, `CLOCK_MONOTONIC` on Linux, `QueryUnbiasedInterruptTime` on
  Windows), so a laptop that sleeps for an hour doesn't come back to every lease lapsed while its
  clients were frozen with it. `sim-hostclock` also gains `boot_id()` (`kern.bootsessionuuid` on
  macOS, `/proc/sys/kernel/random/boot_id` on Linux; on Windows the boot's wall-clock second,
  `SystemTime::now()` minus `GetTickCount64()`, with two Windows ids compared within 60 s so a
  clock step doesn't read as a reboot). On Windows these are two `unsafe` calls in `sim-hostclock`,
  `QueryUnbiasedInterruptTime` and `GetTickCount64` (owner decision, 2026-12-08); #2461 adds both
  to AGENTS.md's list of where `unsafe` may live. A `ttl` or
  `connection` lease stored under another boot id lapsed with the host's reboot (its clients and
  booted devices are gone too) and is released with `outcome: "host_rebooted"`. A `pool` lease
  has no boot id, so a reboot leaves idle members in their pools: the maintainer finds them shut
  down, moves them back to `warming`, and the pool policy boots and health-checks them before
  any is handed out.
- Desktop input takes an implicit lease (owner decision): `owner: "desktop"`, `bind: "ttl"`
  with `ttl_s: 30`, `journal: false` (a person's changes are theirs and are never reverted),
  taken by the first input on an unleased device and renewed by each input. An agent that names
  the device meanwhile gets `device_owned_by_other` naming `desktop` and waits or refuses; when
  the person stops for 30 s the device is free again.

**Advisory now, strict later** (owner decision). A leased device rejects every non-`Read` call
that doesn't carry its holder's token; an unleased device takes anyone's, as today.
`broker_config {strict: true}` makes every mutating device call need a lease (except the lease
and session methods that make one, and `create`, `clone` and `boot_many`, whose devices don't
exist yet). Strict is off by default now and becomes the default when AutoMobile's broker is
removed (#2469, migration step 4).

### Host-scoped state

Some setters change the host, not one device: `network_shape` and its proxies, host appearance
(`appearance {follow_host}` watching the host), `camera_link`, port forwards, `farm_ceiling` and
the Xcode pin. A device journal can't own them, because two leases can change the same host key
and release in any order.

- `network_shape` (and its proxies), host appearance following, `camera_link` and port forwards
  are journaled in a `host` key space (`host:network_shape`, `host:camera_link:<camera>`,
  `host:forward:<host port>`, ...) with a holder stack per key, guarded by that key's lock (see
  "Lock order"): the first lease to change a key
  records the base prior; each lease that changes it pushes a frame `{lease, applied}`. When a
  lease ends, its frame is removed: if it was on top, the value goes back to the frame below (or
  the base prior when none is left), after the same divergence check as a device entry (below);
  if it wasn't, nothing changes on the host and the frame above inherits its prior. The stack's
  order lives in `sim_core::broker::journal` and is unit-tested.
- A host-key frame needs no booted device, so it is reverted at its lease's release and never
  deferred. Host-volatile keys (port forwards, `network_shape` and its proxies) carry the host's
  boot id and are skipped after a host reboot, which already undid them.
- `farm_ceiling` and the Xcode pin are operator settings, not test state: `COVERAGE` marks them
  `Exempt(host administration)`; no lease reverts them.

The gate checks the lease on every device a call names, not only `device`: a `devices` list,
`link`'s two ends, `boot_many`'s names and its `clone_from`. A call that names one leased device
without that device's token fails as a whole, before anything runs.

### Session

A requirement satisfied: one device, one lease, a receipt. `id` (`ses-` and 12 hex digits),
`request_id` (the client's, for replay), `owner`, `requirement` (with provenance), `profile` (the
exact device type or AVD profile and OS it got), `lease`, `pool`, `backend` (the default for calls
under its lease), `state`.

```text
 requested ─▶ admitting ─▶ acquiring ─▶ ready ─▶ releasing ─▶ resetting ─▶ released
     │            │            │          │                       │
     └────────────┴────────────┴──────────┴──▶ failed             └─▶ released (device destroyed
                                                                       or quarantined)
```

- `request_id` makes `session_open` idempotent: the same id and the same parameters return the
  stored receipt (ready, pending or failed) and never acquire a second device; the same id with
  different parameters is `request_id_conflict`. A new attempt needs a new id (AutoMobile's rule).
  A replay that finds the session ready returns a fresh token ("Delivery on replay", above).
- Ending: `session_close`, the lease's expiry or holder exit, or the device lost (`device_lost`,
  with a `device_incident`, #2469). Every end runs the same release: journal revert, then the
  disposition (below), then the receipt is final.
- A session outlives the process that opened it whenever its lease does (`ttl`).

### Pool

A named set of devices kept for one requirement: `{name, requirement, warm_min, max, idle_ttl_s,
reset, max_uses, park}`. Members are devices the broker created (tagged `created_by:
"broker:<pool>"`); simee never adopts, resets or deletes a device it did not create for a pool.
Each member has a state: `creating`, `warming` (booting and settling), `idle` (leased to
`pool:<name>`, parked where the platform allows), `assigned` (leased to a session), `resetting`,
`quarantined`, `destroying`. A pool lives until `pool_delete`; its members until they are reaped,
retired at `max_uses`, quarantined or deleted with the pool.

Requests without a pool name use the default pool for their normalized requirement, created on
first use with `warm_min: 0` (AutoMobile's default is zero pooling: a released device is
destroyed). Pools are what turn a release into a warm device for the next session.

### Journal entry

What a setter on a leased device changed, recorded so the lease's end can put it back. `seq`
(SQLite's, for reverse order independent of clocks), `lease`, the device key, `incarnation`,
`kind` (`sim_core::broker::journal::Kind`, the setter's key space: `setting:<ns>:<key>`,
`locale`, `appearance`, `screen_awake`, `app:<id>`, `permission:<app>:<perm>`, `location`,
`status_bar`, `host:*`, ...), `kind_v` (the version of that kind's encoding), `key`, `prior`
(tagged: `{value: ...}`, `{absent: true}` or `{unobservable: "<why>"}`), `applied` (the value
read back from the device after the setter ran, in the same encoding), `pending` (the value a
setter in flight was asked to write), `method` and `backend_used` of the setter, `boot_id` for
boot-volatile kinds, `state` (`intent`, `applied`, `failed`, `reverted`, `diverged`,
`revert_failed`, `deferred`).

- One row per `(lease, kind, key)`. The first write wins the prior: a second `locale` change
  keeps the original prior.
- `intent` is written in the transaction that admits the call, before the setter runs: it sets
  `pending` and leaves `applied` as it was (empty on a first write, the last confirmed value on
  a later one). After the setter returns, a second transaction moves the read-back into `applied`
  and clears `pending` (state `applied`), or keeps `pending`, since a failed setter may have
  written part of it (state `failed`, which is reverted like the rest). An entry left at `intent`
  by a crash is handled the same way: the current value equal to the prior, to `applied` (the
  setter didn't run) or to `pending` (it ran) is ours, and the divergence check below treats
  anything else as someone else's. `pending` is the requested value, not canonicalized, so a
  setter that ran and canonicalized it reads as diverged: left alone and reported (fail-safe).
- **Applied is a read-back.** Devices canonicalize what they're given (`en_US` stored as
  `en-US`, a time zone alias resolved), so after a setter succeeds the prior reader reads the
  value again and that is `applied`; comparisons go through the kind's normalizer in
  `sim_core::broker::journal`. If the read-back fails, the requested value is stored and the
  entry is marked `applied_unconfirmed`, which the normalizer compares as written.
- **Revert compares before it writes.** It reads the current value: equal to `applied` or
  `pending`, it writes the prior; equal to the prior already, or the target gone (the app uninstalled, the
  setting's namespace removed), the entry counts as `reverted`; anything else means someone else
  changed it since (a person under advisory mode, a tool outside simee), so the entry is
  `diverged`, the value is left alone and the release report names it. A diverged entry makes a
  pool member dirty (the pool promises a clean device); on any other device it is only reported.
- **Dirty setters.** An `unobservable` prior (a raw `exec`, an `uninstall` of an app the device
  came with, `erase`, a secure lock screen) can't be reverted, and neither can a setter whose
  revert has side effects of its own: revoking a runtime permission (the OS kills the app),
  changing locale (the system restarts its UI), installing an older version of an app over a
  newer one (data loss). `COVERAGE` marks these `Dirty(reason)`: they record their entry and mark
  the lease's device dirty, which forces the disposition past `journal` (below), where
  `clean_apps` or a rebuild handles them.
- A lease taken with `journal: false` (the desktop's implicit lease, a client that wants none)
  records nothing; its writes stay.
- Entries live as long as their lease plus the receipt retention; priors and applied values can
  hold user data (preferences, clipboard), so they are never logged, never in the audit log, and
  the `journal` method redacts them unless `reveal: true` (as `recording_events` does).

### Plan run

One execution of an AutoMobile YAML plan under a session's lease: `id` (`run-` and 12 hex digits),
`session`, `plan` digest, `params`, `state` (`running`, `passed`, `failed`, `canceled`,
`interrupted`), steps with their method, timing, retries and failure artifacts (screenshot,
observe frame). Lives until its retention ends; its artifacts live under
`<state dir>/broker/plans/<run>/`.

### Receipt

The durable record of a session: acquisition (`admission`: `reuse`, `create`, `evict-then-create`,
`wait`; the host verdict and reasons at admission; phases `queue_ms`, `admission_wait_ms`,
`create_ms`, `boot_ms`, `settle_ms`, `ready_ms`, `total_ms`, unmeasured phases omitted, never 0)
and release (`disposition`, `outcome`, `revert` counts including `diverged`, phases,
`fallback_reason`). `broker_stats` reads them (p50/p90 per profile, reuse hit rate, fallback
rate).

Retention defaults to 30 days and is configurable per kind (`broker_config {retention_days:
{receipts, journal, plan_runs, incidents}}`); the maintainer prunes past it.

## API

All methods go in `sim-api`'s `METHODS` with their platforms, parameters typed in `schema.rs`,
effects in `catalog.rs`, rows in [api.md](../api.md) and [mcp.md](../mcp.md); the MCP tools come
from the table. Methods that can wait for many seconds are in `tools::LONG_RUNNING` (marked "(task)").

### Two parameters every device method gains

- `lease`: the lease token. The CLI reads it from `--lease` or `SIMEE_LEASE` (one token or
  several, comma-separated). A call on a leased device whose effect is not `Read` must carry the
  holder's token, else it fails with `device_owned_by_other` naming the owner label, the session
  and `expires_at` (never the token). Presenting the token renews the lease. A call on an
  unleased device needs no token unless `strict` is on.
- `backend` (#2428): unchanged by the broker, except that a call under a session's lease that
  omits it uses the session's `backend`.

### Leases (#2461)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `device_lease` | Set | device, owner?, ttl_s?(300), bind?(ttl\|connection), journal?(true), force?(false), confirm? | id, token, device, owner, expires_at, `took_over` (the previous owner) |
| `device_lease_renew` | Set | lease (token), ttl_s? | expires_at |
| `device_lease_release` | Act | lease, disposition?(journal) | the release report (revert counts, diverged entries, disposition outcome), or `cleanup_pending` |
| `device_leases` | Read | device? | every live lease: id, device, owner, session, bind, expires_at, lapsed, journal size, dirty (no tokens) |

`force` takes a held device: the old holder's lease goes to `releasing` and its journal is
reverted first, so the taker starts from the state before the old holder. A forced release
never goes past `journal`: a takeover can leave a device dirty (reported to both sides), never
rebuilt or destroyed under someone. On a device that isn't booted, a forced release defers its
persistent entries (as for a device the broker didn't create) instead of starting at `baseline`. The old holder's next call fails with `lease_taken` naming
who took it. Over MCP, `force` is destructive and needs confirmation. A non-holder's reads
(`screenshot`, `observe`, `watch`, `logs`, ...) always run: watching a leased device needs no
registration, so AutoMobile's observer sessions have no counterpart.

### Journal (#2462)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `journal` | Read | lease, reveal?(false) | entries in order: seq, kind, key, method, backend_used, state, prior and applied (redacted unless reveal); dirty and why |
| `journal_revert` | Act | lease \| device, to_seq?, backend? | each step's outcome (`reverted`, `diverged`, `revert_failed`) and backend_used; the lease stays held. With `device` (and that device's lease token if it is leased), its `deferred` entries |

Which methods journal is data, not code in each method: `sim_api::journal::COVERAGE` lists every
method whose effect is not `Read` as `Journaled(kind, prior reader)`, `Dirty(reason)` (it
can't be reverted, or reverting it has side effects; it marks the device dirty) or
`Exempt(reason)` (transient: a tap, a key; or host administration). A test fails a method missing
from it, as the catalog's test does for effects. A prior reader is another method's read half:
#2444's settings read before its put, `appearance`'s current mode before a mode change, `apps`
before `install`; it also reads the current value at revert time.

Status (first slice of #2462): the journal is in-memory and keyed by device and lease owner (leases have
no ids until the broker's store lands). Only Android's `settings` put and delete record a prior, read
with its own `get` on the path the setter ran on; `journal` lists the other setters as `not_journaled`.
`journal_revert` takes `device` and `to_seq` and has no `backend`: each entry reverts on the path its
setter ran on and falls back to auto, and every step reports `backend_used`. A lease's end reverts
through `awake::settle`, which the maintainer thread also runs for ttl and connection ends. A revert that fails is retried with a doubling delay (2 s first), five attempts in all, then the
entry is `abandoned` (terminal, listed by `journal`, the device dirty); an unreadable prior is abandoned at once;
a deleted device's entries are dropped; finished entries are pruned past 256, oldest first. The journal and its
methods are Android-only until an iOS setter journals.

### Keep-awake and appearance (#2463)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `screen_awake` | Set | device, on, backend? | prior (stay-on and timeout on Android, autolock on iOS), backend_used |
| `appearance` | Set | device, mode? \| follow_host?, backend? | today's result, plus `following` |

Both journal their priors, so a lease's end restores them. `follow_host` registers the device with
the maintainer's host appearance watcher as a `host:appearance_follow:<device key>` entry and
ends with the lease.

### Reset (#2464)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `reset` (task) | Destroy | device, to(journal\|clean_apps\|baseline\|golden), backend?, confirm? | outcome, phases, backend_used, `fallback` |

The same steps are the release dispositions, tried in order until one leaves the device clean and
healthy (`settle` passes, readiness probes answer):

1. `journal`: revert every entry. Clean unless the device is dirty or a revert failed.
2. `clean_apps`: uninstall apps the session installed, revert runtime grants, clear clipboard,
   restore locale, time zone and keyguard (AutoMobile's keep-booted and iOS minimal cleaning).
3. `baseline`: Android: clone the pool's golden AVD over the member (VM snapshot restore when #173
   lands); iOS: re-clone from the golden (#1100).
4. `destroy`: delete the device; the pool replaces it.

The ladder goes past `journal` only for a device the broker created (its `created_by` tag names
a broker pool). Any other device (one a person made, or a CLI user's `create` without a broker
tag) stops at `journal`: it is released dirty if it is dirty, and the release report lists the
unreverted entries so the person can decide. A pool's `reset` names where the ladder starts;
`max_uses` retires a member straight to `baseline` or `destroy`. A device that fails `baseline`
twice in a row is quarantined (kept, leased to `quarantine`, listed with its reason) rather than
retried forever.

### Sessions (#2465)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `session_open` (task) | Act | requirements, request_id?, reissue?(false), owner?, pool?, ttl_s?(300), bind?, admission?(wait\|refuse), timeout_s?(600), backend?, apps? | session id, lease token, device, profile, receipt (`ready`), or a pending/failed receipt; with `reissue`, a fresh token for a ready session |
| `session_status` | Read | session? \| request_id? | the receipt as it stands, never a token |
| `session_close` (task) | Act | session, lease, disposition?, reply_budget_s?(30) | the final receipt, or `cleanup_pending` past the budget (the release goes on) |
| `sessions` | Read | state?, owner? | sessions with device, owner, state, age |
| `session_requirement_check` | Read | requirements | normalized and resolved requirement, or the refusal code, without acquiring anything |
| `broker_config` | Set | defaults?, limits?(session_cap, device_cap, reset_boots), strict?(false), retention_days? | the config in force |
| `broker_stats` | Read | window_s?(86400), limit? | per profile: counts, p50/p90 per phase, reuse hit rate, fallback rate, retirements |

Refusals carry a code, `retryable` and, when retryable, `retry_after_ms`: `invalid_requirement`,
`unsupported_hardware`, `missing_runtime`, `runtime_incompatible`, `invalid_request_id` (not
retryable); `session_cap`, `device_cap`, `host_hold`, `host_backoff`, `catalog_unavailable`,
`broker_maintenance`, `broker_busy` (retryable).

### Pools (#2466)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `pool_set` | Set | name, requirements, warm_min?(0), max?, idle_ttl_s?(1800), reset?(journal), max_uses?(20), park?(true) | the pool |
| `pools` | Read | name? | each pool, its members and their states, and what the policy plans next |
| `pool_drain` (task) | Destroy | name, confirm? | each idle member destroyed or `cleanup_pending`; assigned members finish their sessions first |
| `pool_delete` | Destroy | name, confirm? | drains, then forgets the pool |

### Plans (#2467, #2468)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `plan_validate` | Read | plan (YAML text or path) | steps mapped to methods, or errors with line and column |
| `plan_run` (task) | Danger | session \| device, lease, plan, params?, retries?, screenshots?(on_failure) | run id, per-step timing and outcome, artifacts |
| `plan_status` | Read | run | the run as it stands |
| `plan_cancel` | Act | run | stops after the step in progress |
| `plan_runs` | Read | session?, limit? | recent runs |

A step is a method call made through the dispatcher with the run's lease, so every rule above
(lease, journal, backend, admission) applies to it unchanged.

### Feeds and incidents (#2469)

`watch {feed: perf | failures | logs}` serves them with observe's cursor long-poll; a lost device
leaves a `device_incident` row in the broker store (exit reason, `emu.log` tail, last frame path),
read by `device_incidents {device?}`. Nothing here differs from #2469's own notes.

### The backend rule (#2428)

- Bookkeeping methods (`device_lease*`, `session_*`, `sessions`, `pool*`, `broker_*`, `journal`,
  `plan_validate`, `plan_status`, `plan_runs`) touch no device: METHODS declares them `host`, a
  third declaration #2428's check accepts alongside `native` and `stock`.
- Device-touching methods (`screen_awake`, `appearance`, `reset`, `journal_revert`) take
  `backend` and report `backend_used` per step, as #2428 specifies.
- A journal entry records the setter's `backend_used`; its revert uses the same path first. The
  never-fall-back-after-a-write rule applies per revert step: a native revert that may have
  written and failed is not retried on stock; the entry ends `revert_failed`, the device is dirty
  and the ladder moves on.
- `session_open`'s `backend` is stored with the session and applies to calls under its lease that
  omit one, and to the reset and boot work the broker does for that session.

## Concurrency

### Who runs the broker

Several simee processes of one user act on the same devices: a `simee serve`, `simee mcp`
processes (one per stdio client), the desktop (in process), and CLI calls that run in the caller
when no matching server is up. None of them is the broker; each is a peer on the one store, and
SQLite's write transactions (`BEGIN IMMEDIATE`, a busy timeout) order them. This avoids an
owner process and a socket every other process must reach (the recorder's model), which has no
Windows form yet.

- **Holder locks.** Every process that opens the store takes a free slot
  `<state dir>/broker/holders/<n>.lock` under an exclusive OS lock for its lifetime (the first
  slot whose lock it can take), and records `{slot, nonce, pid, build, schema, sqlite}` in the
  `holders` table (`sqlite` is its library's `sqlite_version()`); the rows it owns name that
  slot and nonce. A row's process is alive exactly
  while its slot's lock is held by a holder with the same nonce; the kernel drops the lock on any
  exit, so a killed process is detected on every OS without pid reuse or start-time probes.
- **Lock files are never deleted.** Deleting a lock file another process has open lets a third
  process create and lock a new file of the same name, and two processes then both "hold" it.
  Holder slots are reused instead of removed, and a device's lock file stays as long as the state
  directory (a few bytes each).
- **The maintainer.** One process at a time holds `<state dir>/broker/maintainer.lock` and runs
  the periodic pass (every 5 s, and at once when a transaction leaves work): expire leases,
  finish releases, run the pool policy, recover interrupted operations, follow host appearance,
  prune past retention. It writes a heartbeat row (`maintainer {slot, nonce, beat}`) each pass.
  `simee serve`, `simee mcp --http` and the desktop try to take the lock at start. Any peer that
  opens the store and finds the heartbeat older than three passes, and the lock free, runs one
  pass inline under a deadline (an `Instant`, 2 s for a CLI call) and lets go.
- **An on-demand maintainer.** A farm driven only by the CLI has no long-lived process to expire
  a lease or finish a release. So a call that leaves future work (a live `ttl` lease, a release
  past its reply budget) with no live maintainer starts `simee broker maintain`, detached, with
  its PID recorded in the heartbeat row. It takes the maintainer lock (exits at once if someone
  holds it), runs passes, and exits once no live or lapsed lease, pending operation or pool
  needing work remains for one minute.
- **Device work out of transactions.** A transaction claims an operation (state to `releasing`,
  `op_holder` to its holder slot and nonce) and commits; the device work then runs without the
  database locked; a second transaction records the outcome. A claim whose holder is gone is
  work for the maintainer to resume.

### The lease gate

One function, `sim_broker::gate::check(store, call) -> Result<Admit, Refusal>`, decides whether a
call may touch a device: every device it names, the lease it presents, the method's effect and
`COVERAGE` row, strict mode. Every path that reaches a device goes through it, never around it:

- `sim_api::methods::call`, so the socket API, MCP, the CLI and `DevicePort` all get it.
- The desktop's direct input paths, which don't use the method table: iOS HID in
  `desktop/src/ios.rs` and the Android console in `desktop/src/android.rs`. They present the
  desktop's implicit lease, taking it on first input.
- Background work that calls the method table from its own thread: the location route player
  (`crates/sim-api/src/route.rs`, its `IosSink` calling `location`), stream input
  (`crates/sim-api/src/stream.rs`, `ApiInput`), and `tag_made`'s write of a creator tag after
  `create` and `clone`. Background work carries the lease it was started under and stops when
  that lease ends: the gate's refusal ends a route playback or a stream's input with
  `lease_ended`, it does not retry.

### Lock order

For a mutating call on a device, always in this order:

1. The device locks: a FIFO ticket queue per device key in each process, then
   `devices/<key>.lock` held for the call. A call that names several devices (`link`'s two ends,
   a `devices` list, `boot_many`'s names and its `clone_from`) takes them in ascending order of
   their key digests, so two such calls can't deadlock. Reads never take them.
2. The host-key locks, for a setter whose `COVERAGE` kind is in the `host` key space:
   `hostkeys/<digest>.lock` per key, in ascending digest order, held to the end of step 6. The
   stack push, the host change and the read-back happen under it, and so does a frame's removal
   and its revert, so the top of a key's stack always matches the host.
3. The prior read: the kind's prior reader, with no transaction open.
4. A write transaction: the lease check (or the cached check, below), the renewal if due, and the
   journal `intent` entry with the prior and `pending`. Committed with `synchronous=FULL` (and
   `fullfsync` on macOS, below), so the intent is on disk before the setter runs.
5. The setter, with no transaction open, then the read-back of `applied`.
6. A write transaction recording `applied` or `failed`, then the locks are released in reverse
   order.

**A plain `device_lease` takes the device lock** (decided from #2792's model check). An acquire
without `force` takes the device's lock like a mutating call, queued FIFO behind in-flight calls,
and makes the lease row under it. Otherwise a client that passed step 4's check on the unleased
device could land its setter after another client's acquire, and the new lease would hold a change
it didn't make and its journal could not revert. The model finds that in 5 states with the lock
off (`docs/specs/BrokerLeaseAcquireNoLock.cfg`). `force` already holds the lock for its revert.

A prior read before step 4's lease check is safe: under the device lock no other writer can
change the device through simee, and if the check then refuses, the read is discarded.

A revert, a forced takeover and every rung of the reset ladder take the same locks in the same
order, so a holder's call and its revert never interleave. This rule is load-bearing: a setter
admitted just before expiry would otherwise land after the revert finished (the model's
`RevertComplete` invariant, violated in 10 states by `BrokerLeaseRevertNoLock.cfg`). A release takes all of its lease's
host-key locks up front, in digest order. Reverting a key whose value names a device
(`host:forward:<port>` back to the frame below) also needs that lower frame's lease's device
lock, so the release reads its stacks, takes every device lock it needs (its own and those) in
key-digest order, then the host-key locks, and rereads the stacks under them; if a stack changed,
it lets go and starts again. Host-key and device lock files are
never deleted, like the others. Code that holds a device lock passes a
`Held` context down (`DevicePort::call`'s `held`), so a revert that calls the dispatcher for the
same device doesn't wait on its own lock. Every lock wait has an `Instant` deadline (default
30 s for a call, the reply budget for a release) and fails retryable `device_busy` when it
passes. Order across processes is not FIFO (OS locks are not fair); one lease holder's calls
usually come through one process, where it is. A plan run takes no device lock as a whole: each
step queues like any call. This generalizes the iOS `pointer-mark.lock` (#2192), which stays for
the pointer mark's own state.

### The hot path

A gate check that runs a transaction on every tap would put SQLite on the input path. Each
process keeps a lease cache per device key (lease id, token digest, holder, expiry), validated by
`PRAGMA data_version` on its connection: when no other connection has committed since the cache
was filled, the cached answer stands and the check costs one pragma and a hash. A call with a
valid token on a lease not yet half expired writes nothing. When SQLite answers `SQLITE_BUSY`
past the busy timeout, the gate fails closed whenever it can't prove the device unleased: the
call fails retryable `broker_busy`, never runs unchecked.

### Admission order

Within the store, admission is one write transaction that reads the snapshot (sessions, members,
caps) and records its decision, so two `session_open`s on different processes never both take
the last idle member or both pass a cap. Boots it decides on then join the farm queue
([farm.md](../farm.md) "Queued boots and the ceiling") like any other `admission: "wait"` boot.

## Admission and the host verdict

`sim_core::broker::admission::decide(snapshot, request, verdict, now) -> Decision` is pure (#3329). In order:

1. Normalize and resolve the requirement; an unsatisfiable one is refused now, before anything is
   reserved (not retryable).
2. `session_cap` reached: `wait` queues the request (it holds no device), `refuse` fails retryable.
3. An idle pool member that matches: **reuse**. It adds no host load (admission already counts a
   booted device as free), so it is admitted under every verdict, `backoff` included; a parked
   member is unparked.
4. A member of a matching pool is resetting and its reset p90 is below the profile's create p50
   plus boot p50 (both from receipts in the last 24 h): **wait** for it, bounded by that estimate
   and `timeout_s` (AutoMobile's reset wait; off until there are samples).
5. **Create**, which costs host capacity:
   - `device_cap` reached: **evict** the oldest idle member of any pool, then create; with no idle
     member, wait or refuse.
   - Then `sim-host`'s admission for one device of the resolved kind (the verdict now plus the
     prediction, the farm ceiling included):
     - `admit`: boot now (through the farm queue).
     - `hold`: `admission: wait` waits in the farm queue until `admit` or `timeout_s`;
       `refuse` fails retryable `host_hold` with the reasons.
     - `backoff`: never create now. `wait` keeps waiting (a backoff can clear); `refuse` fails
       retryable `host_backoff`.
6. The receipt records the decision, the verdict and every reason at each check, and how long
   each wait took.

A decision is advice, not a reservation: the broker carries it out in one store transaction. An
eviction only deletes the idle member; once it is gone the broker decides again on a fresh
snapshot, which then creates. Eviction is advised only under `admit`, so a warm device is never
destroyed for a create that `hold` or `backoff` would stop. A `device_cap` of 0 admits nothing: no
reuse, no reset wait, idle members are evicted. The retryable refusals' `retry_after_ms` are 5 s
(`session_cap`, `device_cap`), 10 s (`host_hold`) and 30 s (`host_backoff`).

The verdict also drives the pool policy, so warm devices never compete with sessions for the host:

- Warm-up boots (to reach `warm_min`) and replacements run only under `admit`, with
  `admission: "refuse"`, and only while no session is waiting: they never queue ahead of a
  session.
- Under `hold`, warm-up stops; idle members stay.
- Under `backoff`, the maintainer also parks idle iOS members that are not parked and shuts down
  idle members above `warm_min`, oldest first, one per pass, until the verdict is `hold` or
  better.

Over MCP, `session_open` follows the server's admission rule ([mcp-safety.md](../mcp-safety.md)
"Host-health admission"): an agent's call that doesn't say gets `refuse`, and it may ask for
`wait`.

## Crash recovery

The store is the only authority; no process keeps state it can't rebuild from it (the lease
cache is revalidated by `data_version`). Every transition is a transaction; every operation that
does device work has a durable claimed state (`acquiring`, `releasing`, `resetting`,
`destroying`) and is idempotent to resume.

- **A lease held by a dead client.** A `ttl` lease lapses at `expires_at`; a `connection` lease
  ends when its holder is gone. The maintainer then releases it as `session_close` would:
  revert, disposition, final receipt with `outcome: "owner_lapsed"` or `"owner_exited"`. If no
  simee process is running when a client dies, the on-demand maintainer started by the client's
  last call does it, or the next process's first pass.
- **`simee serve` restarts.** `ttl` leases and their sessions carry on: the client reconnects to
  the new server (or calls in its own process) and keeps presenting its token. `connection`
  leases of the old process end with it and are released by whoever maintains next. A clean
  shutdown releases its own `connection` leases before it exits, within its drain deadline;
  what doesn't finish is left claimed and resumed. This replaces AutoMobile's restart handoff:
  there is nothing to hand off, since the new process reads the same rows.
- **Interrupted operations.** At each pass, a row in a claimed state whose `op_holder` is gone
  is resumed under the device lock: `acquiring` checks the device (exists, booted, settled) and
  finishes or fails the session and returns the device to its pool's ladder; `releasing`
  continues the revert from the first entry not `reverted` or `diverged`; `resetting` restarts
  the current rung of the ladder; `destroying` deletes again (absence is success). Every resume
  of a claimed row counts on the row (`resumes`). A `releasing` lease resumed more than 3 times
  (decided from #2792's model check) is not resumed again: the maintainer marks the device dirty,
  records a `device_incident` naming the entry whose revert keeps killing its process, and
  finishes the release through the "revert fails: device dirty" path. Without the count, a revert
  that crashes its process every time (a setter that crashes, or is killed at its deadline) loops
  claim, crash, claim, the lease stays `releasing`, and since a releasing lease refuses every other
  writer the device is wedged; the model's `EventuallyReleased` fails on exactly that loop
  (`BrokerLeaseNoResumeBudget.cfg`). A device is
  never published `idle` by recovery without passing the health check, and recovery never
  promotes an interrupted device to clean.
- **Journal replay.** Entries in `intent`, `applied` or `failed` are reverted in reverse `seq`
  order with the divergence check; `reverted` and `diverged` ones are skipped, so a replay after
  a crash mid-revert finishes the rest. Entries of another incarnation are dropped (the device
  they describe is gone), and boot-volatile entries whose `boot_id` differs from the device's are
  skipped (the reboot already undid them). An entry whose `kind` or `kind_v` this build doesn't
  know is kept and makes the device dirty: it is never reinterpreted.
- **A device that isn't booted.** After a host reboot, or when the holder shut the device down,
  the release finds boot-volatile entries already undone (skipped, as above) and persistent ones
  (settings, apps, permissions, locale) that need a booted device to revert. Recovery never
  boots a device only to revert it: that costs host capacity the verdict may not allow.
  - A device the broker created (a pool member): marked dirty, and the ladder skips `journal` and
    `clean_apps` and starts at `baseline` (re-cloned from the golden, which needs no boot) or
    `destroy`. The pool boots it again under the verdict like any member.
  - Any other device, or any device under a forced release: its persistent entries go to
    `deferred`, the release completes (the device is not held hostage to a boot), and the release
    report lists them. They run under the divergence check the first time simee takes the
    device's lock on a booted incarnation (checked once per device boot id): a simee boot (`boot`,
    `boot_many` and the desktop's boot, after settle and before they return), or the first
    mutating call or lease acquire after a boot outside simee (Android Studio, `simctl`), before
    anything else journals. A failed deferred revert fails neither the boot nor the call: the
    entry stays `deferred`, the boot or call reports it, and a new entry on the same key takes the
    deferred entry's prior instead of reading one. `journal_revert {device}` runs them on demand.
    They are pruned with the receipt.
- **A device lost.** A pool member or leased device that no longer exists, or an emulator that
  exited without a shutdown: the maintainer records a `device_incident`, fails the session with
  `device_lost`, and the pool replaces the member.
- **Plan runs.** A run whose runner is gone ends `interrupted` with the last step recorded.
  Plans aren't idempotent, so runs are never resumed; the client starts a new one.

### Schema versions

The `schema` table holds `version` (the store's), `min_reader` (the oldest schema a build may
know and still read the store) and `min_writer` (the oldest it may know and still write). A
migration sets them; most migrations only add columns or tables and leave both alone, so older
builds keep working.

- A build whose schema is below `min_reader` refuses every broker method and every mutating
  device call with `broker_schema_newer`, naming the version and the build that wrote it.
- A build below `min_writer` reads (leases are still enforced, so an old desktop never drives a
  device a new `simee serve` leased to someone else) but refuses every mutating device call and
  every broker write with the same code: it can't journal or lease in a form newer readers trust.
- Journal entries carry `kind_v`; a build that doesn't know an entry's kind or version treats it
  as above (kept, device dirty).
- `schema` also holds `min_sqlite` (3.51.3 at version 1; "The SQLite environment", below). Every
  process checks its library against it at open, and again whenever it sees `version` or
  `min_reader` change (a migration by another process, noticed through `data_version`): a
  process that falls below either floor stops writing at once.
- A migration runs in one `BEGIN EXCLUSIVE` transaction, and only while no live holder is a
  build of an older schema or has a library below the new `min_sqlite`: the migrating process
  reads `holders`, and if any locked slot fails either test it doesn't migrate and answers
  `broker_migration_blocked` naming that holder's pid, build and SQLite version. The `holders`
  row is how a running old process is told apart from a dead one.

## Storage

One SQLite database, `<state dir>/broker/broker.db` (owner-only mode, busy timeout 5 s), beside
the holder and device locks. `$SIMEE_STATE_DIR` moves it, as it moves everything else; without a
state directory the broker methods say so and leases can't be taken. Tables: `schema`,
`config`, `holders`, `maintainer`, `leases`, `sessions` (requests and receipts), `journal`,
`host_stack`, `pools`, `members`, `plan_runs`, `plan_steps`, `incidents`. Plan artifacts are
files under `broker/plans/`; the perf store gets each run's step timings as a series (#2468).

Why SQLite and not JSON lines under the state directory (simee's other state):

- **Peers without an owner.** Several processes write the same records (a lease taken in
  `simee mcp`, revert claimed by the desktop's maintainer). SQLite's locking makes each
  transition atomic across processes; JSON-lines files would need a lock-guarded
  read-modify-write per file and a write-ahead log of our own to make a lease, a session and a
  journal entry change together.
- **Record-before-act.** A journal entry must be durable before its setter runs and change state
  after it; a lease's claim and the device lock's order matter on crash. One transaction says it.
- **Queries.** Receipts in a time window by profile (stats), entries by lease in reverse order,
  members by state and idle age, retention pruning: indexes, not a scan of every file.
- **Migrations.** Versioned schema changes with reader and writer floors (above).
- AutoMobile's broker reached the same answer for the same reasons (one SQLite registry with
  immediate transactions for cross-process admission).

### Linking

A bundled, fixed SQLite in every release build, on every host (owner decision, 2026-12-08,
replacing the earlier "system SQLite by default"): macOS's system library is 3.51.0 today, which
has the WAL-reset bug (below), and `winsqlite3` and Linux distributions vary. Per AGENTS.md's
workspace rules, `rusqlite` goes in root `[workspace.dependencies]` with
`default-features = false` and no features, referenced by `sim-broker` only with
`{ workspace = true }`:

- `sim-broker`'s feature `bundled-sqlite` turns on rusqlite's `bundled` (SQLite's C, compiled
  with the host's C compiler; the MSVC build tools alone on Windows). `sim-api` forwards it, and
  `simee` and the desktop put it in their `default` features beside `tls` and `inspect`, so every
  release build has it. The bundled version is pinned by the `libsqlite3-sys` version in
  `Cargo.lock`; a bump below 3.51.3 fails the startup check below in every test run.
- `--no-default-features` builds (the cross-target clippy runs, which compile no C, and any dev
  build that asks for it) link the system library instead: `libsqlite3` on macOS and Linux,
  `winsqlite3.dll` on Windows (feature `winsqlite3`, in `sim-broker`'s
  `[target.'cfg(windows)'.dependencies]`). Clippy doesn't link, so the lint runs need neither.

The schema uses only SQL that 3.44 and later have (no `STRICT` tables, no `RETURNING`), so a dev
build on a fixed system library reads the same store. Other features of rusqlite (serde, chrono,
backups) stay off: rows are mapped by hand to `sim-core`'s types.

### The SQLite environment

- **Local disks only.** SQLite's locking is unreliable on network filesystems, and WAL doesn't
  work on them at all. Opening the store checks the state directory's filesystem (`statfs`'s type
  through rustix on macOS and Linux: `nfs`, `smbfs`, `afpfs`, `webdav`, `cifs`, FUSE network
  mounts; a UNC path on Windows) and refuses with `broker_state_dir_remote`, naming the type and
  `SIMEE_STATE_DIR` as the way to move it.
- **Short reads.** No read transaction spans device work or a lock wait: a read collects its
  rows and ends before anything else runs, so a checkpoint is never held back by a reader parked
  on a slow device.
- **Sync.** `synchronous=NORMAL` by default; the transaction that writes a journal `intent` (and
  the one that takes a lease) runs with `synchronous=FULL`. On macOS `fsync` leaves data in the
  drive's cache, so those transactions also set `PRAGMA fullfsync=ON` (`F_FULLFSYNC`), and only
  then does a power loss not lose an intent whose setter ran. Linux and Windows flush the drive
  cache with `synchronous=FULL` alone. `F_FULLFSYNC` costs milliseconds per commit, which is why
  it is limited to these transactions; taps and other `Exempt` calls write no intent.
- **The WAL-reset bug.** SQLite's own documentation ([wal.html](https://sqlite.org/wal.html),
  "The WAL-Reset Bug", checked 2026-12-08) describes a race between a write and a checkpoint on
  two connections to one WAL database that can silently lose pages, present from 3.7.0 through
  3.51.2 and fixed in 3.51.3 (2026-03-13), with backports in 3.50.7 and 3.44.6. This store is
  that usage: many processes writing and checkpointing one file. A library is *fixed* if it is
  3.51.3 or later, 3.50.7 or later in the 3.50 line, or 3.44.6 or later in the 3.44 line
  (`sim_core::broker::sqlite_fixed`, unit-tested); `schema.min_sqlite` names this rule's floor.
  With the bundled library:
  - The store is always WAL. There is no rollback-journal mode and no switching between them.
  - At open, every process asserts that `sqlite_version()` is fixed, and records it in its
    `holders` row. A release build that fails the assert loaded a different library than it was
    built with (an interposed `libsqlite3`, a packaging mistake) and refuses as below.
  - Creation is atomic: a process that finds no `broker.db` builds `broker.db.<nonce>.tmp` (WAL
    mode, schema v1), closes it (which checkpoints and removes its `-wal`), hard-links it to
    `broker.db` (which fails if another process won the race) and removes the temporary name. A
    racing opener sees no file or a complete WAL store, never a 0-byte or half-written header.
  - A process whose library is not fixed (only a `--no-default-features` build on an affected
    system library) never creates, opens or writes the store: broker methods and every mutating
    device call fail with `broker_sqlite_affected`, naming its version, the fixed versions and
    "build with default features". It fails closed, because without the store it can't tell a
    leased device from a free one. Reads of devices still work.
  - A header that says rollback journal (bytes 18 and 19 are 1, not WAL's 2) on an existing store
    means it wasn't made by simee or was
    damaged: every process refuses with `broker_store_foreign` and leaves the file alone.
  - `simee broker doctor` reports the library version, whether it is fixed, the header's mode and
    every live holder's version.

## How clients see ownership

| Client | Takes leases | Sees |
| --- | --- | --- |
| CLI | `simee lease <device> [--ttl 600]` prints the token; `export SIMEE_LEASE=...` (one or several, comma-separated) makes later commands its holder; `simee session open --requires '<json>'`, `simee session close` | `simee devices` and `simee info` show `leased by <owner> (session ..., expires in ...)`; `simee leases`, `simee sessions` |
| `simee serve` (JSON lines) | Per call, with `lease`; `bind: "connection"` ties a lease to the socket connection | The same fields in `devices`/`info` (`lease: {owner, session, expires_at}`) |
| MCP | Leases the server took for a client are bound to that client's MCP session; the server adds the token to that client's later calls, so an agent never handles it | `simee://sessions` and `simee://leases` resources with change notifications; the policy pattern `@leased` (the devices this client holds), beside `@created`; `force` asks for confirmation |
| Desktop | Any input on an unleased device takes an implicit lease (`owner: desktop`, 30 s, renewed by input, `journal: false`); watching takes none | A holder badge on the device; input disabled while another client holds it, with "Take over" (`force`, with confirmation, never past `journal`); a pool and session list (#2494) |
| AutoMobile | `session_open` per test or agent session, `bind: "ttl"` renewed by its calls | Its own sessions; `device_owned_by_other` when it names a device it doesn't hold, including one a person is using in the desktop |

A refusal always names the holder's label, its session and when the lease ends, and how to take
it (`force`), never the token. The MCP policy's argument allowlist gains `lease` and `backend` so
a client under a policy can send them.

## What AutoMobile keeps

Almost nothing of the broker:

- **Its agent-facing tool layer** (tool names, response shaping, prompts) until its MCP server
  is a thin pass-through to `simee mcp`. Each tool call carries the session's lease.
- **The execution owner's lifetime.** The process that runs a test or an agent session opens the
  simee session, keeps its lease alive by calling (or `device_lease_renew` when idle longer than
  half the TTL) and closes it; on its exit the TTL ends the lease. AutoMobile's keeper heartbeat
  becomes this.
- **Its session config document** (`AUTOMOBILE_SESSION_CONFIG`), translated to `session_open`
  (or sent as is, through `from_automobile_v1`).

Requirements, defaults and catalogs, pools, admission, receipts and stats, the journal and
resets, keep-awake, appearance sync and plan execution all live in simee.

## Migration from AutoMobile's daemon

The two must never both broker the same device, and simee never adopts AutoMobile's
`ambroker-*` devices or its receipts (owner decision): each host drains AutoMobile's pool, then
switches. The steps keep AutoMobile working throughout:

1. **Primitives, AutoMobile still brokering** (#2461 to #2464). AutoMobile's daemon takes a simee
   `device_lease` on each device it assigns and passes the token, so simee's other clients
   (desktop, other agents) see it as held. It switches its setters, keep-awake and resets to
   simee's journaled methods one family at a time; its own journal shrinks as simee's grows.
2. **simee as the provider** (#2465, #2466). AutoMobile gains a provider switch: with it, its
   `daemon/prepareSession`, `sessionRequestStatus`, `releaseBrokerSession` and
   `sessionRequirementCapability` call `session_open`, `session_status`, `session_close` and
   `session_requirement_check`. `sessionRequestStatus` polls `session_status` (no token); when it
   finds the session ready and has no token in hand, it calls `session_open {request_id, reissue:
   true}` once. Its operator JSON (limits, defaults, reuse modes) converts to
   `broker_config` and `pool_set` calls (a `sim-core` converter with AutoMobile's documented
   configs as fixtures; `simee broker import-config <file>`). Before switching a host, AutoMobile
   drains its own pool (`daemon/drainBrokerPool`); its receipts stay in its own database.
3. **Plans** (#2467, #2468). AutoMobile's plan tools and the runners (#2490, #2491) send plans to
   `plan_run`.
4. **Feeds, then removal** (#2469). With failures, perf and logs on `watch`, AutoMobile deletes
   `src/daemon/sessionBroker/`, `sessionManager/`, `devicePool*`, the claim and observer
   registries and their SQLite migrations, and its MCP server becomes a client of simee's. Strict
   mode becomes the default here.

Environment variables map as follows: `AUTOMOBILE_SESSION_BROKER_CONFIG` to `broker_config` and
`pool_set` (state, not an environment variable); a per-CI-job isolation suffix to
`SIMEE_STATE_DIR` (one broker, queue and ceiling per state directory).

## Implementation order

Ordered by what blocks what; each issue's own "Done when" stands, with the changes listed under
it to bring it in line with this design (the issues still need these edits).

| # | Issue | Lands | Changes to the issue |
| --- | --- | --- | --- |
| 1 | #2428 backend selection | prerequisite (outside `area:broker`) | Accept a `host` declaration for bookkeeping methods |
| 2 | #2461 leases and per-device order | `crates/sim-broker` with the store, schema v1 (`min_reader`, `min_writer`), the bundled SQLite (`bundled-sqlite` in the default features) and the checks at open (the `sqlite_version()` assert, atomic creation by temporary file and hard link, `min_sqlite`, network filesystem), `fullfsync` on macOS, holder slots recording their SQLite version, the maintainer with its heartbeat and `simee broker maintain`; `sim_core::broker` device key, lease state machine and `sl1` token parsing; token generation, the gate and the lease cache in `sim-broker`; `boot_id()` and uptime expiry in `sim-hostclock`, with `QueryUnbiasedInterruptTime` and `GetTickCount64` on Windows and AGENTS.md's `unsafe` list updated to name both; `token_gen` with the previous generation's digest; the `lapsed` state (blocks other writers, never revived); `bind: "pool"` leases with `force` refused; the `lease` parameter (several in `SIMEE_LEASE`); `device_lease*` methods; strict mode (off); the gate in `methods::call`, the desktop's HID and console paths (with the implicit lease), `route.rs`, `stream.rs` and `tag_made`; a minimal refusal message for desktop input the gate refuses (the holder and when its lease ends; #2494's badge replaces it); the device lock in the order above with `Held` and deadlines, several devices in key-digest order; `Session` renamed `Conn` | Store lands here (the `b-store` placeholder in #2465 is this issue); devices are typed keys, never serials; the gate checks every device a call names; no observer registration (reads are open); MCP policy allowlist gains `lease`; `@leased` |
| 3 | #2462 journal | `journal`, `journal_revert`, the kind enum in `sim-core` with `kind_v`, `COVERAGE` and its test, prior and applied values with the divergence check, entry states, `pending` kept beside the last confirmed `applied`, `applied` as a read-back, Android incarnation nonces (written by create, clone and `golden_ensure`), boot-volatile kinds, `deferred` entries for a device that isn't booted (run at the first device lock on a booted incarnation, per device boot id, by every boot path), the `host` key space with its holder stacks and host-key locks, redaction | Journal belongs to a lease (`device_lease {journal}`), no separate start; side-effecting reverts are `Dirty`; a missing target counts as reverted; `farm_ceiling` and the Xcode pin are `Exempt` |
| 4 | #2463 keep-awake, appearance | `screen_awake`, `appearance {follow_host}` on the journal; the host appearance watcher in the maintainer | "Restored on server exit" becomes: on lease end; a `ttl` lease survives a server restart, so its keep-awake does too |
| 5 | #2464 reset | `reset` and the disposition ladder; quarantine; a broker-created device that isn't booted starts at `baseline`, except under a forced release, which defers | The ladder is also the release disposition; it stops at `journal` for devices the broker didn't create and for forced takeovers |
| 6 | #2467 plan format | `sim_plan::plan` (pure; can start any time after this design) | Stays in `sim-core`; choose a pure-Rust YAML parser that reports line and column, tested against AutoMobile's plan corpus |
| 7 | #2466 pools | `sim_core::broker::pool`, `pool_*` methods, warm-up and shedding by verdict | Warm-up uses `admission: refuse` and yields to waiting sessions; `backoff` sheds idle members |
| 8 | #2465 sessions | `sim_core::broker::admission` and its decision order, `session_*`, `sessions`, `session_requirement_check`, `broker_config` (strict, per-kind retention), `broker_stats`, receipts, `from_automobile_v1`, the config converter, restart recovery tests | Storage is SQLite (decided here); `request_id` replay and `reissue: true` on `session_open` rotate the lease secret when the session is ready (`session_status` never does), and `request_id` of at least 122 random bits (AutoMobile's v4 UUIDs accepted); refusal codes; retention 30 days by default, per kind; no adoption of `ambroker-*` devices or receipts |
| 9 | #2468 plan runs | `plan_*` methods over the dispatcher, run rows, artifacts, perf series | Runs are not resumed after a crash (`interrupted`) |
| 10 | #2469 feeds and incidents | `watch` feeds, `device_incident(s)` rows in the broker store; strict mode on by default once AutoMobile's broker is removed | Incidents live in the broker store |
| 11 | #2494 desktop ownership | Holder badge, take over, pools and sessions view | Reads `device_leases`, `sessions`, `pools`; the implicit input lease itself lands in #2461 |

#2463 and #2464 can proceed in parallel once #2462 lands. #2466 needs #2464 (members reset
through the ladder). #2465 needs #2466 (a session's first choice is an idle pool member) and
#2464 (a session's release runs the ladder), so it comes after both. #2467 is independent of all
of them; #2468 needs #2467, and #2465 for `plan_run {session}`.

## Not in this design

- Physical devices (#2425, #2426): a lease and journal work on any device simee can name; pools
  create only virtual devices. Their device key is a later addition to the key's platforms.
- Remote devices served by another host's broker (AutoMobile's `session-broker-remote-devices.md`):
  a later issue; a remote client today reaches a broker through `simee mcp --http`.
- Pinned exports (`prepareId`/`requestDigest`): `request_id` replay covers the case AutoMobile
  used them for; add them only if a client needs a receipt past its retention.
- One broker across state directories: two state directories are two brokers that can't see
  each other's leases, as two farm queues can't.
