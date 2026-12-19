# Fedora support status

Fedora 44 Workstation is **close, but not yet fully done**: installation, uninstallation, and complete `make check` pass in SELinux-enforcing Fedora 44 Workstation test machines, while installation and daily use on physical hardware remain unvalidated. Linux Mint 22.3 is the one supported host ([host distributions](HOST_DISTRIBUTIONS.md)).
SeedDesk has a validated Fedora 44 host profile, and the manual fresh-install tool passes both `run` and `develop` in a Fedora Workstation 44 guest under SELinux enforcing:

- **Install, desktop and uninstall (`run`):** launch, VT9, lock/unlock, terminal, documents, screen sharing, and an OpenH264 recording with sound pass; GDM password login after reboot starts SeedDesk; account processes run in `unconfined_t`; footprint install, reboot, uninstall, and purge leave no unexplained difference within the footprint collector's measured scope and documented accepted exceptions (ACLs, xattrs, timestamps, SELinux `commit_num`, static `seeddesk-x11-guard` user/group, and RPM directories).
- **Native development (`develop`):** complete native authoritative gate (`make check`, all SeedDesk jobs including nested `vm-*` jobs and stock CUPS printing) passes with PipeWire's audio provider unchanged, followed by `one-time account setup` (`sudo make run-fast`), `account make run-fast`, `account make run`, VT9 readiness after each launch, `account-v1` mode verification, and post-launch resource controls.

Guest recipe, kickstart, and rpm/dnf adapters are in [the fresh-install tool](FRESH_INSTALL.md#fedora-workstation-base-control-and-run).

## Validate the stock guest

Repeat after changes to the Fedora recipe, its rpm/dnf adapters, or its footprint expectations. These are manual diagnostics outside acceptance Test Jobs; from a chat, the trusted KVM broker runs them.

Use `base`, `control`, and `inspect` in [the fresh-install tool](FRESH_INSTALL.md#fedora-workstation-base-control-and-run). Disk floors: `base` needs 40 GiB free in cache and 1 GiB in artifacts; `control` needs 40 GiB on its working filesystem (artifacts by default) and 1 GiB in cache. Reclaim a kept control's disk with the lease-checked cleaner once its evidence is read.

### Host facts

Read after the stock `dnf upgrade`:

- **os-release:** `ID=fedora`, `VERSION_ID=44`, `VARIANT_ID=workstation`, no `ID_LIKE`.
- **SELinux:** enforcing, `targeted` policy (MLS enabled), also in `/etc/selinux/config`.
- **rustup:** Fedora's `rustup` package (`1.29.0-8.fc44`) installs only `/usr/bin/rustup-init` (no `/usr/bin/rustup`); SeedDesk's selector runs it as `rustup` ([Fedora mappings](HOST_DISTRIBUTIONS.md#fedora-mappings)).
- **Core dumps:** `systemd-coredump` owns `kernel.core_pattern` (`|/usr/lib/systemd/systemd-coredump %P %u %g %s %t %c %h %d %F`), set by `/usr/lib/sysctl.d/50-coredump.conf` from systemd-udev; ABRT is installed and reads cores from the journal (`abrt-journal-core`; no `abrt-ccpp` handler).

## Install SeedDesk in the Workstation guest

```sh
make fresh-install-test ARGS='--distro fedora base'
make fresh-install-test ARGS='--distro fedora run --revision HEAD --keep'
make fresh-install-test ARGS='--distro fedora inspect --source-artifacts .artifacts/fresh-install/<kept-run> --authorization-probe'
```

Collects `access-denials.log` from overlay boots. Non-footprint desktop checks include an OpenH264 recording with sound; `--authorization-probe` asks for the console login's stop from each place an installation can ask from.

### Installation facts

- **Rust:** `/usr/bin/rustup-init` run as `rustup` installed the pinned release and reports self-update is disabled for this build.
- **OpenH264:** stock Workstation already has `openh264`, `mozilla-openh264`, and `gstreamer1-plugin-openh264` with no `noopenh264` placeholder, so the dependency transaction replaces nothing.
- **dnf5:** `check-upgrade` exits 100 with an `Upgrades` heading (three columns per row) and a separate `Obsoleting packages` section, as the backend parses it. The claim package installs through dnf from `@commandline` with its scriptlets.
- **Package layouts:** `libgphoto2` installs `40-libgphoto2.rules` and `20-gphoto2.hwdb`; `7zip` installs `/usr/bin/7z` and `/usr/libexec/7zip/7z.so`.
- **sudo & polkit 127:** `/etc/pam.d/sudo` includes `system-auth` (`pam_systemd`); from the desktop terminal's user-manager shell, `sudo` opens a seatless root session (`background-light`), and setup's drop to the account stays in it. Polkit 127 refuses `systemctl stop seeddesk-login@seedtest.service` from SSH, from a process dropped from root there, and from desktop-terminal `sudo` with setup's drop; it grants only from the account's user manager (active `seat0` GDM session; SeedDesk's rule grants only a local, active subject).
- **dnf5 as the account:** unprivileged `dnf5` writes `~/.local/state/dnf5.log` (follows `XDG_STATE_HOME`) and caches metadata in `~/.cache/libdnf5` (seeded from system cache). SeedDesk keeps out of both ([Package update notices](HOST_DISTRIBUTIONS.md#package-update-notices)); uninstall, the setup checker, and root setup's account-side queries give dnf a private temporary log and cache.
- **rpm erase & dependency cycles:** rpm removes package-listed directories, not parents it created for a package path or scriptlet links; `dbus-daemon` leaves `/var/lib/dbus/machine-id` linking to `/etc/machine-id` (footprint accepts only those leftovers of dependencies installed and removed by the run). `freetype-devel` and `harfbuzz-devel` require each other; uninstall asks dnf's simulation which further recorded dependencies removal takes and removes such a group together, while anything else the simulation would take still refuses, naming it.
- **GNOME session churn:** stock session rotates GVfs root/home metadata journal, writes stock `/org/gnome/` keys to `~/.config/dconf/user`, regenerates GNOME Software AppStream and libcanberra event-sound caches, and fontconfig's rpm trigger rebuilds the system font cache. Footprint accepts each only with evidence: a baseline journal of the same kind, a dconf dump whose changed keys are all stock GNOME keys naming no SeedDesk, and root-owned caches.
- **Btrfs device numbers:** `/` and `/home` are Btrfs subvolumes of one partition; `stat` reports mount-assigned anonymous device numbers that change across boots, so no persistent record may compare them. Account activation receipt compares only inodes and artifact nonce ([locations](LOCATIONS.md#verified-account-activation)).
- **System accounts:** `systemd-sysusers` creates the locked `seeddesk-x11-guard` user and group, kept on uninstall so the number is never reused; footprint accepts exactly that identity and account databases differing only by its rows.
- **Boot rounding:** `net.ipv4.udp_mem` and `tcp_mem` derive from free pages at boot (UDP middle threshold `pages / 8`, TCP `pages / 16`), so a reboot can move UDP's by one page alone.
- **SELinux policy store:** loading `seeddesk-login` adds `/var/lib/selinux/targeted/active/modules/400/seeddesk-login` and rebuilds `policy.kern`, `policy.linked`, `modules_checksum`, `commit_num`, and loaded `policy.35`; removing it restores every rebuilt file's bytes except `commit_num` (counter only). Footprint accepts exactly those files, root-owned and otherwise unchanged in type and mode.
- **Evolution's calendar:** first start writes `~/.local/share/evolution/calendar/system/calendar.ics`; footprint accepts it only at mode `0644`, owned by the account, inside a folder already in baseline, and at most 512 bytes.
- **GDM 50:** logind reports empty `Desktop` for every GDM login (greeter's and account's): GDM opens the PAM session on Open with only `XDG_SESSION_TYPE` set and sends `XDG_SESSION_DESKTOP` later when starting the session program, after `pam_systemd` has read it (Ubuntu's GDM behaves the same). Spawner admits empty `Desktop` from GDM's own services alone ([rootless launch](ROOTLESS_LAUNCH.md#explicit-account-console-launch-and-fixed-login-exit)).

### Stock SELinux denial

Logged in every run's `access-denials.log` on every boot before and after installation:
- `systemd-resolved`: `{ write }` on `/run/systemd/resolve.hook/io.systemd.Machine`, `scontext=system_u:system_r:systemd_resolved_t:s0`, `tcontext=system_u:object_r:systemd_machined_var_run_t:s0`, `tclass=sock_file`.

### SELinux domain transitions and spawner service domain

- **Account context:** Where SELinux is enabled, spawner computes the account's default context as `pam_selinux` does for `login`: `SELINUXTYPE` from `/etc/selinux/config`, SELinux user from `seusers` (account, then groups, then `__default__`), and the first entry of that user's contexts file accepted by the kernel for the login's domain (`local_login_t` for console, `xdm_t` for GDM). Supervisor's child writes it to `/proc/thread-self/attr/exec` and runs supervisor via `/usr/bin/env` (`bin_t`, which `unconfined_t` may enter; installed `data_home_t` may not). Without SELinux nothing changes; when the kernel still refuses, spawner logs it and starts supervisor in its own domain as before.
- **Maintainer's minimal rule:** `/usr/share/seeddesk/selinux/seeddesk-login.cil` (module `seeddesk-login`) allows `unconfined_service_t -> unconfined_t` and nothing else; package configure loads it with `semodule -i` only where `selinuxenabled` succeeds, removal unloads it, and both footprints declare it.
- **Service domain:** `init.te` (`unconfined_server_domtrans(init_t)` -> `corecmd_bin_domtrans(init_t, unconfined_service_t)`) transitions systemd `bin_t` services into `unconfined_service_t`, whereas `/usr/lib/seeddesk/spawner/seeddesk-spawner` (`lib_t` per `corecommands.fc`: `/usr/lib(.*/)?bin(/.*)?` and `/usr/libexec(/.*)?` are `bin_t`, rest of `/usr/lib` is `lib_t`) would stay in `init_t`. Every package unit on every distribution therefore runs `/usr/bin/env /usr/lib/seeddesk/spawner/seeddesk-spawner …`, keeping `Type=notify` main PID, `NoNewPrivileges=no`, and the compiled-in path a running opener re-executes on upgrade, needing no policy module, file-context customisation, or new package.

## Develop SeedDesk inside the Workstation guest

```sh
make fresh-install-test ARGS='--distro fedora develop --revision HEAD --keep'
make fresh-install-test ARGS='--distro fedora develop --revision HEAD --keep --resume .artifacts/fresh-install/<kept-develop> --reuse-stopped-overlay'
```

Installs development dependencies, grows root, and runs authoritative `make check` natively at 4 vCPUs and 8 GiB, stopping on first failure.

### Development facts

- **Root & `/home`:** root is Btrfs subvolume `/dev/vda3[/root]`, grown with `growpart` + `btrfs filesystem resize max /`. `/home` is a separate Btrfs subvolume, so hardlinks from `/home` into `/etc` or `/usr` fail cross-device; VM fixtures publish copies (`tests/vm/vm_acceptance/guest_publication.py`).
- **Name service & `mount(8)`:** `/etc/nsswitch.conf` links to `/etc/authselect/nsswitch.conf` (Bubblewrap binds identity files onto link targets). `util-linux` 2.41 `mount(8)` mounts via `fsmount()` and makes it read-only afterwards, so kernel refuses a sysfs mount below read-only `/sys` as `"Mount too revealing"`; `mount(2)` with `MS_RDONLY` (SeedDesk's test seal) succeeds (Bubblewrap 0.12.0, kernel 7.2).
- **`/tmp`:** tmpfs of half memory (3.8 GiB free on 8 GiB guest), below the 4 GiB broker bookkeeping floor and 9 GiB check job forecast; Mutator broker test fixtures and the publication fixture's own pool supply their own capacity.
- **Acceptance guest ([the Fedora recipe](VM_GUEST_RECIPES.md#exact-host-builds)):** fills from current updates repository, keeps the Cloud image identity, swaps full `libcurl` for `libcurl-minimal` in one `--allowerasing` transaction, and installs `dejavu-fonts-all` (Sans, Sans Mono, Serif). Dnf upgrades systemd under cloud-init (scriptlets report losing the systemd connection; transaction still completes). Private/plugin libraries outside the loader cache (PipeWire modules, systemd's core, samba's, GCC's `isl`, LLVM's plugin) are accepted via their installed provider or file.
- **Git 2.53:** after `git commit`, deletes `CHERRY_PICK_HEAD`, `REVERT_HEAD`, and `AUTO_MERGE` via `.git/packed-refs.lock` (read-only in chat sandbox), reporting the refused lock while still exiting 0 even when no ref is left (Ubuntu Git 2.43 unlinks directly). `scripts/mutator_git.py` withholds that report when nothing is left and otherwise finishes cleanup itself; `tests/vm/test_mutator_git.py` replays 2.53 behaviour on any host Git. Native 2.53 can also detach `git maintenance run --auto` when not disabled globally, racing `checkpoint_unittest.py`'s `LeftRunning` check; `scripts/checkpoint_unittest.py` and `scripts/scripted_turn_support.py` set `gc.auto=0` and `maintenance.auto=false`.
- **Sound, camera, archive & rendering:** PipeWire 1.6 / WirePlumber 0.5 `pipewire-pulse` restricts non-local TCP clients from mutating sink state (`seeddesk-shell-status` sound tests use a private Unix socket with `READY=1` notification); camera server guard admits PipeWire `1.6.11+`. `7zip` omits the unfree `Rar` handler, so only the stored RAR4 multi-volume extraction test skips via central `archive-rar4-stored-multi-volume` capability. Cold `seeddesk-renderer` warmup on virtual displays (Mesa llvmpipe / LLVM under active screencast contention) uses a 10 s `DAEMON_WARMUP_WATCHDOG` per answer off the broker's loop (a hung candidate delays reload commit up to 10 s per answer).
- **Printing, core dumps & ABRT:** `vm-desktop-printing` passes natively against stock CUPS (delivery probe reads `cups.service` journal, where `ErrorLog syslog` puts scheduler logs). `systemd-coredump` owns `kernel.core_pattern` and `abrt-journal-core` reads from journal without competing; host requirements check `kernel.core_pattern` directly and leave ABRT untouched.
- **Fresh-host `make check` & artifacts:** before the first `sudo make run-fast` (`broker-launch-mode-v1` absent, no legacy installation), canonical `make check` defers `Super+W` generation staging while retaining the gate-accepted build for `sudo make run-fast`. `scripts/artifact-handoff.py` enforces the same 16 GiB streamed artifact sanity bound as generation and app-catalog layers.
- **QEMU & udisks2:** guest QEMU refuses `usb-storage` serials `> 20` characters (also names SCSI disk's default `device_id`), so removable-media fixture uses `sd-` + 17 hex digits. `udisks2` (built without FHS media) mounts under `/run/media/seedtest` (not Ubuntu's `/media/seedtest`), named by `removable_mount_root`.
- **Managed X, PipeWire tools & guest packages:** Managed X prefers static libs, but Fedora `libXau`/`libXdmcp` ship none, so the server loads both at runtime; `libxcb` does not pull `libXdmcp` (unlike Ubuntu/Arch), so acceptance guest installs both explicitly. `pw-dump` (used by ScreenCast portal to read approved graph; `screen-sharing-graph` need) is in `pipewire-utils` (vs Ubuntu `pipewire-bin`, Arch `pipewire`). Acceptance guest also names `gobject-introspection` (`xlib`/`cairo` typelibs for GTK 3 Gdk; PyGObject omits it), `kernel-modules` (Intel HDA `/dev/snd`), `kernel-modules-extra` (USB/IP `vhci-hcd`), `cups-ipptool` (`ipptool`/`ippfind`), and `shadow-utils` (`passwd`); every `/usr/bin` path named by the VM harness was checked against the offline plan.

## Make Fedora a supported host

1. Validate installation, launch, daily desktop use, hardware devices (GPU, audio, cameras, power, Bluetooth, printing), and native development on **physical Fedora 44 Workstation hardware** before calling Fedora a supported host.
2. Remove `lightdm-wayland-session-tty` absence from the Fedora recipe once LightDM passes a terminal that exists; until then `display-manager-account` is skipped and people log in via GDM or console. Facts for an upstream report (**only the person may file**): LightDM `1.33.1-2.fc44` (`src/wayland-session.c`) sets PAM terminal to `g_strdup_printf("/dev/tty/%d", vt)`; Linux-PAM's `pam_selinux` ignores only `ENOENT` from `getfilecon`, so `ENOTDIR` returns `PAM_SESSION_ERR` under enforcing SELinux (`/dev/tty%d` restores it). On stock Fedora 44, `pamtester -I tty=/dev/tty7 lightdm-autologin seedtest open_session` succeeds and `tty=/dev/tty/7` fails (`"Cannot make/remove an entry for the specified session"`); real LightDM Wayland autologin fails identically. Ubuntu/Arch do not enforce SELinux, and Arch ships LightDM 1.32, so neither is affected.
3. Add an rpm transaction scenario driver for `packages` (which currently refuses on Fedora before admission).
4. Monitor one non-recurring prior observation:
   - `frontend::tests::build_and_vm::outer_agent_sandbox_reads_sibling_worktrees_but_writes_only_its_own`: passed in native Fedora 44 gate; if its sandboxed sibling-worktree `grep` ever fails again, inspect the probe stderr in its retry report before changing the sandbox.
