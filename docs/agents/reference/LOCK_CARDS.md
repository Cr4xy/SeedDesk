# Lock-screen cards

Applications can publish a lock-screen display without running inside the compositor, belonging to SeedDesk's application catalog, or receiving input while locked. The interface is a JSON file, not executable plugin code; any language can publish it.

Write a complete document to a temporary file, then atomically rename it to `$HOME/.local/state/seeddesk-lock-cards/<publisher>.json` (`$HOME` is the account running SeedDesk; fixed to account home even when `XDG_STATE_HOME` points elsewhere, while private application data uses the configured state directory). Publisher names are <=64 ASCII letters, digits, `.`, `-`, or `_`, and cannot start with `.`. A confined asset-repository app sees its host directory `~/.local/state/seeddesk-lock-cards/by-repository/<repository>/<app_id>` at that lock-card directory path and publishes under its `<app_id>`; the desktop reads only `<app_id>.json` there for the repository the active catalog names for that id, and while installed, a flat file of the same name is not read ([ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md)). `stopwatch` is reserved for that application: refused under `by-repository` and never carries a forecast.

```json
{
  "schema": 1,
  "title": "Build monitor",
  "expires_at_ms": null,
  "content": {
    "kind": "status",
    "rows": [
      {"label": "Project", "value": {"kind": "text", "text": "Tests running"}},
      {"label": "Elapsed", "value": {"kind": "elapsed", "since_ms": 1789894800000, "accumulated_ms": 0}},
      {"label": "Break", "value": {"kind": "countdown", "ends_at_ms": 1789896600000, "finished": "Time for a break"}}
    ]
  }
}
```

- **Times, removal & privacy**: Times are Unix epoch **milliseconds**. The desktop updates `elapsed` (`accumulated_ms` + elapsed since `since_ms`) and `countdown` (rounds remaining fractions up to the next second, displays `finished` at deadline) each second without publisher rewrites; clock arithmetic saturates on wall-clock changes or overflow. `expires_at_ms` is optional and expired documents disappear without another publisher write; delete an ordinary status document or publish empty `rows` to remove its display. Publish only information intended to be visible while locked.
- **Bounds & validation**: Max 256 KiB and 16 rows; 120-character limit per title, row label, text value, and `finished` message. Control characters, bidirectional embedding/override/isolate characters, unknown fields, and unknown schema versions are rejected. Considers each sandboxed repository app in the active catalog and at most 128 entries in the card directory; accepts at most 8 status providers (Stopwatch reserved a place). Non-regular files, final-component symlinks, oversized, and malformed documents are ignored; a malformed provider does not discard other accepted providers.
- **Layout & budget**: Cards occupy spare room to the right of the prompt and forecast, or below them on narrower displays; scroll over that area to read additional rows. The password field, authentication messages, and forecast card retain their layout and key bindings. Optional status cards are omitted when no spare room exists, and under an exhausted drawing budget they are removed before the desktop reduces the prompt's detail.

## Forecasts

Any publisher other than `stopwatch` may instead carry `"kind": "forecast"`, drawn under the passphrase field: present reading, a strip of the next day's hours or next week's days, and controls to walk through them without unlocking anything. Room exists for one forecast, so the desktop draws the most recently written valid, unexpired forecast that still describes weather ahead.

```json
{
  "schema": 1,
  "title": "Forecast",
  "content": {
    "kind": "forecast",
    "place": "Berlin",
    "stated_at_ms": 1789894500000,
    "utc_offset_seconds": 7200,
    "now": {"at_ms": 1789894800000, "sky": "partly_cloudy", "temperature_c": 15.0},
    "observed": {"at_ms": 1789894500000, "sky": "rain", "temperature_c": 14.2, "feels_like_c": 12.5, "wind_kmh": 11.6, "wind_from_degrees": 280},
    "hours": [{"at_ms": 1789894800000, "sky": "rain", "daylight": true, "temperature_c": 14.0, "precipitation_chance_percent": 60, "precipitation_mm": 0.4}],
    "days": [{"at_ms": 1789894800000, "sky": "rain", "high_c": 16.0, "low_c": 8.0, "precipitation_chance_percent": 70, "precipitation_mm": 2.1}]
  }
}
```

- `place`: short name only (a lock screen is read by whoever stands in front of it). `stated_at_ms`: when the newest statement was made (shown as card age). `utc_offset_seconds` (at most 18 hours either way): names hours and days in the place's own time.
- `now`: forecast's own present reading; `observed`, when present and within 6 hours of the current time, is preferred to it. The present reading is labelled with its own time separately from the forecast age in the header.
- An hour is named by the instant it begins and a day by any instant inside it. `daylight` decides whether a sun or moon is drawn, defaults to `true`, and is computed by the publisher from its own sunrise and sunset.
- `sky` must be `clear`, `mainly_clear`, `partly_cloudy`, `overcast`, `fog`, `drizzle`, `rain`, `snow`, `showers`, `snow_showers`, `thunderstorm`, or `unstated` (publisher maps its service's codes). Every measurement is optional and states its unit in its name.
- Accepts at most 72 hours and 16 days (shows up to 24 hours and 7 days); unknown fields, non-finite numbers, and over-long text are refused like any other malformed document. Reread by a separate bounded reader at most once a minute; republish whenever the application saves a new forecast.
- **Stopwatch**: Publishes running stopwatches, running countdowns, and finished countdowns until cleared or restarted; paused and cleared clocks leave the display. Publishes on ordinary state writes; its application data remains authoritative.

## Unlock isolation

No callbacks, commands, event subscriptions, authentication hooks, client surfaces, or arbitrary drawing coordinates exist in a status card. SeedDesk owns layout, typography, clipping, time calculations, and input; no input is sent to a publisher, all keyboard events go to the lock handler, and scrolling the status area only moves its viewport.

File I/O and JSON parsing run in bounded background workers with capacity-1 mailboxes; the desktop only takes completed results and never joins a worker while drawing, typing, unlocking, or discarding cards. Nonblocking opens and regular-file checks reject FIFOs and devices. A blocked filesystem can occupy a reader, but cannot occupy the unlock loop or cause repeated locking to create more readers.

The [seeddesk-lock-card crate](../../../crates/seeddesk-lock-card/src/lib.rs) provides the shared Rust `Document` and atomic `publish`.
