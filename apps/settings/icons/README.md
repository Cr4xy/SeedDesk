# Settings page icons

All thirty-two `.argb` files in this directory are SeedDesk-owned artwork, covered
by the project's [MIT License](../../../LICENSE), copyright 2026 Brotcrunsher
and SeedDesk contributors.
Preserve that copyright and permission notice when redistributing them.

Eleven files are conversions of the former control applications' original
`icon.png` artwork. Each 128×128 PNG was resized to 64×64 using Lanczos and
written without a header as straight-alpha ARGB8888 pixels. In little-endian byte
order, each pixel is stored as BGRA. The conversions reproduce the committed
files byte for byte.

| Settings file | Original SeedDesk app's `icon.png` |
| --- | --- |
| `appearance.argb` | `appearance-control` |
| `language.argb` | `language-region` |
| `time.argb` | `time-control` |
| `keyboard.argb` | `keyboard-control` |
| `mouse.argb` | `mouse-control` |
| `sound.argb` | `audio-manager` |
| `printers.argb` | `printer-control` |
| `network.argb` | `network-control` |
| `bluetooth.argb` | `bluetooth-control` |
| `startup.argb` | `autostart-control` |
| `keyrings.argb` | `keyring-control` |

The other twenty-one files, `asset-repositories`, `accessibility`,
`fingerprints`, `account`, `notifications`, `camera`, `clipboard`,
`fun`, `touchpad-gestures`, `tablet`, `graphics`, `screen-sharing`,
`window-rules`, `default-applications`, `dictation`, `security-keys`,
`firmware`, `installations`, `own-files`, `displays` and `power`, are original drawings for their Settings pages in the same
pixel format, not conversions of an app PNG. Every page has artwork of its
own; no two pages share a file.

The original app PNGs' SeedDesk ownership was confirmed by the maintainer on
2026-10-05. The origins and MIT coverage of the eleven conversions and
`asset-repositories.argb` were reviewed on that date. Their licence declarations are in `../third-party-licenses.json`;
their hashes and this provenance text are read into the app's third-party
notices (`scripts/third_party_notices.py`) whenever it builds.
