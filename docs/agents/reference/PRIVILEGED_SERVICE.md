# Fixed privileged operations

The account broker delegates root mutations to installed fixed services. This
service owns background enrollment/OOM floor, every-thread priority, storage
counters, process I/O census, dedicated cores, and safe HID grants. Sleep is the
account's own logind request ([sleep](PRIVILEGED_SUSPEND.md)); this service
performs none. [Launch/host updates](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command)
require explicit **`sudo make run-fast`** after landing, then plain launch or
**Restart SeedDesk**. Builds, automatic merges, and Restart never install the
root-owned `/usr/lib/seeddesk/privileged-service.py` or its modules. Python runs
`-I -B`, without checkout imports or a runtime-selected program.

## Account, login and authorization

- **Identity & sockets**: Package-owned `privileged-account-v1.json` records the
  sudo-invoking account's NSS name/UID; the service validates both lookup
  directions and protected-file provenance. The fixed spawner alone writes
  `/run/seeddesk/login-session` from verified logind facts; session startup
  verifies the record against logind and its root-prepared supervisor group,
  refusing visibly on missing or unsafe state. Both the record and its
  root-owned `0711` parent must be non-symlink and unwritable by the account.
  Clients select no account, session, cgroup, or path. `/run/seeddesk-privileged/control`
  (mode `0600`, installed account's UID templated into the socket unit with the
  account record, outside the broker's runtime directory) blocks other local
  accounts from connecting or triggering activation.
- **Admission & slots**: Kernel credentials authorize the installed account or
  retained root peer admission (root connects through DAC override; root
  admission is no broker route). Clients authenticate immutable root.
  Authentication precedes one of 16 worker slots; transient accept/worker-start
  failure closes the request and releases its slot. Ordinary requests have a 1s
  deadline per service stage; exit diagnostics declare longer budgets. Partial
  input never resets the deadline. Complete bounded payload/FD preparation
  precedes the mutation lock (handlers receive prepared data, not streams);
  requested peer identity comes from a separately owned kernel pidfd; lock wait
  is at most 250 ms and the remaining deadline. `EMFILE` exits for systemd
  descriptor-table recovery; system-wide `ENFILE` uses bounded retry instead of
  restart storms. PID credentials are signed, UID/GID unsigned. One shared
  census sampler serves callers.
- **Target & call rules**: Targets must be live process-leader pidfds via
  `SCM_RIGHTS` (PID derived in the service's own namespace; proc identity
  pinned). Real, effective, and saved UIDs must all match the account; priority
  also checks start ticks, excludes background descendants, and validates each
  thread's three UIDs. Pinned proc attributes prevent pathname reads/OOM writes
  after PID reuse. SeedDesk's maintainer approved account-wide self-enrollment
  (SSH, terminals, parallel logins), account-wide priority (including user
  services), and a targetless census covering root/kernel/other-account counters.
  Enrollment accepts **only the calling account process itself**, proved against
  `SO_PEERPIDFD`. No arbitrary command, signal, content reader, file, or
  credential-change operation exists; root-opened writable cgroup files are never
  handed to account callers because open-time credentials would allow arbitrary
  numeric process writes.

## Unprivileged operation services

Only operations needing uid 0 run in the root control service. Both operation
units are systemd `DynamicUser` services with no uid 0, no account database
entry, no `CAP_DAC_OVERRIDE`, and syscall filters denying `process_vm_writev`,
`process_vm_readv`, `ptrace`, and `pidfd_getfd` across all three units (after
allowing `@system-service`, whose `@ipc` includes the first two); they check
pidfd identity, all three UIDs, background, and login boundaries read from
world-readable `/proc` and cgroup files:
- `seeddesk-privileged-io.service` (`/run/seeddesk-privileged/process-io`, ops
  4–5): keeps only `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH` (needed for other
  accounts' `/proc/<pid>/io`) and mounts `/proc` read-only. Dropping uid 0 and
  `CAP_DAC_OVERRIDE`, denying those syscalls, and RO `/proc` block writes to
  root-owned files and `/proc/<pid>/mem` (a second barrier alongside
  `CAP_DAC_OVERRIDE` removal) while keeping `/proc/<pid>/io` readable. This
  narrows write exposure without eliminating read/escape authority: if
  compromised, `CAP_SYS_PTRACE` + `CAP_DAC_READ_SEARCH` still allow reading all
  host `/proc/<pid>/mem` and host files (bypassing `ProtectHome` and
  `PrivateTmp` via `/proc/1/root`) and writing world-writable host paths and
  sockets via `/proc/1/root`.
- `seeddesk-privileged-priority.service` (`/run/seeddesk-privileged/priority`,
  op 3): keeps only `CAP_SYS_NICE`.
- **Handoff & control capabilities**: Clients reach every operation through the
  control socket. After peer auth and header decode, control passes the
  connection and target pidfds over `SCM_RIGHTS` to the operation's root-only
  `0600` socket and closes its copies. The receiving service accepts only a root
  sender, repeats peer and header checks (refusing unserved ops), and answers
  on that connection (client still sees peer as root). Its deadline and 16 slots
  start at handoff; it exits after 60s idle and its socket starts it again. A
  fresh process-I/O service samples on demand (coalescing concurrent callers and
  reusing a fresh snapshot across bursts without polling while idle); an
  unreachable service fails the request. Control starts their sockets; requests activate
  the services; stopping/restarting control propagates to their services and
  sockets. Control keeps `CAP_DAC_OVERRIDE` (account-owned `oom_score_adj`,
  account cgroups) and `CAP_SYS_RESOURCE` without `CAP_SYS_PTRACE`, so kernel
  ptrace checks block uid 0 from reaching PID 1's or another capable process's
  `/proc/<pid>/root` or `mem` around `ProtectSystem`. A uid 0 process holding a
  subset of those two capabilities (e.g., capability-less root) remains
  reachable; nothing it uses needs ptrace (`stat`, `status`, `cgroup`,
  `mountinfo` are readable without it).

## Version 1 protocol

One `AF_UNIX` connection carries one little-endian 20-byte `SDV1` header: op at
byte 4, zero at 5–7, signed niceness at 8–11, unsigned start ticks at 12–19.
Priority uses niceness; priority/fresh I/O use start ticks; other base-operation
fields are zero. Enrollment, priority, and fresh I/O take one pidfd;
probe/census take none. Future versions must keep accepting `SDV1` for older
installed clients; retired sleep ops 50–55 return outcome `5` (malformed), like
any unknown operation ([sleep](PRIVILEGED_SUSPEND.md#retired-root-operations)).
Operation-specific extensions have their own fields.

| Operation | Fixed behavior/reply |
| --- | --- |
| 1, probe | Outcome then installed account `u32` UID, compared locally. |
| 2, enrollment | Self-only move to `/seeddesk-background-work.service/work`, membership confirmation, pinned `oom_score_adj=1000` write/readback, and liveness check (adopted login required; no leave op). |
| 3, priority | −10..19, two full thread passes, ≤4096 threads/pass, deadline checked before each mutation (gone threads ignored; oversize/incomplete passes fail, possibly after partial changes). |
| 4, census | Outcome, `u32` length, and `process-io-v1` JSON (≤8 MiB / 16384 entries). |
| 5, fresh process I/O | Outcome and four `u64`s (start ticks, read/write/cancelled-write bytes); account/login/background checks apply; unreadable or malformed required read/write counters are unavailable. |

Outcomes: `1` applied, `2` gone, `3` not yours, `4` background, `5` malformed,
`6` failed. Census schema 1 (`sampled_monotonic_ns`, `available`,
`delay_accounting`, `clock_ticks_per_second`, `processes[]` with only `pid`,
`start_ticks`, `read_bytes`, `write_bytes`, `cancelled_write_bytes`,
`blkio_delay_ticks`) sums waiting across all threads and omits no-storage/no-wait
entries; unreadable I/O contributes zero bytes while observed waiting remains. No
names, commands, paths, character I/O, or contents are returned. The broker
validates before publishing account-owned mode-`0600` tmpfs output. Rates
retain PID/start identity; QEMU profiling uses fresh requests, not the census
clock, subtracting cancelled writes and preserving unavailable semantics.

## Remaining numeric-ID window & accepted interference

- **Dedicated-core group authority**: [Operations 30–34](ROOTLESS_DEDICATED_CORES.md#process-and-group-authority)
  carry the same numeric-PID window.
- **Numeric process and thread identifiers**: SeedDesk's maintainer accepted the
  existing numeric cgroup-PID/setpriority-TID window with checks retained. A pidfd
  proves live identity, not number reservation after exit/reaping; worker TIDs
  can recycle while their leader lives. Checks bracket mutation via original
  pidfds/pinned proc identity but cannot undo a syscall already applied to a
  recycled number, and descheduling leaves no strict check-to-syscall time
  bound. A race can slow an unrelated process/thread, boost its priority against
  competitors, or (for dedicated-core PID reuse) move an unrelated process into a
  group later killed by op 33; repeated attacks can repeat scheduling damage. No
  credentials/file/execution rights are gained, and OOM writes remain pinned to
  the original attribute. There is no ptrace attachment, stop, or debugger
  exclusion; post-checks detect uncertainty rather than making authorization
  atomic.
- **Same-account interference**: Any account program can repeatedly occupy all
  16 worker slots to starve peers. Network operations can fill 4096 launch groups
  or remove a proven fresh empty group; failed launch-group creation falls back
  to the login's delegated `seeddesk` group. These accepted same-account effects
  grant no privilege.

## Callers and transition

`run-background` self-enrolls then execs, preserving PID, parent,
session/process group, streams, and inherited FDs. The
`/run/seeddesk/background-work` environment value is only an offer marker:
advertised enrollment failure retries once after 2.25s; persistent failure
reports both errors, applies niceness ≥10, withdraws aggregate CPU/cgroup claims,
and execs; absent advertisement adds no attempt/wait. Installed
broker/controller have matching verified build IDs, and the account broker
requires the fixed group and service at startup. Providers, gates, builders, and
validation retain bubblewrap leases, cancellation fences, descendants,
parent-death signaling, and child accounting; pool jobs stay immediate children
of the delegated parent (preserving CPU/memory/optional-I/O controls and
VM/non-VM CPU weights 1000/100). The fixed top-level idle/`MemoryHigh`/reserve
policy and dynamic dedicated-core updates remain. Priority keeps `SDP1`, Task
Manager keeps its census format (failures report unavailable rather than
invented rates), the stable cgroup mount sees recreated groups, readiness
refresh is off-loop, and launch reads a cached boolean. See
[background lifecycle](ROOTLESS_BACKGROUND_WORK.md).

## Runtime modules and systemd restrictions

- **Modules**: Product code is `root/privileged_service/`; package assembly is
  `root/scripts/host_privileged_service.py`. Operation packages export
  `OPERATION` (fixed number, FD count, allowed fields, mutation flag, handler);
  context supplies authenticated account/peer, FDs, deadline, and optional
  sampled document, never caller-selected paths/accounts. Discovery loads
  immediate installed packages with regular `__init__.py`, rejects duplicate
  numbers, excludes namespace leftovers, and installs modules only (no
  bytecode/mappings). New operations need fixed validation, capability review,
  their own `tjm.json` naming applicable Rust/package/actual VM jobs, and
  explicit host installation.
- **Hardening**: Control retains only `CAP_DAC_OVERRIDE` and `CAP_SYS_RESOURCE`
  (establishing inherited `oom_score_adj_min`, not just current score 1000; see
  [kernel implementation](https://github.com/torvalds/linux/blob/v6.12/fs/proc/base.c)).
  All three units use `@system-service`/EPERM, native syscall architecture,
  namespace/realtime restrictions, locked personality, W^X, private devices,
  hostname, and protected kernel APIs. Only `/sys/fs/cgroup` is a
  `ReadWritePaths` exception for control, with `system.slice`, `init.scope`, and
  `machine.slice` mounted RO below it (dedicated cores accept only origins
  inside the account's `user-<uid>.slice`, whose return stays writable);
  operation units protect all control groups. Proc inspection/OOM attributes
  stay available without exposing proc tunables. There is no private PID
  namespace/`ProtectProc`; census reads `/proc/sys/kernel/task_delayacct`, so
  only priority sets `ProcSubset=pid`. Only priority sets `PrivateNetwork`
  (systemd remounts `/sys` for private netns, which the others need for
  cgroups). None sets `IPAddressDeny`: `RestrictAddressFamilies=AF_UNIX` forbids
  IP sockets, and the network service's machine-wide counters at cgroup root
  forbid per-unit IP firewall programs below it. Limits: 32 tasks, 256 FDs, 256
  MiB, 2s restart backoff; no extra HID mount-table capability is required.
- **Validation & release**: Deterministic fixtures exercise actual modules,
  injected clocks, protocol/authorization, recovery, limits, and package
  capabilities. Existing VM enrollment checks current OOM score, **not** kernel
  refusal to lower it in children; scratch-proc tests cannot prove that floor
  or every hardened-unit operation. Approved HID and dedicated-core witnesses
  cover only their linked claims. Census runs through the package-owned native
  shared library `/usr/lib/seeddesk/privileged-census.so` on demand and off-loop
  (at most ~1 Hz via coalesced caching, with zero background polling while idle).
  Stable service changes have **no Try preview → Merge untested → explicit host update**.

## Related fixed and delegated services

- **Application groups and network counters**: [Rootless network](ROOTLESS_NETWORK.md)
  owns application-group and network-counter operations on its independent
  socket/capability budget, including focus markers and restart recovery; it does
  not widen this service.
- **Raw HID access**: [Rootless HID](ROOTLESS_HID.md) owns 40–41, kernel
  mount/report provenance, account ACLs, restoration journals, and accepted
  races. PID 1 or the authenticated peer's mount table proves the received
  pinned whole-devtmpfs mount without unit relaxation.
- **Launch namespaces and session filesystems**: The separately packaged
  [fixed launch component](ROOTLESS_LAUNCH.md) owns native
  launch/session-filesystem recipes, account-before-exec, and pidfd/guard
  supervision; its capabilities do not widen this hardened service.
