# Fresh-install test

## Native development diagnostic

Run a commit's full authoritative gate inside a disposable native installation. Create that profile's `base` first:

```sh
make fresh-install-test ARGS='--distro arch base'
make fresh-install-test ARGS='--distro arch develop --revision HEAD --keep'
```

Manual guests build SeedDesk themselves, so `--distro mint|arch|ubuntu|fedora` selects the **guest** independently of the host (default: `mint`). These diagnostics sit outside Test Jobs and accept nothing.

- **Sizing and admission:** `develop` defaults to 4 vCPUs, 8 GiB RAM, 128 GiB disk growth target, 100 GiB working-filesystem admission, and 1 GiB cache allowance. Other manual modes use 4 vCPUs / 8 GiB; `base` installation uses at most 4 vCPUs / 4 GiB. `--cpus`, `--memory-mib`, `--disk-gib`, and `--free-gib` size an experiment. Self-admitted commands declare guest RAM + 2 GiB to the pool; already-admitted suite commands keep their enclosing ceiling. Disk capacity never shrinks an existing filesystem; summaries distinguish requested capacity, actual capacity, and allocated bytes. Development preparation adds root-expansion tools outside SeedDesk's claims.
- **Guest execution:** The guest receives the exact commit and ancestry, installs dev dependencies, reboots when needed, and verifies account KVM access (nested virtualization must be enabled on the outer host). Account `make gate-info` and plain `make check` run without sudo; cold guests have no proofs and run all pending jobs, including their distribution's four VM modes. Afterward the diagnostic exercises account activation and plain `make run-fast` / `make run`. Provider sign-in and a real chat/VM lab remain manual: never copy provider credentials into a guest.

Resume a durably stopped kept `develop` attempt:

```sh
make fresh-install-test ARGS='--distro arch develop --resume .artifacts/fresh-install/<previous-develop-run> --revision HEAD --keep'
```

- Flattens a copy under the source lease, preserving report/disk, firmware, native proofs, and caches, and searches every mounted per-disk cache part (plus the shared cache's legacy `working/` folder) for the kept run's recorded `working_directory`.
- Profile/audio variant must match; the guest checkout must be clean canonical `main` without unfinished Git operations. No host proofs are imported; a failed recorded shutdown refuses resume.
- Summaries record origin, previous revision, and guest freshness. A resumed pass establishes only that guest's result; finish clean-machine validation without `--resume`.
- `--reuse-stopped-overlay` transfers disk/firmware by same-filesystem rename under both attempt leases, consuming the old kept disk (old reports remain; custody/inode receipts identify the new owner). Live sources, linked or nonregular images, and existing destinations refuse; partial transfers roll back before boot. If the kept disk lies on a different storage location/filesystem than the chosen run disk, it refuses with a plain message naming the corresponding `--resume` command without `--reuse-stopped-overlay` (which copies onto the chosen filesystem). Reclaim superseded disks via the lease-checked cleaner.

Select existing jobs for diagnosis instead of a complete native gate:

```sh
make fresh-install-test ARGS='--distro arch develop --resume .artifacts/fresh-install/<previous-develop-run> --revision HEAD --diagnostic-job vm-full-media-reload --keep'
```

- `--diagnostic-job` runs account `make gate-info` then ordinary `make job ID=…`. It writes no proof, skips the launch lifecycle, and always records `diagnostic: true` / `native_gate_passed: false`; follow repairs with ordinary `develop`. VM jobs run their full declared chain/prerequisites (no VM case filter). `make test-vm` belongs to Mutator's authenticated broker and is unavailable in this ordinary guest checkout. Discovery and reverse-distribution options cannot combine with selected-job diagnosis.
- Pass jobs by repeating the flag, comma-separating IDs, or using `--diagnostic-job @PATH` for a worktree-local whitespace-separated file (64 KiB max; keep with evidence). Empty, unknown, or duplicate IDs refuse before admission.
- Default parallelism is 1 requester (including pool waits). `--diagnostic-parallelism N` allows a bounded cohort with independent ordinary pool admission per job (changing no pool setting); only the first job gets the startup observer. `--diagnostic-stop-on-failure` retains unstarted jobs. A reported memory-ceiling kill or launcher SIGKILL stops keep-going; SIGKILL alone is not diagnosed as OOM and raises no ceiling.
- `--discovery` runs `make test-all-profile KEEP_GOING=1 VM_KEEP_GOING=1`, continuing independent work without proofs, and never sets `native_gate_passed` (only a complete ordinary `make check` can). `--reverse-distro ubuntu` additionally runs Ubuntu base/run inside the guest as separate manual diagnostics.

Arch's separately cached PulseAudio variant leaves the default stock PipeWire-Pulse base intact:

```sh
make fresh-install-test ARGS='--distro arch --audio-provider pulseaudio base'
make fresh-install-test ARGS='--distro arch --audio-provider pulseaudio develop --revision HEAD'
```

Before/after provider identity and package metadata must match apart from the new dev claim in pacman's computed dependency list; a provider change fails the diagnostic. See [Arch status](ARCH_STATUS.md) for remaining native validation.

- **Stalls, observers, and evidence:** Long dev commands have no overall cap. A stall requires neither output nor owned-process CPU/I/O progress for `--stall-seconds` (default 1800); compilation counts. Before terminating its command group, the tool records process states/waits. Passive startup/nested-VM observations are bounded, read-only, explicit about missing evidence, and never count as command progress, assert a result, or establish lock ownership; observer/publication failure cannot alter the gate command or result. See [`development_startup_observer.py`](../../../tools/fresh-install/development_startup_observer.py), [`development_runner.py`](../../../tools/fresh-install/development_runner.py), and [`develop_guest.py`](../../../tools/fresh-install/develop_guest.py).
- `development-evidence.tar.gz` retains job/VM logs, gate history, and command observations; `retained-paths.json` names absent evidence. QEMU exit receipts separate natural exit, requested quit, and forced kill; cgroup counter changes alone identify no killed process. Keep the host checkout fixed and park via the ordinary broker workflow. The optional [upgrade diagnostic](FRESH_INSTALL_UPGRADE.md) checks persisted state through the installed Restart route.

## Ubuntu 24.04 desktop profile

Ubuntu uses an unmodified 24.04.2 desktop ISO (GNOME/GDM), not a cloud/server image; SeedDesk's maintainer approved it without a Test Job or VM acceptance case. ISO/cache pins live in [`guest_profiles.py`](../../../tools/fresh-install/guest_profiles.py); provenance is the [official ISO archive](https://old-releases.ubuntu.com/releases/24.04.2/) and [checksums](https://old-releases.ubuntu.com/releases/24.04.2/SHA256SUMS).

```sh
make fresh-install-test ARGS='--distro ubuntu base'
make fresh-install-test ARGS='--distro ubuntu control --keep'
make fresh-install-test ARGS='--distro ubuntu control --revision <full-run-commit>'
make fresh-install-test ARGS='--distro ubuntu run --revision HEAD --footprint --footprint-reboot --uninstall'
```

- [`ubuntu_install.py`](../../../tools/fresh-install/ubuntu_install.py) runs Subiquity autoinstall over isolated NoCloud networking, checks desktop source against the ISO, and keeps the ISO's installer version: whole disk without encryption/LVM, English/US keyboard, `seedtest` / `Test123`, no optional codecs/drivers/OEM packages, SSH, and GDM autologin. Ubuntu creates the account on first boot (late setup must not assume its home exists). Base sealing requires working sudo and graphical login. OVMF is required.
- Shared flow and post-install checks match other profiles. Control measures GNOME churn against Ubuntu expectations (Mint rules excluded); [`ubuntu_control_evidence.json`](../../../tools/fresh-install/ubuntu_control_evidence.json) retains measured stock control evidence, and new/unknown state remains a finding.
- Installing systemd-coredump replaces Ubuntu's `apport-core-dump-handler`. Installation comparisons explain only that package's own objects, and only while the completed replacement record is proven; both uninstall comparisons require the handler back.
- Non-footprint runs disable GDM autologin and select SeedDesk for the password-login check; footprint runs never change the measured guest so, and check that login only [on a forked disk](#desktop-checks-on-a-forked-disk). Artifacts use `ubuntu-base`, `ubuntu-control`, and `ubuntu-run` prefixes (retaining installer payloads, serial logs, frames, shared summaries). Assess full install/uninstall from current run evidence rather than old base/control results.

## Arch base, control and run

```sh
make fresh-install-test ARGS='--distro arch base'
make fresh-install-test ARGS='--distro arch control --keep'
make fresh-install-test ARGS='--distro arch run --revision HEAD --keep'
make fresh-install-test ARGS='--distro arch run --revision HEAD --footprint --footprint-reboot --uninstall --keep'
```

Global options precede the command (e.g., `ARGS='--distro arch --cache /large-disk/fresh-install base'` in a host terminal). [`guest_profiles.py`](../../../tools/fresh-install/guest_profiles.py) owns the separate pinned **installation medium** and **package snapshot**, cache names, and install steps. The [official ISO archive](https://archive.archlinux.org/iso/2025.09.01/) supplies checksum/package list and pinned archinstall schema. Offline installer mode prevents installer updates/lookups while packages download with signature verification; a live `--dry-run` checks the actual ISO's schema before filesystem ops. [`arch_install.py`](../../../tools/fresh-install/arch_install.py) owns installer payloads.

- **Pins and updates:** The live keyring refreshes from the pinned snapshot; live/installed mirrors stay pinned without rolling fallback, and target transactions use full `pacman -Syu`. To advance packages, inspect a completed Archive day's core/extra metadata against host requirements, update snapshot/description/cache name and date fixtures, and rerun base/control/run. ISO updates separately require checksum, volume label, package-list, and answer-schema verification. The pin is a disposable reproducibility experiment, not workstation update policy.
- **Base:** Unmodified ISO installs KDE Plasma/SDDM on EFI + ext4, whole `/dev/vda`; `seedtest` / `Test123` gets wheel/sudo, harness SSH, autologin, and serial output. Base verifies SSH, sudo, and graphical login before shutdown/sealing (builds no SeedDesk). OVMF variables stay with the disk and copy per overlay. Existing bases reuse unless `base --rebuild`; failed bases keep `.building` disk/variables for inspection before retry.
- **Control:** Performs the same stock upgrade/probe prep as run, idles 30 minutes, and takes two reboot comparisons. Optional `--revision COMMIT` copies that exact source before baseline to match stock indexer inputs without invoking SeedDesk. Incomplete capture or unexpected differences fail. Profile-selected Arch expectations inherit no Mint exceptions; schema/profile/policy mismatches refuse comparisons and hash reuse.
- **Run and uninstall:** Run copies/verifies the exact committed tree and uses the README's native installer and `sudo make run-fast`. It answers at most two exact English `Proceed with installation? [Y/n]` prompts; provider choices, replacements, conflicts, and unknown questions get no answer (prompt/log evidence retained). Tool-owned pacman disables colour; real-installer output is normalized only for matching. Uninstall uses the installed native controller, then purges user state. The harness queries orphan/dependency inventories and independent `-R --print` proposals only (never executing them); individually removable providers need not be removable together. The system uninstaller owns dependency cleanup; residual/newly orphaned packages remain measured, and only exact recorded baseline-orphan removals qualify as stock cleanup.
- **Footprint and artifacts:** Non-footprint runs prepare SDDM password login while preserving unrelated state and rejecting effective vendor autologin; footprint runs leave the measured guest's login alone, still check lock-screen PAM, and check the password login [on a forked disk](#desktop-checks-on-a-forked-disk). Prefixes are `arch-base`, `arch-control`, `arch-run` (payloads, commands, serial logs, frames, footprint verdicts).

## Fedora Workstation base, control and run

```sh
make fresh-install-test ARGS='--distro fedora base'
make fresh-install-test ARGS='--distro fedora control --keep'
make fresh-install-test ARGS='--distro fedora inspect --source-artifacts .artifacts/fresh-install/<kept-control>'
make fresh-install-test ARGS='--distro fedora run --revision HEAD --keep'
make fresh-install-test ARGS='--distro fedora run --revision HEAD --footprint --footprint-reboot --uninstall --keep'
```

- `run`, `upgrade`, and `develop` install SeedDesk via its Fedora host profile; dnf runs every transaction with `--assumeyes` (no prompt answered). `develop` grows Workstation's Btrfs root with `growpart` and `btrfs filesystem resize`. `packages` refuses before admission (no rpm transaction scenario driver declared). See [Fedora status](FEDORA_STATUS.md) for support status and host facts.
- **SELinux:** Fedora enables SELinux enforcing. Run and control collect `access-denials.log` from reachable guests (including after a failed check): `getenforce` and `ausearch -i` over retained audit logs for AVC, USER_AVC, and SELinux errors (best effort; read denial times against tool step times to attribute them). Desktop checks on a forked disk keep their own `desktop-checks/access-denials-desktop-checks.log`. Footprint runs also read SeedDesk's SELinux context on VT9 before the `running` snapshot: `ps` lists processes and writes nothing.
- **ISO and kickstart:** [`guest_profiles.py`](../../../tools/fresh-install/guest_profiles.py) pins Fedora 44's unmodified [Everything netinstall ISO](https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/iso/), with signed `CHECKSUM` verified against the Fedora 44 key on [Fedora's security page](https://fedoraproject.org/security). Post-EOL, downloads fall back to `iso_archive_urls` under `/pub/archive/fedora/linux/`, and kickstart's metalink follows archive mirrors. Netinstall boots its own kernel/installer image; [`fedora_install.py`](../../../tools/fresh-install/fedora_install.py) serves Anaconda kickstart from the host (`inst.ks=http://10.0.2.2:PORT/ks.cfg`), installing `@^workstation-product-environment` from the signed release repo (updates arrive in stock `dnf upgrade`), with stock GNOME/GDM, Btrfs, zram swap on EFI, whole `/dev/vda`, SELinux enforcing, English/US keyboard, `seedtest` / `Test123` in `wheel`, plus SSH key, enabled sshd, GDM autologin, and serial console args. `xconfig --startxonboot` keeps Workstation's graphical default target (which CLI Anaconda would otherwise replace). The ISO boot menu must name the pinned stage-2 label.
- **Console size:** the kickstart's kernel arguments, and the installer's own, include `systemd.tty.rows.console=50 systemd.tty.columns.console=160`, the documented way ([systemd(1)](https://www.freedesktop.org/software/systemd/man/latest/systemd.html)) to give systemd the console's size. Without them systemd 259 asks the terminal for it after switching root. With the harness's serial console, plymouth shows the question on the same terminal and reads from it too, with a blocking read: when systemd takes the reply first, plymouth waits for a key and systemd's next console writes wait for plymouth, so the boot stops at `Starting initrd-switch-root.service`. 15 of 390 boots hung that way, none of 210 with the setting and none of 150 without the serial console. Both reports are open and name no fixed build: [Red Hat 2439826](https://bugzilla.redhat.com/show_bug.cgi?id=2439826), [systemd 35499](https://github.com/systemd/systemd/issues/35499). The guest therefore no longer tests that systemd asks its console for its size at boot. Remove the setting and rename the base once Fedora ships a fix. Arch has no plymouth, and Mint's and Ubuntu's systemd 255 does not ask.
- **Evidence and facts:** rpm/dnf adapters record packages by name (every install-only instance in `version`), dnf5 install reasons, rpm file ownership, and `dnf repoquery --unneeded` baseline orphans, all cache-only. Control waits for rpm and dnf transaction locks before baseline. Expectations start from shared profile declarations; Fedora/GNOME churn is declared only after control measures/explains it, stored in [`fedora_control_evidence.json`](../../../tools/fresh-install/fedora_control_evidence.json). `inspect` also writes `distribution-facts.json` (bounded read-only host facts: os-release, SELinux, library/font paths, PAM, core dumps, OOM/swap, ldconfig, rpm database), querying only the disposable overlay's dnf cache. Prefixes are `fedora-base`, `fedora-control`, `fedora-inspect`, `fedora-run`.

## Manual native package diagnostics

```sh
make fresh-install-test ARGS='--distro arch packages --revision HEAD --keep'
make fresh-install-test ARGS='--distro arch packages --revision HEAD --required-proxy --keep'
```

- Installs dev dependencies and exercises the recipe's native transaction driver (currently pacman), without desktop build or acceptance case. Checks claim ownership/hooks/reasons, holds/ignored packages, conflict/unknown prompt refusal, cancellation, and recovery. Harmless owned fixtures must leave inventories/reasons restored and no `db.lck`; removal preserves shared and admin-owned directories. See [`package_scenarios.py`](../../../tools/fresh-install/package_scenarios.py).
- `--required-proxy` requires a real current-boot Archive request through an owned HTTPS CONNECT proxy; direct downloads cannot bypass its configured command. Cleanup verifies/removes only its own unit, restores configuration, and removes fixtures on failure and success. Only the fixture repository permits unsigned packages. `package-evidence.json` keeps native snapshots/proxy logs; `commands.json` keeps prompts and reply byte counts, never reply contents. Uses run's 150 GiB working / 1 GiB cache admission.

## Manual installed recovery

```sh
make fresh-install-test ARGS='--distro arch inspect --source-artifacts .artifacts/fresh-install/<kept-run>'
make fresh-install-test ARGS='--distro arch run --revision HEAD --installed-recovery --keep'
```

- `inspect` requires this checkout's kept artifacts, matching recipe, and free source lease (live/substituted sources refuse). It boots a new overlay collecting bounded previous journals, stderr, boot/memory/pool observations, and dev evidence where present; missing evidence stays explicit. Current memory and historical peaks are distinct; neither establishes an interrupted run's peak.
- `inspect --authorization-probe` modifies only the disposable inspection overlay: adds a polkit rule logging each `manage-units` subject (`session`, `seat`, `local`, `active`) and deciding nothing, waits up to 5 minutes for a `seat0` session, then asks to stop the account's VT9 console login from its SSH session, from a process dropped from root as setup does, from its user manager, and as a first installation asks (`sudo` in the desktop terminal's user-manager shell, then setup's drop back to the account). `authorization-probe.json` keeps each reply and polkit's debug-level log.
- Update-notice inspections compare native helper behavior inside/outside measured restrictions using separate private databases; partial filter reproduction is labelled as such, never a complete product-path reproduction. See [`inspect_guest.py`](../../../tools/fresh-install/inspect_guest.py) for observed restrictions and bounds.
- `--installed-recovery` requires declared pacman/password-login drivers and cannot combine with footprint or development. It exercises account Restart, lock preservation, invalid/root-work refusals, unknown-host identity, PAM retention, and native discovery using Mutator's exact account-controller route without sudo or PolicyKit. Success requires the same build and new session; refusal preserves the old session. Only disposable guest fixtures change; cleanup restores original bytes, metadata, and symlinks even on failure without recreating policy after uninstall. `recovery-evidence.json` retains evidence and exact gate refusal.

## Manual rolling-mirror update notices

```sh
make fresh-install-test ARGS='--distro arch run --revision HEAD --update-notices --keep'
```

- Separate manual scenario; cannot combine with footprint, prompt, recovery, or development. Missing recipe driver/mirror/tool facts refuse before boot. Installs/builds from the pin, then switches only the disposable guest to the [official rolling mirror](https://archlinux.org/mirrors/geo.mirror.pkgbuild.com/). An owned relay fetches upstream bytes over HTTPS and records requests, status, and hashes without fabricating versions or disabling signatures. Product scans must preserve native host indexes and metadata.
- Compares complete visible notices against native package evidence and exercises cache/Restart, real hourly refresh, conditional reuse, holds, optional-tool loss, offline/backoff, stalled download, independent application warnings, stale private-lock recovery, and clearing after full upgrade. The real hourly check never changes the clock; explicitly expired private schedules are separate evidence. Missing fakeroot models damage (not a supported configuration) and requires exact file restoration with unchanged package versions. Truncated/missing/foreign observations or unavailable real updates/archives fail explicitly.
- Cleanup attempts every restoration despite earlier failures, restores owned configuration/network/tool changes, and removes only its relay. The final upgrade stays in the disposable guest; base/host remain unchanged. Retains raw UI/native/schedule/mirror/cleanup evidence. See [`update_scenarios.py`](../../../tools/fresh-install/update_scenarios.py).
## Existing Mint behaviour

Mint follows the README's first installation from its pinned unmodified Cinnamon ISO. Mint keeps installers only for supported releases on its server and every mirror with no archive, so the pin is declared rolling by design: when download reports the file gone, pin the current Mint release's ISO and published SHA-256 in [`guest_profiles.py`](../../../tools/fresh-install/guest_profiles.py). Steps: stock upgrade/git/make and reboot, exact commit checkout, dependency script and requested group reboot, then `sudo make run-fast`. Shared checks run for every profile, including footprint mode:

1. Account broker on VT9, authenticated readiness, activated generation, completed frames on every display, and a nonblank desktop screenshot.
2. Real Super+L/password/Return through PAM with lock/unlock evidence. Where the display manager keeps full stderr outside journals, collection verifies live broker credentials, executable, and run identity before selecting events; event-only journals cannot replace password evidence.
3. New SeedTerm identity, private bus/runtime, and real Documents export/read/delete from its verified mount namespace, with process birth rechecked.
4. Public ScreenCast picker selection and separate Share press, then at least three delivered positive-size RGBA buffers (a node/response or copied requested identity alone is insufficient). The consumer closes cleanly and owned cleanup is attempted.
5. Outside footprint mode, or on a footprint run's forked disk, disable autologin/select SeedDesk, reboot, enter the password at LightDM/GDM/SDDM, and verify the ready session. Missing declared manager support skips only this step explicitly.

A guest that does not answer SSH in time leaves `no-ssh.png`, the serial log and `no-ssh-tasks.log`: the harness presses SysRq `9`, `w`, `t` and `l` from outside, again while the kernel has not confirmed a key, and the guest's kernel prints on the serial console what every task waits for (at most 20 seconds per key and 4 MiB). With several hundred tasks, as on a running desktop, the kernel answers faster than its console prints and drops the earliest ones, PID 1 first (Ubuntu's desktop kept the last 40 of 500); the log then says `printk messages dropped`. Early in a boot the answer is complete. Stock systems forbid that, so every installed guest boots with `kernel.sysrq=186`, a systemd credential in QEMU's virtual firmware that changes no installed file (the stock bits plus log level and task dumps; not `1`, so that a SeedDesk change to `1` still shows as a difference); a hang before systemd applies its sysctl settings leaves no task states, and the failure says so. `summary.json` lists this and every other such change under `differs_from_stock`.

Readiness waits ten minutes; lock/app/document/media wait three minutes, without fixed success sleeps. Missing evidence fails with logs/state preserved. Screen-sharing cleanup preserves the original error and fails an otherwise successful check. No real user document or captured stream frame is saved.

Controller queries run as the account; current launch requires its account controller. Legacy discovery is not age-gated: it can still find an old executable when the account controller is missing, and that diagnostic gap grants no current launch/maintenance authority. Unknown installed mode fails. Privileged stop/uninstall use the installed spawner's mode and current maintenance controller; if unavailable, the harness records the documented refusal. Stopping an owned login unit permits labelled extra measurements, never a completed stop/uninstall round trip, and no purge follows a refused dry run.

Probe prerequisites are test-consumer dependencies, not product requirements. Install passes `--development` (matching `sudo make run-fast`), and `run` verifies the development tier before adding missing probes as dependencies. Footprint runs capture `after-dependencies` and `after-probe-prerequisites` separately so `after-dependencies` records the full dependency transaction before launch. Cleanup removes only proven new automatic packages with unchanged versions/marks, no holds, an exact native removal simulation, and a second inventory proving no unrelated change; it never uses recursive removal/autoremove or excuses installer residue. Control prepares probes before baseline because no installer runs. See [`probe_packages.py`](../../../tools/fresh-install/probe_packages.py) for exact targets.

Every run reaching checkout retains the revision's `install-report.tar.gz` when available. App/document/sharing evidence retains authenticated identities, raw replies, delivered buffers' dimensions, and consumer cleanup. Source logs are bounded before runtime cleanup. The application must expose exactly one private filesystem bus address. Host-terminal calls use explicit Priority standing; chat calls use the chat's own class/row/queue and never request host Priority.

### Package mirrors that change during a run

An Ubuntu mirror can replace a package after the guest has read its lists; APT then reports `404` for the archive and `Unable to fetch some archives`. The stock upgrade, `git-and-make` and the probe packages retry only when both messages are there: they wait 30 seconds, refresh the lists and try again, four attempts in all. Every other APT failure ends the step at once. Two installations have no such retry: the first-boot script, which refreshes its lists immediately before (changing it would rebuild every Mint base), and the product's own dependency step, which is what the run tests.

### Holding the stock system still

Control and run first stop the stock system's own scheduled jobs, so that a difference between two snapshots is SeedDesk's or the desktop session's, never an update that came by the clock. `StockHolds` in [`guest_profiles.py`](../../../tools/fresh-install/guest_profiles.py) lists each profile's held jobs and the jobs left alone, each with its reason; [`stock_holds.py`](../../../tools/fresh-install/stock_holds.py) applies them in the guest before the reboot that precedes the baseline and proves them after it. Holds survive reboots, so every snapshot holds the same masks and settings. On Mint and Ubuntu the first stock step already masks apt's two background timers until that reboot and waits for a run under way, because `unattended-upgrades` can start at boot and keep dpkg's lock longer than a package step waits. `summary.json` records them under `stock_holds`.

- **How:** timers are masked, and a program with its own schedule gets its documented setting or command: `snap refresh --hold`, `snap stop --disable` for a snap's own timer, Mint Update Manager's `refresh-schedule-enabled`, GNOME Software's `allow-updates`.
- **Evidence:** the preparation proves that each mask and setting is in effect, not that the program obeys it. For snapd that rests on its source (`overlord/snapstate/autorefresh.go` starts no refresh while `refresh.hold` lies ahead) and on the hold it reports; no guest run has shown a due refresh being held back.
- **Limit:** hold only what starts by the clock. Never hold a service SeedDesk may ask (fwupd, PackageKit), a hook its package transactions run (apt's), or anything it installs, configures or depends on; the check would stop testing it. Name such a job under `left_alone`. A timer can also start other units with every boot (`Wants=`), and holding it would change the boot itself: Fedora's `dnf-makecache.timer` stays for that reason.
- **Fail-closed:** preparation stops when a hold is not in effect, a held unit no longer exists, or a timer is active that the profile neither holds nor explains.
- `develop`, `packages` and `upgrade` measure no footprint and hold nothing.

### Running from a Mutator chat

```sh
make fresh-install-test ARGS='base'
make fresh-install-test ARGS='control --keep'
make fresh-install-test ARGS='run --revision HEAD --footprint --footprint-reboot --uninstall'
```

The trusted KVM broker runs the worktree's tool and hands the run to SDScheduler like a host-terminal call; the ordinary agent sandbox has no KVM access. `run`/`control` require an existing profile base. ISO and base images live in SDScheduler's named cache; neither agent nor broker sandbox binds a cache folder, so in a chat `--cache` only chooses which named cache the run uses. Brokered display uses screenshots; `--display` is for a host graphical session.

When independent work finishes, `inspect_gate` with `park: true` hands the wait to Mutator. Completion supplies exit status and `.artifacts/diagnostic-output/` log; detailed evidence stays under `.artifacts/fresh-install/`. Explicit chat artifact paths must be new direct children there. One brokered operation runs per chat; finish it before starting `make check`.

`cancel_gate` targets the exact attempt and reaps its complete namespace before lease-checked disk cleanup. Logs/frames/reports survive; `--keep` preserves disk/firmware. `--working-directory` may separate disks from evidence within the chat's fresh-install tree. Cleanup never guesses ownership of live runs, symlinks, legacy unleased attempts, or old unowned temporary files.

SeedDesk restart interrupts the guest and never automatically repeats hours of work: read retained evidence, then start a new command/attempt (or development resume as above). Verified base/ISO caches survive. Abrupt death may leave a `running` summary (no terminal outcome recorded); reconcile stopped attempts with `python3 -B tools/fresh-install/cleanup.py`, which checks leases before removing unkept overlays.

### Driving it from an admitted supervisor

```sh
python3 -B scripts/sdscheduler_client.py run --kind vm --label fresh-install-control -- \
    python3 -B tools/fresh-install/fresh_install.py \
    --admitted --distro mint --artifacts .artifacts/release-run/control control --keep
```

Already-admitted supervisors run only the second command, preserving the live pool lease and worker-CPU environment; never manufacture admission. `--admitted` skips self-admission; without it ordinary host calls retain manual Priority unless the caller names `SEEDDESK_SDSCHEDULER_PRIORITY` (as Release Gate checks do). Give each invocation its own admission and new artifact directory, or omit `--artifacts` for atomic unique allocation (even an existing empty directory refuses). Base builds are exclusive, live overlays hold shared base leases, ISO/key creation has its own lock, and all callers share typed lock diagnostics.

With working files beside reports, free-space admission budgets base **40 GiB cache + 1 GiB evidence**, control **40 GiB working + 1 GiB cache**, and run **150 GiB working + 1 GiB cache** (a separate working directory reserves another 1 GiB for evidence; requirements sharing a filesystem add). `--free-gib` increases but never lowers control/run floors. Refusal reports measured paths/bytes and writes failure without booting. These are allowances, not measured peaks or qcow2 capacity.

The shared cache (`SDSCHEDULER_CACHE_DIR`) holds ISO/key/base/recipe/firmware under `images/` (mirrored evidence under `artifacts/`), not per-run overlays. Under SDScheduler, each disposable working disk (`working/<run>`) goes into the named cache's per-disk part on the chosen storage disk (`SDSCHEDULER_CACHE_DISK_DIR`: local disk with most free space among fallback disk and configured Worktree storage bases); a qcow2 overlay there backs onto the shared base image even across filesystems. `execution.cleanup_working`, `clean` (`_prune_sds_cache`, including `--keep-run`), `develop --resume`, and `inspect` search every mounted per-disk cache part (`SDSCHEDULER_CACHE_PARTS_DIR`) as well as the shared cache's legacy `working/` directory.

### `summary.json` version 1

Valid commands allocating artifacts atomically write UTF-8 JSON: initial `running`, then terminal state. CLI/admission/path errors do not overwrite reports. Additive fields are compatible; changed meaning needs a new version and consumers ignore unknown fields.

| Field | Contract |
| --- | --- |
| `schema_version`, `mode`, `profile` | Version 1 and selected operation/profile. |
| `verdict`, `exit_status` | `running`, `passed`, `failed`, `incomplete`, `interrupted`; only `passed` with successful process exit is success. Missing/unfinished status is never pass. |
| `revision`, timestamps, `error` | Exact resolved commit where applicable, UTC times, explicit failure or null. |
| `steps` | Ordered name/outcome/elapsed-seconds records. |
| `disk_admission`, `keep` | Admission measurements when available, and retention choice. |
| `stock_holds` | Control and run: the stock jobs held and left alone with their reasons, whether the holds were proven, and the timers still active. |
| `steps[].branch`, `branches`, `branch_parent_disk_usage` | Only with `--desktop-checks-after-footprint`: the branch a step ran on (none before the fork), and per branch its outcome (`not run`, `passed`, `failed`), error, summed step seconds, sound card, disk and disk usage, and for `desktop-checks` its artifact directory and commands. |
| `disk_usage` | Stopped files' apparent/allocated bytes; missing/error explicit. End-of-run use, never peak or virtual capacity. |

Command-specific fields retain launch/commands/footprint/control/image/resource/recipe facts; snapshots have an independent schema. Normal exits: 0 pass, 1 failure, 2 CLI error, 78 host unavailable, 130 handled interrupt (external signals may differ). An available failed install comparison fails the run even if uninstall passes; unavailable comparisons remain unavailable. Partial measurements never become pass.

## Running it

```sh
make fresh-install-test ARGS=base
make fresh-install-test ARGS='control --keep'
make fresh-install-test
python3 tools/fresh-install/fresh_install.py --help
```

Base installs once; the default command tests a fresh copy at committed HEAD (`--revision REF` selects another commit, never working-tree changes). Other options:

- `--answer-prompt`: lets launch offer installing missing requirements, checks its successful stop/reboot instruction, then reboots and launches again. Older revisions without that contract cannot pass. Cannot combine with footprint.
- `--validated`: uses `sudo make run` instead of `sudo make run-fast`; requires nested virtualization and includes guest test builds/VMs. The install step already passes `--development` for every run so `after-dependencies` captures the full dependency transaction before `sudo make run-fast` runs.
- `--display`: opens a host window; `--keep`: retains disk and restart command.
- `--footprint`: adds dependency/probe/running/stopped snapshots. `--footprint-reboot`: adds persistence comparison and requires footprint.
- `--desktop-checks-after-footprint`: requires both footprint flags; see [Desktop checks on a forked disk](#desktop-checks-on-a-forked-disk). The Release Gate's four fresh-install checks pass it.
- `--uninstall`: requires both footprint flags; purges system/user state including settings, reviews packages read-only, and compares before/after reboot to baseline. Select a revision with native uninstall and settings purge support. Live raised limits remain until reboot; only the immediate uninstall comparison allows them.

Run control first and investigate differences: matching updated stock preparation and stock sessions, no SeedDesk install/launch/uninstall, default 30-minute idle (`--idle-seconds` accepts 0–86400), and two further reboots. Optional source copying matches indexer inputs. Each incomplete/unexpected comparison fails; control success establishes only observed stock churn. Estimates (not thresholds): base 20–60 minutes, control roughly an hour, full builds hours. All current modes use the bounded defaults above; detailed build measurements are in [build timings](BUILD_TIMINGS.md#cold-run-fast-compilation).

## What the host needs

Run as the ordinary account, **without sudo**. Needs accessible `/dev/kvm`, Python 3, make, QEMU system/image tools, SSH/keygen, curl, git, and ISO-capable `7z`/`7zz`. UEFI profiles need matched non-Secure-Boot OVMF code/variables; `--display` needs QEMU GTK; validated/development nested guests need nested virtualization.

```sh
# Ubuntu 24.04 / Mint 22:
sudo apt install python3 make qemu-system-x86 qemu-utils ovmf openssh-client 7zip curl git
# Arch:
sudo pacman -Syu --needed python make qemu-desktop edk2-ovmf openssh 7zip curl git
```

Arch's emulator alone does not prove split graphics/input modules are installed; use `qemu-desktop`. Trusted tool/firmware discovery checks known paths, immutable ownership, permissions, and every resolved parent (including the documented unmapped-owner rule inside broker namespaces), names searched locations on refusal, and never queries the host package database; see [`host_tools.py`](../../../tools/fresh-install/host_tools.py). Without `--admitted`, default `--cache` selects SDScheduler's cache named `fresh-install`.

## What it changes on top of a stock installation

Mint's installer uses English/US keyboard, whole disk, `seedtest` / `Test123`, no codecs, and no installer updates. Harness additions: graphical autologin, SSH/key setup, serial console, and an exact local committed checkout instead of a network clone (development/upgrade preserve ancestry where required). All mutations are in disposable guests; ordinary host prerequisites are installed separately.

Every profile's recipe writes the VM harness's sshd drop-in (`SSHD_LOGIN_DROP_IN` in `tests/vm/vm_acceptance/guest_facts.py`) before sshd first starts, so guest SSH (forwarded to a host loopback port) accepts the tool's key and never the published password. Every boot waited on reads `sshd -T` and refuses a guest whose sshd would take a password. Before every SSH connection, the tool checks that its own QEMU is running and every socket listening on the forwarded port belongs to this account; another account holding the port stops the run before anything is sent. Changing a recipe's base bytes renames the profile's `base_name`, forcing cached bases to rebuild once rather than being reused.

## How the unattended base gets network access

Mint's unmodified ISO fetches answers over QEMU's user network; live boot passes `systemd.set_credential=network.dns:10.0.2.3` for resolved, using [QEMU's DNS endpoint](https://www.qemu.org/docs/master/system/devices/net.html#using-the-user-mode-network-stack), not a public resolver or installed-system override. It cannot prove mirror availability; installer logs retain actual resolver/lookups/status. See boot arguments and network diagnostics in [`fresh_install.py`](../../../tools/fresh-install/fresh_install.py).

## Why every installer hook must survive debconf

Casper/debconf strip leading whitespace, collapse whitespace runs, and reinterpret backslash-n. Hooks must arrive byte-identical (no backslash/repeated whitespace); `debconf_delivered` models delivery, `answers` refuses changed hooks, and tests execute delivered hooks. Payloads are embedded base64 (not later downloads) with SHA256/nonempty/permission/account/link checks before setup success.

Install EXIT reporting before I/O: preserve original status across failed sinks, write full files plus bounded kernel-log serial lines, name unavailable copies, and emit failure markers after diagnostics. Never open `ttyS0` from installer hooks. The first-boot service uses `ttyS0` and must precede its getty. A powered-off installer without `SEEDDESK_FRESH_INSTALL_READY installer-setup` fails immediately; seal only after first-boot completion and working SSH.

## Reading a run

Read terminal `summary.json`, `commands.json`, and the failed step log first. Reports under `.artifacts/fresh-install/<time>-<profile/mode>-<unique>/` retain screenshots, serial/journal output, desktop observations, application/media evidence, and install reports. Base retains answers/payloads, separate append-only installer/first-boot serial logs, and QEMU commands; control retains six snapshots/three comparisons. Missing evidence remains explicit.

Complete serial failure markers end waits early and retain raw bytes; unfinished lines never prove completion. Installer screenshots unchanged for ten minutes (including a subsequent blank screen) stop with the last useful image; missing screenshots are no observation, animations can delay detection, and a legitimate unchanged screen can trigger it. A three-hour installer deadline remains fallback. DNS evidence distinguishes missing configuration from failing forwarding/mirrors.

Failed base `.building` disks survive for diagnosis; terminal and `disk-inspection.txt` give exact paths and read-only commands. After QEMU stops, use an **unused** NBD device and root partition identified by `lsblk` (e.g., ext4):

```sh
sudo modprobe nbd max_part=8
sudo qemu-nbd --read-only --connect=/dev/nbd0 <reported-building-disk>
sudo udevadm settle
lsblk -f /dev/nbd0
sudo mkdir -p /mnt/mintcheck
sudo mount -o ro,noload /dev/nbd0pN /mnt/mintcheck
# Inspect var/log/installer and var/log/journal below the mount.
sudo umount /mnt/mintcheck
sudo qemu-nbd --disconnect /dev/nbd0
```

Inspect before retrying: base replaces a failed building disk automatically; a sealed base requires explicit `base --rebuild`.

## Desktop checks on a forked disk

The login at the login screen, Fedora's evidence steps and its recording with sound change the guest: login configuration, package-manager caches, a sound card. `--desktop-checks-after-footprint` runs them without the measured guest ever seeing them.

- **Fork:** the reboot after `after-stop` ends with the guest's own shutdown and QEMU's exit (`-no-reboot`). Only then, with `guest.qcow2` closed, does the run create two overlays on it, each with its own copy of the UEFI variables: `guest-footprint.qcow2` and `guest-desktop-checks.qcow2`. Nothing writes to `guest.qcow2` again. Never fork a running guest's disk, and never take `Machine.stop()` for a shutdown: it ends QEMU without one.
- **Footprint branch:** the measured guest starts on its overlay with unchanged hardware and goes on with `after-reboot` and the uninstall. Its steps are those of a run without the option.
- **Desktop-checks branch:** starts after the measured guest's QEMU has exited, so one guest's memory is in use at a time. It checks the password login at LightDM, SDDM or GDM, then the profile's `login_evidence_steps`, `installed_evidence_steps` and, with `recording_evidence`, the recording; only then does this guest get `RECORDING_AUDIO_DEVICES`. SeedDesk's events stay under the journal identifier `seeddesk` in that login, because root's login preparer starts the session with it.
- **Results:** a failure on either branch fails the run, and the desktop checks still run after a failed footprint or uninstall. A failure before the fork, an unexpected error or a cancellation leaves them `not run`. Their logs, screenshots and QEMU records are in the run's `desktop-checks/` directory.
- **Disks:** all three disks go at the end of every run, and the cleanup of killed runs knows them too. `--keep` keeps all three, since both overlays need `guest.qcow2`; `inspect` then opens the footprint branch, the measured guest's last state.

## Measuring the install footprint

```sh
make fresh-install-test ARGS='base'
make fresh-install-test ARGS='control --keep'
make fresh-install-test ARGS='run --revision HEAD --footprint --footprint-reboot --uninstall --keep'
```

The collector comes from the host tool independently of tested revision. Baseline is **updated stock** (after git/make, source preparation, probe-independent setup, and upgrade reboot, before SeedDesk dependencies). Control adds probes before baseline and normally no checkout (`--revision` pairs source/indexing inputs); no host package is removed. Reports survive without `--keep`; kept overlays may be large and admission must still fit the next run.

[`footprint_collect.py`](../../../tools/fresh-install/footprint_collect.py) defines measured roots/metadata and [`footprint.py`](../../../tools/fresh-install/footprint.py) owns the only noise filters, profile-selected expectations, and exact evidence predicates—read these declarations when authoring or diagnosing a comparison rather than copying inventories here. Capture includes system/home/boot files, ownership/modes/content or symlink hashes, package states/reasons/holds/ownership, system/user unit files and runtime state, NSS identities/memberships, readable sysctls, and declared SeedDesk runtime/cgroup names. Inventory walks do not follow symlinks or read FIFOs; cgroup inventories omit volatile counters.

Filters omit declared volatile **contents**, retaining names and per-filter counts including zero. Unreadable/unstable paths make captures incomplete, never silently filtered. Package records, configurable limits, SeedDesk state, PAM, units, masks, and drop-ins stay visible. Hash reuse requires matching device/inode/size/mtime/ctime; unstable reads retry three times then fail completeness. Access time and collection bookkeeping are excluded. Scans are sequential, not atomic: remaining changes need investigation rather than automatic attribution to SeedDesk.

Explicit coverage limits include ACLs, xattrs, file timestamps, undeclared home directories, unrelated runtime/cgroup trees, and filtered content. Arch's exact Baloo `index` path is metadata-only because continuously changing LMDB content prevented stable running scans; `index-lock` and every other path retain normal hashes. Unsupported snapshot schemas/policies or missing required boot/baseline evidence require a new capture. Current snapshots use schema 6.

Snapshots distinguish dependencies, probe additions, running, stop, reboot, system uninstall, user purge, and final reboot (`footprint/index.json` lists them; raw JSON/text diffs retain changes and classified verdicts give reasons). Any incomplete capture fails. Uninstall passes only if every command/capture succeeds and **both** final baseline comparisons have no unexpected residue. Command failure stops further destructive work: status 75 is refusal; status 1 may indicate partial uninstall and triggers an immediate snapshot before stopping (no user purge/review/reboot). Transport failures/refusals do not imply partial removal.

Current account-only removal commands inside the guest:

```sh
sudo /var/lib/seeddesk/maintenance/seeddeskctl uninstall --purge --yes
cd ~/SeedDesk && python3 scripts/user_footprint.py purge --yes --include-settings
# APT review only:
sudo env DEBIAN_FRONTEND=noninteractive apt-get -s -o DPkg::Lock::Timeout=600 autoremove --purge
```

Neither harness nor system uninstaller executes a general autoremove transaction: the product removes only dependencies its installer recorded as newly installed, and the harness never helps hide residue. Baseline orphan removal must match exact recorded package/mark/path evidence. Native Arch review is in [`orphan_cleanup.py`](../../../tools/fresh-install/orphan_cleanup.py); use actual snapshot names from index.

### What a run measures of its own stock system

Before SeedDesk's dependencies, control and footprint runs measure the prepared guest in three stock desktop sessions, each in its own boot: the one after the stock update (`stock-session-1`), a second (`stock-session-2`) and a third, whose snapshot is the baseline (`before-dependencies`). The two further sessions finish starting, run 90 seconds and are then measured; the last also waits, for up to two minutes each, for the files in the profile's `stock_first_writes`. Those are known to come late: the third measured session is Plasma's fifth start on this disk, the one that writes its feedback reminder. A first write that stays away does not fail the run; `summary.json` names it under `stock_measurement`. A stock snapshot or baseline that names SeedDesk outside the copied checkout and the tool's own setup stops the run.

An item no rule explains passes only if its state **equals** the state one of the stock snapshots showed (`explain_by_measurement`): the same type, owner, mode and content, the same unit state, the same value, or the same absence. A similar change is not enough. Every comparison lists such items and their snapshot under `measured` and counts them in its log line. Packages and marks, unit files, accounts, groups, ownership, `/etc`, `/usr`, `/opt`, `/boot`, package databases, an account's units and autostart entries, and anything with SeedDesk's name or owner are never explained this way. An unexplained item whose state varied in stock carries `stock_states`; `kernel.tainted` carries the kernel's own warnings. One such warning is accepted: a single `drm_atomic_helper_wait_for_vblanks` timeout of the virtual display driver, and only in a boot in which SeedDesk's desktop never ran, since stock boots show it too. In a boot that ran SeedDesk it stays a finding.

What the check can therefore no longer catch is a leftover that cannot be told from this guest's stock system:

- a stock user or system service SeedDesk leaves running or stopped, if a stock session showed it so;
- a file below the home directory, `/root` or `/var` that SeedDesk puts back to exactly what an earlier stock session held;
- a kernel value SeedDesk leaves at one that an earlier stock session showed.

A random oddity in a later boot, or a first write that comes later still, stays a finding.

Expected stock churn requires the profile's narrow evidence predicates, never a blanket `.config`, `.cache`, service, or package exception; unexplained changes remain findings. Controller-owned live limits/tombstones and APT coredump settings permitted immediately after uninstall must disappear/restore baseline after reboot. Retained checkout/toolchain are declared; arbitrary registry caches or app documents are not.

Two Mint residue decisions remain explicit:

- SeedDesk's maintainer accepted dependencies retained only by APT recommendations/suggestions (such as `ffmpeg`, `bzip2-doc`, `python3-setuptools`), their proven owned paths, narrowly proven generated bytecode, and related info index. Only new non-SeedDesk packages identified by native alternate autoremove simulation qualify; uninstall still never runs general autoremove.
- SeedDesk's maintainer accepted an empty stock touchegg lock and its otherwise empty directory, conditioned on baseline autostart evidence; whether SeedDesk should start touchegg is a separate unresolved question.

Settings purge has no blanket exception for app documents, recovery files, recordings, clones, or unknown work: empty shared parents may disappear; unknown work is preserved and remains unexpected in this experiment. Unexpected residuals are evidence to investigate, never automatic permission to widen expectations.

The dependency step supplies `--replace-crash-handler` as explicit consent **inside this disposable guest** (prompt runs use `REPLACE_CRASH_HANDLER=1`), permitting only Ubuntu's stock apport handler replacement by systemd-coredump. Captures require that exact replacement, no other baseline removal, and a protected completed restoration record. Uninstall/reboot must restore the original package, marks, and active handler, purge the replacement, and remove the record. Raw snapshots and `*-crash-handler.json` retain the verdict; ordinary strict comparisons still apply and restored Ubuntu gets no leftover-handler exception.
