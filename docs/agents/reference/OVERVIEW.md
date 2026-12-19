# SeedDesk

SeedDesk is a Smithay desktop compositor. Its replaceable desktop generation updates shell appearance and policy without restarting applications; the broker keeps the display, input, clients and application processes alive. Outbound connections, switches and defaults: [network activity](NETWORK_ACTIVITY.md).

## Desktop controls

Extends [USING_SEEDDESK.md](../../USING_SEEDDESK.md#keyboard-shortcuts). **Settings → Keyboard → Desktop shortcuts** rebinds all except the Super tap, `Super+Escape`, `Alt+Tab`, `Super+W`, virtual terminal, keyboard-capture, input-method, accessibility and hardware keys, and binds any other [catalogue action](DESKTOP_ACTIONS.md); see [shortcut settings](DESKTOP_SHORTCUTS.md).

| Control | Action |
| --- | --- |
| `Super+Escape` | Ask to shut down by default. **Super+Escape shutdown key** in **Settings → Keyboard → Desktop shortcuts** also offers **Immediate** (powers off without saving or waiting) and **Off**. Repeating the chord never confirms a question. |
| `Super+F1` … `F10` | Switch current display (focused window's, else last switched, else pointer's) to desktop 1 … 10, or every display while they switch together. Keys beyond the kept desktop count do nothing. |
| `Super+Shift+F1` … `F10` | Move focused window and its attached dialogs to that desktop without following them. |
| `Super+S` / `Super+Shift+S` | Bring scratchpad windows out in turn on the current display and put the focused one away / send focused window to the scratchpad or take it out (`scratchpad.rs`). |
| `Super+G` / `Super+Tab` / `Super+Shift+Tab` | Make focused window a tab of the previously used window on its desktop, or take it out / bring next or previous tab forward (`tab_groups.rs`). |
| `Super+Alt` + arrow | Focus nearest window that way across all displays (preferring level windows) and raise it with its dialogs. |
| `Super+Ctrl` + arrow | Swap focused window with that neighbour (snapped takes the other's slot; free keeps its own free size, centred where the other stood). |
| `Super+R` | Resize mode for focused free/snapped window: arrows move an edge by 1/12 work area (Shift: 1/96); Tab turns a free window to its left and top edges; Return or any other key keeps size; Escape restores it. A snapped window's inner edge is its desktop's divider for that work area, shared by every window snapped against it (returns to middle when nothing is snapped against it). |
| `Super+Shift+T` | Cycle active desktop's arrangement (persisted per desktop): Free, Split, Scroll; bar menu offers the same for the desktop button opened on, else active desktop. **Scroll**: per-display strip of 1-window columns (1/3, 1/2, 2/3, all of work area; new ones 1/2) inserted beside the focused column; view moves by whole columns to keep the focused one in sight, out-of-sight columns are hidden (never drawn onto a neighbouring display) with a thin edge mark; `Super+Alt`/`Super+Ctrl` Left/Right walk and trade columns (including hidden ones); `Super+R` Left/Right steps column width (Shift: finer). **Split**: per-display split tree; an eligible window (own, mapped, not minimized, this desktop only, not kept above, resizable, not floated) splits the largest tile (focused among equals) across when width ≥ height, or floats if no tile has room at its minimum. Closed window's sibling takes its space; removed display's windows join first remaining display. Dialogs, fixed-size, keep-above and all-desktop windows float above. Leaving a tile or switching to Free restores the pre-tile free rectangle. `Super` + arrow does nothing on tiled windows; `Super+Ctrl` + arrow and dropping a dragged tiled window on another trade tiles; `Super+R` and dragging an inner border move nearest split. |
| `Super+T` | On a Split or Scroll desktop, float focused tiled window at its pre-tile rectangle, or tile a floated one again; window menu offers the same. |
| `Ctrl+Alt+Tab` / `Ctrl+Alt+Shift+Tab` | Walk windows keeping outgoing app appearing focused and drawing until return, hide or lock (windows sharing one client connection use ordinary focus). |
| `Alt+F4` | Ask selected window to close (allows its own unsaved-work question). |
| Volume up / down / mute | Change default output volume, including while locked. |
| `Super+W` | Activate canonical's staged desktop generation. |

- **Apps & bar**: File Explorer and Task Manager require their apps in the build catalog (shortcuts stay reserved when absent). Start searches installed and repository apps (including Flatpak and Snap exports) and [dynamic launchers](DYNAMIC_LAUNCHER.md); launched programs find commands in `~/.local/bin`, system directories and `/snap/bin`. Bar groups windows, keeps minimized windows available, and its secondary-button menu offers full-size window buttons. System buttons open the owning Settings page ([system status](SYSTEM_STATUS.md)).
- **Input & env**: Launched programs receive the login session's `SSH_AUTH_SOCK` when its user manager advertises one under `/run/user/<uid>` (as GNOME's and systemd's agents do), read when the desktop generation starts including after reload (`/tmp` agents stay unreachable). **Settings → Keyboard** sets held-key repeat (including off) for every program and shell fields.
- **Windows & sessions**: Each display switches desktops separately by default; hidden desktops keep apps and audio running; attached dialogs travel with their parent. Shell launches receive focus; an unrelated new window normally gets an attention mark instead of interrupting typing; a first window on an empty desktop receives focus. Window rules decide where new windows open ([window rules](WINDOW_RULES.md)). Saved windows, tab groups and desktops start again where they stood each session ([windows that start automatically](STARTUP_ARRANGEMENTS.md)). File and link openings carry fresh, single-use activation intent via the normal launch route.
- **Shutdown & input**: **Log out**, **Restart** and **Shut down** ask first, let apps save, honor session inhibitors and finalize recordings into your Videos folder. If work remains, **Wait**, **Cancel** and explicit **anyway** remain available (a timeout never chooses data loss; Cancel cannot reopen an already-closed app). **Immediate** bypasses all of this. Restoring apps after logout/reboot is an [explicit non-goal](DESIGN_PHILOSOPHY.md#session-restoration-scope). Middle button provides hold-and-drag scrolling ([primary-selection pasting is unsupported](DESIGN_PHILOSOPHY.md#middle-button-and-primary-selection)).
- **Notifications**: Support actions, replacement, urgency, expiry and images; bell opens history and Do Not Disturb. Locked sessions reveal no app notification content, and unlocking never replays popups ([notifications](NOTIFICATIONS.md) for limits and supported interfaces).
- **PolicyKit** ([PolicyKit shell](../../../crates/seeddesk-desktop/src/desktop/polkit_shell.rs)): Prompt names the action, account and broker-identified app; credentials go only to the installed PolicyKit helper and PAM (never logs, persisted desktop state or reload state). Lock, reload, cancel or requester loss ends it; excluded from capture and lock-curtain input. Unavailable system authentication refuses the action. Encrypted-disk passphrases stay separate from account auth ([removable media](REMOVABLE_MEDIA.md) for automount, removal, device support and limitations).
- **Defaults & identity**: File Explorer's **Open with…** updates `mimeapps.list`. SeedTerm is always the terminal shortcut's target; terminal preferences for installed programs come from `xdg-terminals.list` ([default applications](DEFAULT_APPLICATIONS.md)). Identifies as exactly `SeedDesk` to desktop-entry visibility rules (legacy GNOME marker exported only for `xdg-utils` GIO compatibility, without claiming GNOME identity).
- **Locking & displays**: Lock screen uses the account's `seeddesk-unlock` PAM policy (including additional factors); apps receive no input above the curtain. New profiles lock after 10 minutes of physical-input inactivity (Settings can change this); apps and desktop recording inhibit automatic locking only, never manual Lock or authentication ([unlocking](UNLOCKING.md), [power management](POWER_MANAGEMENT.md) for setup, sleep, lid and hardware limits). Display **Apply** starts a 15-second **Keep these settings?** confirmation with **Revert** selected (cancelled by Escape, timeout, lock, session exit, connection changes or reload). Recovery preserves apps; a failed save warns confirmed settings may not survive restart.
- **Capture** ([capture implementation](../../../crates/seeddesk-desktop/src/desktop/capture.rs)): `Print` opens the capture toolbar (`1`–`4` Region/Window/Screen/All, `5` PNG, `6` H.264 MP4, `7`–`9` smaller/balanced/high quality — remembered; `M` mic and `S` system playback consent reset every time; muting is silence, not revoked consent). `Enter` captures the selected target. PNGs copy to clipboard and save as `SeedDesk-<date-time>.png` in `Pictures/Screenshots` from the frame held at `Print` without overwriting (`Print` waits until save ends); saver reports file path and 32-pixel thumbnail for an 8s **Screenshot saved** notice (showing thumbnail, **Edit** in Paint, **Show in folder**, no extra shutter sound, nothing left in notification history; a saver that never names its file saves silently). Recordings save automatically to Videos without overwriting, recover interrupted drafts when capture next opens, name active sources in the bar, and stop on Lock before raising the curtain. Window recordings follow resizing; closing the window ends recording.
- **Portals**: ScreenCast and Screenshot requests require a fresh explicit **Share** or **Take screenshot** press (selecting a target alone grants nothing). Only whole-display ScreenCast may be remembered ([remembered screen sharing](REMOTE_ASSISTANCE.md#remembered-screen-sharing)). Picker names the trusted app and is excluded from capture. Window sharing follows only that window (including on an inactive desktop); Screen sharing follows the chosen monitor's visible desktop. Bars identify recipients and offer **Stop**. Lock, leaving VT or ending source/request/app revokes capture (unlocking never resumes it). RemoteDesktop also supports keyboard/pointer control with fresh local consent ([remote assistance](REMOTE_ASSISTANCE.md)). Screenshot color selection returns one sRGB tuple, not an image ([portal sharing](../../../crates/seeddesk-desktop/src/desktop/portal_share_semantics.rs)).
- **FileChooser v4** ([file chooser](../../../crates/seeddesk-desktop/src/desktop/file_chooser.rs)): Uses File Explorer for open/save (filters, multiple selection, overwrite confirmation); builds without File Explorer refuse requests. Native callers receive file URIs; Flatpak callers receive approved access through Documents. Open defaults to read-only with an explicit editing choice; save grants write access to destination. Cancellation, requester loss, session end or Lock grants nothing; requests beyond input limits are refused rather than partially granted. Parent handles affect placement only within the same authenticated launch (visual parenting grants no input-control authority). Dialogs opened by the person's own click, touch, pen contact or shortcut in the asking program as the last press take input at once; unprompted or keyboard-refocused dialogs wait 0.5s shaded ([consent settle](../../../crates/seeddesk-desktop/src/desktop/consent_settle.rs)). Sandboxed folder questions for the proposed, home or ancestor folder ask once more in-window (Enter defaults to **Choose another folder**, sharing button away from verb); any other folder is taken at once.

## Build and run

### First installation

- Linux Mint 22.3 "Zena" (Ubuntu noble base) is the one supported host. Ubuntu 24.04 (shares Mint 22's base and test machines, not SeedDesk's daily system), Fedora 44 Workstation (passes install, uninstall and `make check` in test machines, unvalidated on physical hardware: [Fedora status](FEDORA_STATUS.md)) and Arch Linux (passes install, reboot and uninstall, no complete `make check` yet: [Arch status](ARCH_STATUS.md)) are close but incomplete. All four have validated releases (Mint 22.x and Ubuntu 24.04 share `ubuntu-24.04`); `validated` says only that setup and gates accept the release. Unvalidated releases, refused derivatives and the exact-release gate rule: [host distributions](HOST_DISTRIBUTIONS.md). Installed login, unlock, Restart and uninstall remain usable without a matching profile.
- Use a graphical-session terminal and a Git clone (not a source archive) whose path contains only letters, digits, `/`, `_`, `-` and `.`. Commands: [INSTALLING.md](../../INSTALLING.md#first-installation). With `apt`, setup preserves existing manual/automatic marks and package holds; an outdated held claim names the required `apt-mark unhold` repair. Holds, version locks, exclusions, audio providers and Fedora's `rustup-init`: [native host policy](HOST_DISTRIBUTIONS.md#native-host-policy-claims-and-installation), [Fedora mappings](HOST_DISTRIBUTIONS.md#fedora-mappings).

#### After installing dependencies

- Use `sudo make run` / `sudo make run-fast` for root work (install + development claims so every install can gate and land Mutator work), and `make run` / `make run-fast` for user work (both check the development claim and name `sudo make run-fast` when due). Commands dispatch to independent source trees. Only fresh-install `--install-only` without `--development` installs the install claim alone.
- On a verified fresh host, setup continues as the dropped account worker (unusable NSS homes require repair). A launch record that does not select account mode is refused with its data intact; see [account activation](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command).
- For user work, normally run `make run-fast` as your account. Before building, launch checks the host package and unlock policy; root work due names the exact `sudo make run-fast` repair (installed compatible account logins continue with a repair notice). Root setup installs the fixed host package from `root/` using a compiler run as the account ([installation footprint](INSTALL_FOOTPRINT.md)).
- Missing requirements block new terminal launches. `make install-report` runs as you and includes hardware, groups, requirement/package checks, units, this/previous boot's relevant journals, and the account's installation, performance snapshot and crash reports via `RuntimeLocations` below the NSS home (listing the root-private host tree only as far as the account sees it). Cold first-build timings: [build timings](BUILD_TIMINGS.md#cold-run-fast-compilation).

#### Ubuntu/Mint development audio, QEMU units and package removal

```sh
sudo make run-fast
```

- The development claim adds test requirements and uses private audio servers with the installed PulseAudio or PipeWire Pulse provider. Where PulseAudio was absent or automatic, it owns login service/socket drop-ins preventing competition with PipeWire (manually installed PulseAudio keeps its login choice; later installs preserve the installed claim's decision). Running servers are left alone (read at next login or `systemctl --user daemon-reload`); an existing drop-in of unknown ownership refuses installation.
- It also owns `qemu-kvm.service` and `run-qemu.mount` system drop-ins letting those Debian QEMU units start only when libvirt (`/usr/sbin/libvirtd` or `/usr/sbin/virtqemud`) is installed ([development claim drop-ins](INSTALL_FOOTPRINT.md#development-claim-drop-ins)).
- Remove SeedDesk's drop-ins and keep that opt-out on future updates (if removing and reinstalling the claim, pass `--keep-pulseaudio` again):
  `sudo make run-fast ARGS=--keep-pulseaudio`, then `systemctl --user daemon-reload` as each affected user (or log out/in).
- Purge only claims you installed (removing development alone keeps installation requirements; review `autoremove` as it covers **all** unused automatic packages, not just SeedDesk dependencies, and explicitly install anything to keep; claims never re-mark older manual packages or remove masks/drop-ins they do not own; leaves checkout and account's Rust toolchain intact, while purging install removes SeedDesk's required host components):
  ```sh
  sudo apt-get purge seeddesk-host-development seeddesk-host-install
  sudo apt-get --simulate autoremove
  sudo apt-get autoremove
  ```
- Optional disposable-guest check (no Test Job runs it): [fresh-install diagnostic](FRESH_INSTALL.md).

### Developing on Arch

Arch is close, but no complete `make check` has passed on Arch yet. Install dev requirements, reboot if requested, then run gates as your account:

```sh
sudo make run-fast
make gate-info
make check
```

Requires read/write `/dev/kvm`, working Bubblewrap sandbox, disk headroom, and an Arch guest with the host's exact native-library versions (authenticated metadata and package signatures; missing exact versions refuse preparation rather than substituting newer libraries; verified caches work offline, missing inputs cannot). A missing package or failed guest is never a skip. See [guest recipes](VM_GUEST_RECIPES.md), [capability-based skips](TEST_CAPABILITIES.md), [Arch status](ARCH_STATUS.md).

### Developing on Fedora

Fedora 44 Workstation is unvalidated on physical hardware, but in test machines with SELinux enforcing it passes installation, reboot, uninstall and footprint runs, the complete native `make check` (including Fedora 44 VM modes), and post-gate account launches (`make run-fast` and `make run`). Log in via GDM or console (Fedora 44's LightDM cannot open a Wayland session under SELinux enforcing). See [Fedora status](FEDORA_STATUS.md).

### Launching

```sh
make run       # accept, install and start
make run-fast  # reuse/build without acceptance, install and start
```

- Requires an active local graphical logind session on the same seat on a VT other than VT9 (preflight revalidates before switching; normal stop restores it; broker crashes/timeouts first attempt locked recovery in the same login; an occupied VT9 is refused without stopping its owner; unmet requirements name repair and verification commands).
- Inside an account-mode SeedDesk session, these replace the broker in the same login and close every app including the terminal (no password requested; if the new broker fails readiness, replacement attempts to restore the previous runtime, though broken host libraries, lost DRM master, supervisor death or power loss can still require manual recovery). Use generation hot reload to keep apps open.
- No account runtime runs as root. Only explicit root setup installs the private PAM default (administrator/vendor policies keep priority) and shared kernel-limit changes (exhausted per-account inotify pools may report `EMFILE` despite free process descriptors; [host capacity](MUTATOR_GATE_RELIABILITY.md#host-capacity)). Restart installs no host package. See [rootless launch](ROOTLESS_LAUNCH.md), [screen unlocking](UNLOCKING.md).
- SeedDesk builds its own pinned X server: updates require a whole-session restart (hot reload keeps running servers); missing/mismatched server refuses X11 launches while desktop and Wayland apps continue.

### Logging in to SeedDesk

- Host setup adds **SeedDesk** to display-manager sessions (logout returns to greeter). LightDM autologin: `autologin-user=<you>` and `autologin-session=seeddesk` under `[Seat:*]`; other DM PAM services may need an [administrator declaration](ROOTLESS_LAUNCH.md#display-manager-account-adoption).
- Login tries the newest complete build retained for the recorded checkout's committed HEAD, falling back to its installed compatible runtime/predecessor. Root work due never refuses that login: it shows repair guidance. Only one SeedDesk login is supported at a time; Restart preserves that login.

### Locking and switching user

- `loginctl lock-session` / `unlock-session` integrate with lock screen and logind's `LockedHint`. LightDM sessions also offer **Switch user**, leaving your session locked behind the greeter (other display managers have no Switch user button; other accounts must choose another desktop).
- Mutator's **Restart SeedDesk** installs the retained runtime for clean canonical HEAD; **Build and restart** compiles it first if absent (dirty state disables the control; root work due names `sudo make run-fast`; Restart closes all apps and asks for confirmation; a compile-only runtime remains ungated until `make check`).
- Validate and publish a canonical generation: `make check`, then `Super+W`. Failed activation preserves running apps and normally keeps the current generation intact (in-flight PolicyKit prompts and display trials cancel; failed rollback enters recovery). Mutator worktree `make check` validates that clean committed worktree and never changes canonical's activation candidate. `make help` lists commands.
- `make stop` prints `sudo /var/lib/seeddesk/maintenance/seeddeskctl stop`; run it yourself to end the session (the same controller handles crash cleanup and uninstall; stopping a display-manager session returns to its greeter).

## Diagnostics

```sh
make logs
sudo /var/lib/seeddesk/maintenance/seeddeskctl crash-report
make install-report
```

Content-free performance snapshots survive session exit under the NSS home's `.local/share/seeddesk/runtime/data/performance` (Mutator exposes `$SEEDDESK_PERFORMANCE`). Unexpected built-app failures and themes replaced with Original after failing prepare a dormant investigation with exact build identity and bounded evidence; opening it starts the agent (raw capsule or journal text requires **Share once**). See [performance records](PERFORMANCE.md), [crash investigations](MUTATOR_WORKSPACES.md#automatic-application-crash-investigations).

## Architecture

- [Architecture overview](../../ARCHITECTURE.md)
- [Design philosophy](DESIGN_PHILOSOPHY.md)
- [System status](SYSTEM_STATUS.md)
- [Hot reload](HOT_RELOAD.md)
- [Removable media](REMOVABLE_MEDIA.md)
- [Mutator workspaces](MUTATOR_WORKSPACES.md)
- [Testing](TESTING.md)
