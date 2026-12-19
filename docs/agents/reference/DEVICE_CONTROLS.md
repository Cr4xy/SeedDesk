# Device controls: drivers offering a device's own settings

SeedDesk speaks no device's private protocol. A *driver* — normally the windowless background half of an asset-repository app — offers each device it finds as data, and Settings' Sound page draws those controls beside the sound card the same USB device carries. Wire, bounds, and both ends live in `crates/apps/seeddesk-app-services/src/device_controls.rs` (an app interface module); Settings' end is `apps/settings/src/pages/sound/hardware.rs`.

## A driver app

```toml
noninteractive = true
background = true

[capabilities]
hid = [{ vendor = 0x1234, product = 0x5678 }]
app_ipc = ["device-controls"]
```

- Hold a kernel lock so a second copy exits zero, listen with `device_controls::Server::bind_for(<app id>)` in the launch's `device-controls` channel directory, wait on `Server::descriptors` (plus own devices, with a cadence only where a device announces nothing), and call `Server::serve`.
- Answer every `Asked::Hello` and device change with the whole `FromDriver::Devices` statement in that peer's language; answer every `Asked::Set` with `Server::answer` before stating `devices` again with `applied` raised to that request. Check a change with `Device::accepts` before touching the device, keep only the last of several sets of one control asked at once, and ship own labels and translations.
- Name the USB device by `/sys/devices/...` (parent of the HID interface its node belongs to) and USB serial for sound-card matching. The broker restarts the half when declared HID nodes change ([ROOTLESS_HID.md](ROOTLESS_HID.md)), so it starts from what the device says.

## The wire

- One JSON value per line, at most 256 KiB, schema 1; every statement is checked against `MAX_*` bounds and one outside them closes the connection.
- Settings speaks first with `hello` (schema and interface-language tag; repeated when language changes), then sends `set` (increasing request number, device, control, value). A driver states `devices` (with `applied`) and `outcome` (request, optional failure text).
- Controls: number (`minimum`, `maximum`, `step`, `decimals`, unit `none`/`percent`/`decibel`), switch, choice among named values, colour, or read-only text, in labelled groups, each `enabled` or shown only. No rules show or hide controls.

## Settings' end

- Follows `~/.local/state/seeddesk/app-ipc/device-controls/` with the shared watcher (sockets owned by this account, never through a link, at most 16, without `SO_PEERCRED` peer-process verification) and numbers each device per connection so restarts never deliver a pending change or Retry to a device it was not asked of.
- Places a device under the input (or, for a card with none, the output) of the one card whose USB device or serial matches what the driver reported, and otherwise last among the inputs.
- Directory and ownership checks keep out other host accounts and sandboxed apps not declaring `app_ipc = ["device-controls"]`, not unconfined same-account processes. Every app declaring the channel shares its directory, so a socket's name and claimed USB device path and serial are unverified driver metadata; declaring `app_ipc` is a capability an external repository's approval covers.
