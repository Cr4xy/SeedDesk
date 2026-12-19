# Hardware fixes

SeedDesk maintains no model-specific fixes. A person writes a per-machine fix (or asks a Mutator chat to) as a declarative JSON file (never a script); explicit privileged setup applies and reverts it.

## Where fixes live

- One JSON file per fix in `~/.config/seeddesk/hardware-fixes/<name>.json` (always below `$HOME`, not `XDG_CONFIG_HOME`, since `sudo` reads them), with `<name>` matching `[a-z0-9-]{1,48}`.
- Only the first 8 such files in name order, <=4 KiB each, are read (fitting root's 64 KiB control channel); other files are ignored.
- **Hardware Inspector → Drivers and firmware** shows every fix: invalid (with reason), non-matching, applied as written, and waiting for setup; its identity panel lists this machine's fields to copy into a new fix.

## Format, version 1

```json
{
  "version": 1,
  "title": "Bass speakers on the Yoga Pro 7",
  "match": {"dmi": {"sys_vendor": "LENOVO", "product_version": "Yoga Pro 7 14IAH10"}, "pci": ["8086:7728"], "usb": ["0b05:1a30"]},
  "actions": [
    {"kind": "module-option", "module": "snd_sof_intel_hda_generic", "option": "hda_model", "value": "alc287-yoga9-bass-spk-pin"},
    {"kind": "block-module", "module": "clevo_xsm_wmi"},
    {"kind": "device-property", "usb": "0b05:1a30", "property": "ID_INPUT_TOUCHPAD_INTEGRATION", "value": "internal"}
  ]
}
```

- `title`: 1–120 characters.
- `match`: >=1 criterion (empty is refused so a fix cannot apply everywhere). `dmi` (`sys_vendor`, `product_name`, `product_version`, `product_family`, `board_vendor`, `board_name`) matches trimmed `/sys/class/dmi/id/<field>` exactly. Every listed PCI (`vendor`/`device`) and USB (`idVendor`/`idProduct`) device (`vvvv:pppp` hex) must be present.
- `actions` (1–16): `module-option` -> `options <module> <option>=<value>`; `block-module` -> `blacklist <module>`; `device-property` -> udev rule `ENV{<property>}="<value>"` on the single `pci` or `usb` device named, with `<property>` starting with `ID_INPUT_` or `LIBINPUT_`.
- Token limits: module `[a-z0-9_-]{1,64}`, option `[a-z0-9_]{1,64}`, property `[A-Z0-9_]{1,64}`, value `[A-Za-z0-9_.,:+-]{1,128}` (prevents modprobe `install`, extra lines, udev `RUN`, or service-starting properties). Kernel command-line parameters, initramfs contents, packages, and services are outside the format (Hardware Inspector suggests the distro's own commands instead).

## Applying and taking back

- `sudo make run-fast` passes the fix files as bounded input to the fixed root setup kit; root (`root/setup/hardware_fixes.py`) parses them independently under the same rules.
- When any valid matching fix is new or changed, it lists every fix file in the sudo terminal before asking: fixes that write nothing come first with their reason (invalid, not for this computer, or blocked by a non-SeedDesk file); the exact drop-in lines a `yes` writes come last, followed directly above the prompt by one summary line counting them and naming their fixes. Every printed line (reasons included) maps unprintable characters to `?` and quotes <=64 characters of a fix file so file text cannot move the cursor or stand between the `yes` lines and the prompt.
- Only a typed `yes` applies fixes—or `ARGS=--apply-hardware-fixes` when running without a terminal (fresh-install guests, scripted runs). Any other answer leaves fixes and the record's `sources` unchanged (keeping root work due) while other setup steps continue. Because fixes live outside the checkout and survive a fresh clone, this prompt runs regardless of checkout trust.
- On confirmation, for each valid matching fix, root writes only needed `/etc/modprobe.d/seeddesk-fix-<name>.conf` and `/etc/udev/rules.d/90-seeddesk-fix-<name>.rules`, reloads udev rules, and records each fix's file SHA-256 and written bytes in world-readable `/var/lib/seeddesk/hardware-fixes-v1.json`.
- Removed, edited, or no-longer-matching fixes are taken back (taking back alone asks nothing): root deletes drop-ins only if their bytes match the recorded ones, and reports edited copies instead of deleting them. Unchanged applied fixes are neither listed nor asked about again. Module options/blocks take effect on next module load (normally after restart).
- Root-work detection names `sudo make run-fast` while the folder differs from the record's `sources`. Uninstall removes recorded unchanged drop-ins with SeedDesk's footprint; see [INSTALL_FOOTPRINT.md](INSTALL_FOOTPRINT.md#account-hardware-fixes).
