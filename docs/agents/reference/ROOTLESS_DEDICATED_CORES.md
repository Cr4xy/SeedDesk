# Dedicated cores in the fixed root service

The account broker owns `CoreMap` and allocation policy; `seeddesk-privileged` owns kernel mutations ([its installation rules](PRIVILEGED_SERVICE.md); failures stay visible, and the broker never writes partitions itself). Top-level `/seeddesk-dedicated-cores-<n>` cpuset partitions (`cpuset.cpus.partition=root`) provide **CPU scheduler partitioning** for account-wide targets: normal user-space threads stay off assigned cores, while hardware IRQs, softirqs, per-CPU kernel threads, shared L2/L3 caches, memory bandwidth, GPU queues, and global kernel locks remain shared (CPU hotplug or suspend/resume can invalidate a partition). The service chooses numeric names; callers supply no names or paths. Per-launch groups are possible recorded origins, not cpuset partitions ([account launch](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command)).

## Version-one protocol

Uses the shared `SDV1` header; each CPU mask is a little-endian `u32` count followed by strictly ascending `u32` IDs (max 4096 entries). Ops 30, 31, and 34 carry three masks.

| Code | Request | Mechanism |
| --- | --- | --- |
| 30 | Target pidfd, header start ticks, dedicated/transition/settled masks | Create/resize recorded partition; return applied byte + `u64` handle. |
| 31 | Header handle, empty/transition/settled masks | Return members and remove partition, including after leader exit. |
| 32 | Header handle only | Normal cleanup using recorded origins. |
| 33 | Header handle only | Kill stale group with `cgroup.kill`, then remove it. |
| 34 | Zero header value, desired/empty/empty masks | Restore only the fixed background cpuset. |

- Outcome 9: ending members or a kernel group still awaits retirement; client waits on pidfds/`cgroup.events` and retries bounded passes (30 s release, 5 s stale kill). Request deadline: 1 s; mutation-lock budget: 250 ms; failed or expired apply gets a separate fixed 1 s rollback budget.
- Validation: against root-effective online CPUs and whole SMT cores, excluding other partitions. Desktop reserve = `min(ceil(cores/4), floor(cores/2))` whole cores; max aggregate dedication = `min(floor(cores/2), cores - reserve - 1)` whole cores. Settled background masks include all nondedicated cores except reserve; transition masks subtract the old dedication. Op 34 and unknown-handle 31 cannot write arbitrary subsets. Background narrows before partition mutation, then widens to settled (failed final widening may leave the narrower mask).
- Partitions are mode 0755 for broker observations (attributes remain root-only); these ops need no capability or syscall allowance of their own.

## Process and group authority

- Incoming targets and existing descendants must have all three UIDs equal to the installed account. Service pins target pidfd/start ticks and performs two descendant passes, excluding background/dedication members. Account user services and parallel logins in the account's user slice remain valid targets.
- Release/cleanup operate on the protected group's recorded dev/inode and actual kernel members. Root/mixed-UID children born inside are returned or killed too; outside root processes cannot be selected. Normal exit returns members; only stale cleanup kills. For an unrecorded handle, 32 and 33 accept only a root-owned `/seeddesk-dedicated-cores-<n>` group; 32 returns members to the login scope.
- Only processes whose origin is inside `/user.slice/user-<uid>.slice` are dedicated or followed (a target already in its dedication is resized): the unit mounts `system.slice`, `init.scope`, and `machine.slice` read-only, so nothing could return there. Return uses the recorded origin while its dev/inode matches; otherwise it uses the nearest existing ancestor inside `/user.slice/user-<uid>.slice` or the adopted login scope, never another account/system group. The validated destination FD stays pinned.
- Accepted [numeric-PID window](PRIVILEGED_SERVICE.md): pidfds and pinned `/proc` identity bracket `cgroup.procs` writes, but cannot make numeric kernel interfaces atomic. PID reuse during that interval could move an unrelated process into a dedication and allow op 33 to kill it; post-checks detect uncertainty, not undo a kill. Descendants gone/refused before a move are ignorable; refusal after a write aborts apply and triggers rollback.

## Protected state and uncertain replies

- `/run/seeddesk-privileged/dedicated-cores` is root-owned mode 0700 and survives service restart. Atomic mode-0600 records bind handle, group/origin inodes, and account (max 4096 records, 64 KiB each, 4 MiB total). A single `.pending` file is replaced under the lock; journaling precedes mutation, retaining cleanup authority after failed rollback. Process enumeration is bounded to 16384.
- Uncertain new apply: client checks pinned target membership and cleans up only that numeric dedication via 32, preserving the original error. Uncertain resize: exact requested masks adopt new plan; exact old masks retain the error; other masks attempt old-plan restoration via 30. Recovery refusals stay visible. Release reads actual free CPUs so a known handle remains returnable. Recovery never performs privileged broker writes.

## Validation and cost

- Deterministic fixtures cover protocol, planning, CPU invariants, authorization, provenance, rollback, and uncertain recovery; Task Manager's menu, scheduling, and protocol handling also have deterministic coverage.
- The installed witness approved by SeedDesk's maintainer in `vm-full-session-chain`'s `shell-input` proves a real partition, target/descendant moves, all-CPU refusal, and return under the hardened unit. Only full-mode plans containing it use four vCPUs; other guests use two.
