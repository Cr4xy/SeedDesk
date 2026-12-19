# Seat operations on the adopted logind login

SeedDesk pins libseat to `logind`. The fixed spawner supplies matching `XDG_SESSION_ID`/`SEEDDESK_LOGIN_SESSION_ID` and `XDG_SESSION_TYPE=wayland`. Before desktop work, the broker verifies logind's session ID, user, leader, seat, VT, local status, class, and non-closing state against the adopted login, then rechecks leader identity. Absent/mismatched selection, failed seat open, or a returned seat not matching SeedDesk's refuses startup.

[libseat's pinned backend](https://github.com/kennylevinsen/seatd/blob/0.8.0/libseat/backend/logind.c) uses a present session ID exclusively and `TakeControl(false)`, never forcing out another controller or falling back to another login/backend. Device leases release libseat registration after master-state cleanup on failed setup or renderer retirement so GPU rebuilds can retake the device. See [account launch](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command).

## Seat failure handling

- Initial dispatch failure refuses startup; interrupted/nonblocking dispatches retry; runtime dispatch or disable-acknowledgement failures report lost authority (broker releases input, stops visible-session captures, and pauses rendering).
- If the kernel proves another VT active, broker/apps remain paused at most 30 s with independent kernel-VT observation after notifier removal; return to this VT, unreadable VT, or expiry tears down normally. Permanently lost authority never reactivates; rebuilding it without restart remains unsupported.
- **Another program holding the display at return**: on VT return, logind calls `SET_MASTER` on the session's DRM descriptor. If another descriptor is DRM master, the kernel refuses with `EBUSY` (even to root)—e.g. a program that opened a primary `card*` node while nobody held the display and still has it open, typically from a text console that does not drop master on VT leave (`kmscube`, `modetest`, GStreamer `kmssink`). logind keeps the device paused, sends no `ResumeDevice`, logs nothing, and never retries (even after the program ends):
  - *libseat 0.8.0 (Ubuntu 24.04, Mint 22)*: enables a DRM session only on a DRM `ResumeDevice`. While every driven card is held, the broker receives no `ActivateSession`: journal shows `session_paused` without `session_activated`, the screen stays on the console/other picture, and the keyboard is dead (input released; logind `K_OFF` disables Ctrl+Alt+F-keys), while broker and programs keep running. The power button still shuts down (power-key claim dropped on pause) unless another program blocks `handle-power-key` outside a session (e.g. GNOME media-keys while a GNOME login is open). If only some driven cards are held, the first `ResumeDevice` enables the seat and the broker ends as below.
  - *libseat 0.9.x (Fedora 44, Arch, Ubuntu 26.04)*: enables the seat on the session's `Active` property; activation fails at DRM reset and the broker ends the session (`session_activation_failed`, stage `activate_graphics`; exit record's holder scan names the program).
  - *Recovery without loss (libseat 0.8.0)*: end the program (`sudo fuser -v /dev/dri/card*` lists holders), then switch to another VT and back (`loginctl activate` does nothing since the session already counts as active). Remotely: end the program, run `sudo chvt 3`, then `sudo chvt` with this login's VT. At the machine: Alt+SysRq+R returns this VT's keyboard to text mode so Ctrl+Alt+F3 works (needs `kernel.sysrq` = `1` or containing `4`; Ubuntu/Mint ship `176`, which does not). After rescue keys, the kernel console keeps reading the keyboard under SeedDesk (`Alt+Left`/`Alt+Right` switch VTs, `Ctrl+Alt+Del` restarts) until a broker retakes control: save work and choose Restart SeedDesk. SeedDesk does not detect or repair this case.
- The 250 ms VT-switch guard checks accepted-but-no-switch (not D-Bus timeout). Later pause still suspends, and drawing independently checks kernel VT/seat state. Do not widen this bound for unmeasured load.

## Operations that no longer need broker privilege

- Libseat/logind `TakeDevice` handles DRM/evdev opens, hotplug, DRM master, VT mode, and revocation; input closes on pause and reopens through that seat.
- Escape keys use `Session::change_vt` / logind `Seat.SwitchTo` (occupied and unused console VTs), retaining render-quiescence, confirmation, and restore ordering.
- The controller activates the exact console login with `Session.Activate` before broker start; readiness checks the kernel VT (no `chvt` required). Parallel desktop/greeter return retains its logind/display-manager route.
- The broker runs in the adopted local login, allowing password-free seat/VT operations under host policy (`XDG_SESSION_ID` alone changes neither cgroup nor PolicyKit identity). Validation adds two bounded local D-Bus queries, no new executable or prompt.

## Durable sound and render access through device groups

- SeedDesk relies on host `audio` and `render` device-group permissions: explicit setup adds the account to these groups; the broker never chmods them. NSS supplementary groups also reach spawned apps/X servers, permitting fresh opens after hotplug, off-VT, in parallel logins, and shared PipeWire/PulseAudio services independently of active-seat ACLs or generation reload.
- **Any account program can open sound/render devices, including the microphone, while SeedDesk is inactive or stopped** (accepted permanent account access).
- Run **`sudo make run-fast`, then reboot** (a new terminal, Restart SeedDesk, or PipeWire restart cannot refresh every surviving user manager/login). Preflight checks NSS, actual user-manager groups, and login credentials (following a root PAM leader to its user process). Ordinary builds, merges, and later launches add no group mutation/prompt. Provenance and uninstall recovery: [INSTALL_FOOTPRINT.md](INSTALL_FOOTPRINT.md) and [UNINSTALL.md](UNINSTALL.md).

## Raw HID and the remaining boundary

Raw HID uses [the fixed service](ROOTLESS_HID.md) (pinned kernel identity, safe-report classification, account-only ACLs, hotplug, withdrawal recovery), not logind `TakeDevice`; an absent host service grants no raw HID access. Login creation, application groups, and other privileged mechanisms have their own fixed-service contracts.

## Validation and activation

- Deterministic tests cover login/seat validation, generated unit, stale credentials, and setup/uninstall provenance (including interrupted/reused/uncertain records).
- Existing VM cases cover real PAM startup, scanout/input, and seat departure/return.
- `vm-full-media-reload` (approved by SeedDesk's maintainer) opens real ALSA control/DRM render nodes as the app account on unused VT8 while the account has no active graphical VT. Its 2D virtio GPU proves access, not production 3D contexts or a full ALSA suspend/reopen cycle; other-account, hotplug, and parallel-login variants were omitted at the maintainer's request because they use the same group permissions.
