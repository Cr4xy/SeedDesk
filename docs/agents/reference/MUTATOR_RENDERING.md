# Mutator rendering

Mutator renders with hardware Vulkan when available (layout, text rasterization, image decoding and conversation processing stay on CPU; GPU draws cached glyphs, pictures and shapes in painter order).

- Unavailable GPUs or Vulkan API errors (device loss, failed submission) fall back to software for the rest of the window's lifetime without losing conversation state or drafts. In-process driver crashes (`SIGSEGV`/`SIGABRT`) still terminate the window and recover to the last saved draft checkpoint on reopen.
- Retired frame callbacks cannot confirm display of a replacement approval card.
- Force software with `SEEDDESK_MUTATOR_RENDERER=software`; diagnostics report `mutator_renderer`, `mutator_renderer_error` and `mutator_renderer_device_lost`.

## Validation and measurement

- Pixel tests compare GPU vs software; headless Wayland tests cover presentation, resizing and device loss (hosts require the Vulkan loader and Mesa lavapipe; lavapipe proves rendering correctness, not hardware acceleration).
- `python3 scripts/performance.py run --select mutator.gpu-scene --scales 1 4 16` measures CPU command preparation only (excluding submission, GPU execution and presentation); use hardware sessions for end-to-end latency. Workloads are opt-in with no acceptance threshold.
