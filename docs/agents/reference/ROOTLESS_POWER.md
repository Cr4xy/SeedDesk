# Power and brightness as the desktop account

The account broker acquires inhibitors, has logind set brightness and sleep the machine for its login, and uses the package's account permission for shutdown and reboot. No SeedDesk root service performs any of them; there is no root fallback. Laptop-power policy, profile service, keyboard LEDs and optional DDC helper/ACL limits are in [POWER_MANAGEMENT.md](POWER_MANAGEMENT.md). See [account launch and host updates](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command).

## Inhibitors

`src/compositor/hardware/power_service.rs` uses an authenticated desktop-account system-bus connection. The checked systemd 255 policy is `/usr/share/polkit-1/actions/org.freedesktop.login1.policy`; host overrides apply.

| Inhibitor | Policy and lifetime |
| --- | --- |
| `sleep`, `delay` | Protect focus/captures/scanout before any sleep; renew after resume. Retain a live delay through service failure while awaiting session protection. Default policy allows any subject. |
| `handle-lid-switch`, `block` | Hold only while active, observations usable, lid policy enabled and no competitor; release on VT departure/competing ownership. Defaults allow active/inactive local subjects. |
| `handle-power-key`, `block` | Hold only for active login, known inventory and no competitor; release on departure or competition; keep last known arbitration while the list cannot be read; unclaimed until first reading. Key opens courteous confirmation, independently of immediate Super+Escape policy. Defaults allow active/inactive local subjects. |
| `sleep`, `block` | Mirror portal/GNOME suspend inhibitors even off-VT or on capacity exhaustion. Defaults allow active/inactive local subjects. |
| `idle`, `block` | Mirror application/Wayland-idle requests through their process/request lifetime. Default policy allows any subject. |

Power-key ownership adds no shutdown-delay inhibitor or long-press timer; firmware emergency power cut stays outside the transaction. Acquisitions are noninteractive and have no multiple-session/ignore-inhibit variants.

The broker owns descriptors and account connection across generation replacement or stoppage; generation owns policy, shortcuts and timers. Inventory excludes the broker's own acquiring process and other accounts' idle rows. Passing a UID on a root bus connection is not account authentication.

Acquisition connection failure, malformed replies or timeout affect only new inhibitors: held descriptors and the independent monitoring connection survive, without a lock curtain. Acquisition retries when next needed, within the five-second retry bound; refusal logs once per purpose until success. `PowerState.missing_inhibitors` includes pending acquisitions. A monitoring-bus failure still protects the session before releasing delay. Deterministic tests cover credentials, requests and descriptor lifetimes; live PolicyKit permutations have no added VM assertion.

## Brightness is set by logind for the login

Panel backlights (`panel_brightness.rs` and the power monitor's `PowerOperation::Brightness`) and keyboard lights (`power_controls/keyboard.rs`) call `org.freedesktop.login1.Session.SetBrightness(subsystem, name, level)` on the adopted login's object, through `session_brightness.rs`. logind checks that the caller owns the session, that the session has a seat and that the device belongs to it, then writes the attribute; it needs no PolicyKit rule and the package grants no device permission. Values are read from pinned sysfs attributes. Each write validates 1–100% or the native range, the selected identity and maximum; auto selection prefers firmware, platform, then raw devices, and explicit selection never substitutes.

logind looks devices up by name and accepts no pinned descriptor. The native panel and keyboard writers revalidate the pinned identity immediately before asking and again after the answer; a device replaced under the same name between that last check and logind's lookup is reported as changed by the readback, but the replacement already took the level. A missing logind, bus or login makes brightness unavailable rather than falling back. For these native writers, a level logind accepted but the attribute does not show is reported as failed; the panel then asks for the previous level. Sources: [SetBrightness](https://github.com/systemd/systemd/blob/v255/src/login/logind-session-dbus.c), [writer](https://github.com/systemd/systemd/blob/v255/src/login/logind-brightness.c).

## Shutdown and reboot keep systemctl; sleep is the account's request

The account runs `systemctl --no-ask-password --check-inhibitors=no poweroff` or `reboot`, preserving systemctl's logind dispatch and automatic flags (no force, boot-loader argument, explicit kexec or explicit no-block option is added). The package's PolicyKit rule grants exactly logind's base `power-off` and `reboot` actions to the selected account's active local login. Other logins (`*-multiple-sessions`), inhibitors (`*-ignore-inhibit`), inactive or remote subjects, sleep and every unit-manager request keep the host's policy; administrator rules still compose with it. SeedDesk starts no unit itself; systemctl starts `poweroff.target`/`reboot.target` only when its logind call fails other than by refusal, for example without logind, and no rule grants that, so the host's policy decides it.

**Any local program of the account, while its login is active, can power off or reboot when no other login or inhibitor objects.** That same-account effect is accepted. Suppressing prompts supplies no missing authority; refusals remain visible. Menu/courteous and immediate Super+Escape paths retain their policy, including at lock screen. Logout ends only this login. Sleep modes are [the account's own logind requests](PRIVILEGED_SUSPEND.md).

Deterministic/headless tests cover account commands, brightness through a logind stand-in, sleep, reload and shutdown. Generated-rule tests run in polkit's Duktape engine and cover local, remote, active/inactive subjects and grant none of the other-login, inhibitor, sleep or unit-manager actions. Sources: [logind admission](https://github.com/systemd/systemd/blob/v255/src/login/logind-dbus.c), [inhibitor filtering](https://github.com/systemd/systemd/blob/v255/src/login/logind-inhibit.c), [systemctl dispatch](https://github.com/systemd/systemd/blob/v255/src/systemctl/systemctl-start-special.c), [flags](https://github.com/systemd/systemd/blob/v255/src/systemctl/systemctl-logind.c).

## Installation boundary

The fixed package owns the shutdown/reboot rule; the account broker owns its account connection, brightness and sleep requests. Broker changes have **no Try preview**: use **Merge untested**, then **Restart SeedDesk** after landing. Changes to the fixed rule also need **`sudo make run-fast`**. Ordinary builds and automatic merges never install root components.
