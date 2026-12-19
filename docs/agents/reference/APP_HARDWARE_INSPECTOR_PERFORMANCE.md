# Drawing measurements

Offline workloads call the production canvas and full-frame painter over the app's synthetic test machine (never reading host hardware or connecting to a display). They are ignored tests compiled through the app's `perf-build` Makefile goal; normal acceptance never runs them or asserts timing thresholds.

```sh
python3 scripts/performance.py list hardware-inspector
python3 scripts/performance.py run --select hardware-inspector --scales 1 4 --seconds 3
```

- **Parameters**: render scale is `--scales` integer square root (`1`/`4`/`16` = 100%/200%/400%). Compact frames are 960×508 logical pixels; large frames are 1920×1016. Full-frame cases select Processor and alternate the hovered toolbar button while retaining the warmed glyph cache; `fill` measures a clipped rectangle in the large buffer separately from glyphs, layout, and clearing.
- **Output & scope**: each frame workload emits `HARDWARE_INSPECTOR_FRAMES` in retained stdout (256 individual warm raster durations, misses against 6.944444 ms / 144 Hz, and pixel checksums for both hover states), separate from the performance runner's throughput batch averages. Fixture setup, pixel-buffer allocation, probing, Wayland submission, compositor work, and presentation are outside measurement; synthetic miss rates are not live session miss rates.
- **Comparison**: compare identical fixtures and settings across revisions on the same host, alternating baseline and candidate runs. Inspect the runner's contention verdict before interpreting a gain: contended results are exploratory, and CPU timings do not eliminate effects of shared caches, memory bandwidth, or CPU frequency.
- **Live follow-up**: use Try this version and close and reopen Hardware Inspector to launch the accepted binary. Repeat hover changes at the same size and display scale, then read the new build's partition (by default in `~/.local/state/seeddesk-task-manager/frame-stalls-v3.json`) and join it to broker records with `python3 scripts/frame_stalls.py`. Historical misses remain in the aggregate; compare build partitions rather than expecting that count to fall.
