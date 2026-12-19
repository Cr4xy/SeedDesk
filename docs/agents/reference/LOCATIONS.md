# SeedDesk location resolver

[src/locations.conf](../../../src/locations.conf) supplies user-space fixed defaults and the account runtime layout; [root/config/locations.conf](../../../root/config/locations.conf) keeps the privileged table. Only the protected root-owned launch record authorizes account mode; any other selection is refused with `/var/lib/seeddesk` intact.

- Rust compiles the table via [location_source.rs](../../../crates/seeddesk-core/src/location_source.rs) into [locations.rs](../../../crates/seeddesk-core/src/locations.rs); public constants remain aliases. Python's [seeddesk_locations.py](../../../scripts/seeddesk_locations.py) reads it once per process. Shell entrypoints can source it; `make logs` resolves its account controller via Python.
- Embedded Rust scripts use the generated literal macro in `concat!`; Python expands `@NAME@` before sending guest scripts. Standalone collectors receive resolved paths; installed probes/witnesses receive expanded literals.
- `rust_python_and_shell_table_resolve_identical_locations` checks Rust, Python, actual shell values, and intentionally independent literal mirrors in sealing, app network-location protocol, and fixed power, monitor-access (DDC), console, privileged-service, and native-launch packages. Keep those packages independent of a checkout/resolver installation: keep mirrors literal and equality-tested rather than adding dependencies.
- Read the table for names/values rather than maintaining a second reader inventory. `BACKGROUND_WORK_SOCKET_PATH` is a retired listener (its env value stays an offer marker; enrollment uses privileged operation 2 directly). Root artifact paths there are legacy-layout defaults; account callers resolve via `RuntimeLocations`. Caller-supplied locations and existing env overrides stay caller-owned. Application-store/runtime names stay relative to their stores; package paths stay relative to the installation/fixture root, with the controller prefixing `/` for its footprint.
- Keep literal/unchanged: frozen `src/restart_handoff.rs`, login-retention record (inventoried literally by the footprint), and canonical-build store layout/limits. Synthetic data, fixture/probe names, examples, host standard paths, and existing XDG/home/session-derived paths keep their owners—including console selection at `.local/state/seeddesk/session-program` and `.session-program-*` staging under NSS home. Other production defaults under `/var/lib/seeddesk` and `/run/seeddesk`, plus the adjacent executable-probe prefix, belong in the table or an equality-tested independent mirror.
- Resolution adds no daemon or polling (Rust defaults are compile-time constants; Python reads one small table). Generation and parity checks belong to existing build/library jobs.

## Explicit account runtime layout

Every layout belongs to one account (carrying its UID and home). `for_account(uid, nss_home)` constructs account paths without authorizing them; `for_uid` obtains the home from NSS, never `HOME` or `XDG_*`. Python mirrors the same account layout; Rust `resolve` takes a compiled value, Python takes its table name.

The non-root account's NSS home must exist locally, be owned, writable, and searchable by it, and have no symlink ancestor. Ineligibility fails with a plain error naming the repair, never a fallback location or root broker.

| Purpose | Account location |
| --- | --- |
| Protected root | `<NSS home>/.local/share/seeddesk/runtime` |
| Installed build | `runtime/artifact` |
| Desktop state/user applications | `runtime/data/state`, `runtime/data/state/user-applications` |
| Performance | `runtime/data/performance` |
| Crash capsules/reports | `runtime/data/application-crashes`, `runtime/data/reports` |
| Generation staging | `runtime/staged` |
| Session entry | `runtime/artifact/session/seeddesk-session` |
| XDG runtime | `/run/user/<uid>` |
| SeedDesk sockets/runtime leaves | `/run/user/<uid>/seeddesk` |

The table defines account names and installation/import locks, receipts, and staging prefixes; exported legacy constants stay unchanged. `SEEDDESK_RUNTIME_LAYOUT=account-v1` declares a session whose receipt must verify, but grants no production launch authority (only the root-owned mode record can). `/run/seeddesk`, its trusted login record, package files, PAM, and privileged peers stay fixed root paths; only the resolver's closed movable list moves.

## Runtime authority and source sandboxes

- Account trust requires real path components, resolved account owner, no group/other writer, and refusing external hard links on executable/file checks. Fixed system authority still requires immutable root ownership, including sealed-test overflow-owner handling.
- After writable mounts, the final guard hides account runtime, sockets, and aliases exposed by binding children or containing directories, pinning writable account-owned ancestors as mount points (`EBUSY` on replacement) while unrelated entries stay writable, then restores performance read-only. Applies to every source-running agent, gate, diagnostic, manager validation, and hunt, even outside a declared account session.
- The guard prepares storage and sockets as the account: opens private `/run/user/<uid>` without links, creates `seeddesk` mode `0700`, and records boot/device/inode in protected `socket-directory-v1.json` only when creating it. Existing real account-owned directories without group/other write inside the account's `0700` runtime directory can be verified/masked, receiving no creation receipt. Unsafe directories refuse startup. A typed preparation lock serializes creation; concurrent starts wait rather than refuse one another.
- Adoption accepts only the exact receipted directory from this boot: at startup, rename a directory with a mismatched boot/device/inode receipt aside, create a fresh receipted one, and restart/reconnect private buses while preserving kept-login Restart. Strict preparation precedes socket exposure. `SEEDDESK_PERFORMANCE` names current account evidence; retained root performance is historical only. Account layout, storage preparation, and runtime protection failures refuse sandbox startup.
- Divided authority:
  - Installed controllers, catalogs, desktop stores, crash trees, and account operational commands verify the selected account's protected runtime/owner. Legacy root fixtures remain supported; capsule bounds and **Share once** stay.
  - Worktree/build inputs retain account-or-immutable-root rules. Fixed Bubblewrap, system binaries/metadata, package peers, group databases, and maintenance commands retain root authority.
  - Fixed spawner and account runtime removal drop all credentials before opening account code.
- Source sandboxes retain worktree/cache writes, network, performance, permitted hardware, and automatic merging. Hunts use private PIDs/fresh procfs while keeping host-wide load/memory/pressure samples and existing runner/cgroup placement; their host-visible supervisor PID and kernel Unix listener support status, stop, and duplicate-start checks, stuck reports retain bounded content-free local process waits, and they cannot inspect unrelated host processes.
- Root-owned `0644` `BACKGROUND_START_NOTICE_PATH` (`/var/lib/seeddesk/background-start-failed-v1`) reports best-effort background holder failure (cleared on successful start; displayed by the desktop with spawner notices; grants no route or root-work duty).

## Atomic account installation

`runtime_installation::PreparedInstallation::prepare` runs only as the desktop account, opening home/storage ancestors without links and writing through retained directory descriptors. It bounds artifact count/bytes, exclusively copies regular inputs, detects source changes, verifies executables, and probes the complete copied runtime/catalog via the controller callback. Validate copies, never mutable sources; preparation validates and syncs the copied tree before stopping anything.

`commit` publishes one complete directory by rename or `RENAME_EXCHANGE`, keeping the predecessor for rollback; refused/abandoned preparation leaves it intact, and readers' existing directory handles keep the old complete tree. The frozen v1 restart receiver refuses with `75` before stopping anything.

## Verified account activation

- `RuntimeLocations::from_host()` resolves the invoking account via NSS and requires protected root-owned account mode plus a valid protected `runtime-layout-v1.json`; home, mode, or receipt errors fail plainly with no legacy fallback.
- The bounded v1 receipt records UID, artifact/data device/inode pairs, and a private `artifact_nonce` (`rollback_nonce` remains null and is ignored). Verification compares UID, `artifact_nonce`, and both inodes, never device numbers: Btrfs subvolumes (such as Fedora's `/home`) get anonymous mount-time device numbers that change across boots. `artifact_nonce` rejects a replaced artifact directory even under inode reuse, whereas `data` relies on inode identity alone and can still match if a replacement reuses the same inode (e.g. a recreated directory or another Btrfs subvolume root inode `256`).
- Verification requires real components, resolved ownership, no group/other writers or external file links, and installed controller, broker, desktop worker, X server, and session program. Receipt reads neither follow links nor block on special files; the opened inode must be account-owned, regular, single-linked, bounded, and `0600`. Environment alone never selects runtime authority.
- `from_session()` caches only a verified answer per process; `account-v1` must agree at resolution (launch declares it to children). Later receipt/directory changes do not switch a running process; initial failures are retryable after repair. Root operational commands use the isolated maintenance controller; fixed package/PAM/login authority does not move.
- Fixed setup publishes mode only after proving the host has no mode record; the dropped worker installs, publishes the activation receipt, selects the session via unprivileged `--select`, and opens the console. Install-only leaves mode absent. After mode publication, repair failed account launches with plain `make run-fast` (root never follows account paths).
- Installation withdraws the receipt before artifact exchange and assigns a fresh `artifact_nonce` before publishing the receipt; rollback withdraws and gives the predecessor a fresh nonce so inode reuse cannot revive receipts. Refresh the receipt after every committed installation; session and outside-session daemons must agree within one restart.
- Unconfined same-account code modifying runtime/receipt is an accepted risk that never grants root authority. Source sandboxes still mask the tree and aliases, exposing only content-free performance read-only; launchers export the verified performance path before masking, and `SEEDDESK_PERFORMANCE` is diagnostic, never a trust selector.

### In-session application broker endpoints

Repository apps use `seeddesk-app-commons::broker_socket` for fixed endpoints. Only the broker's `account-v1` declaration selects `/run/user/<getuid()>/seeddesk`; missing/other declarations refuse. The adapter requires the app's UID and a real account-owned socket in a `0700` directory, with no caller-selected path or fallback. Apps trust their parent broker as they trust its Wayland socket; re-parsing NSS or receipts cannot defeat same-account impersonation. Outside-session processes use verified `RuntimeLocations::from_host()`.

### Crash windows and the next login

Fixed console and display-manager entries require account mode, refuse any other launch record, and preserve root data; account runtime opens only after all root credentials drop.

Missing/damaged account receipts fail visibly with `make run-fast` repair; malformed/unsafe root records also fail and never downgrade. Due root package work still allows a compatible installed account runtime to start, with a `sudo make run-fast` notice.

Direct account login may atomically refresh to the recorded checkout's committed `HEAD` only when the shared root-work check is current; missing/unchanged builds need no installation, and due/unknown root work keeps the installed runtime and notice. Failed startup/readiness of a newer build falls back once behind the lock screen to its retained account predecessor, naming the build actually running.
