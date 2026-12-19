# SeedDesk app GPU presenter

`seeddesk-app-gpu` is the standard GPU-first presentation layer for native SeedDesk apps, connecting Wayland/X11 windows to `wgpu`:
- High-performance Vulkan adapter preference; direct swapchain presentation when the window system and driver agree, or a shared-memory (SHM) bridge when a hardware GPU exists but direct presentation does not.
- Resize, lost-surface retry, timeout, and device-failure handling.
- Software Vulkan exists only behind `test-support` (`Presenter::for_test`, `Offscreen::for_test`) and `footage`.

## Adapter policy & features

- **Production**: Deliberately rejects CPU Vulkan adapters (`llvmpipe`); keep software rendering as an explicit application fallback rather than presenting `llvmpipe` as GPU acceleration.
- **Footage**: `scripts/footage.py` enables `seeddesk-app-gpu/footage` for every app naming the crate directly. Headless recordings fall back to software Vulkan after hardware adapters (slowly, same shaders) and always present via SHM because the recorder's clock sends frame callbacks only for kept frames. No product build, preview, or test selects `footage`.
- **`Options`**: Configure `Options::new(label)`, `required_features`, `optional_features` (query `presenter.device().features()` before using), required limits, and memory policy. To exceed `wgpu`'s default 256 MiB buffer limit, set `Options::adapter_buffer_size(true)`, read the real limit from `presenter.device().limits()`, and create buffers inside `checked` so driver-reported `wgpu` validation and OOM errors return `Result` instead of `wgpu`'s uncaptured-error panic (on Linux, unified-memory or GTT spillover can still trigger OS `SIGKILL`).
- **`Offscreen`**: Use `Offscreen::new(options)` (or `Offscreen::for_test` behind `test-support`) for windowless work (exports or worker-rendered frames). Uses the same adapter selection, CPU-Vulkan refusal, and `InitError`; only label, features, limits, and memory hints apply. Holds only device, queue, and adapter description (caller creates targets and reads back); clones share one device across workers.

## Crate dependency & presentation API

Name the crate from SeedDesk's app interface (`docs/agents/reference/APPS.md`) and import `wgpu` through it so both sides share one API version:

```toml
[dependencies]
seeddesk-app-gpu = { version = "*", registry = "seeddesk-app-api" }
```

- **Sync/direct flow**: Construct via `Presenter::for_leased_window(lease, Options::new(...))` (using `WindowLease`, `Options`, `Presenter`, `SharedMemory`, `FrameError`). Call `presenter.acquire(w, h)` -> `Ok(Some(frame))`, `Ok(None)`, `Err(FrameError::Retry)` (schedule another frame), or `Err(FrameError::Fatal(msg))`. Pass `presenter.needs_shared_memory().then(|| SharedMemory::new(bytes, stride))` to `presenter.submit(frame, encoder, compatibility_canvas)` (handles `Ok(())`, `FrameError::Retry`, `FrameError::Fatal`).
- **Compositing (`layer`)**: `layer::Layers` lays a window-sized transparent CPU canvas over a frame as premultiplied colour. `layer::Painted` keeps a painted image on the GPU and sends only the dirty box via `upload` (returns `Result`). `Layers::layer` binds a compatible GPU-retained texture view and `Layers::lay` places it at native size (used by Calculator).

## Presentation loop, bridge & checked allocations

- **`submit` vs `submit_bridge`**: `submit` with `SharedMemory` waits for GPU readback (up to 1 minute if the GPU stops)—use only in tests or outside a window loop. Window loops must keep answering input and close by using `submit_bridge`: the bridge worker submits, waits for readback, copies pixels into memory it owns (no window memory is lent), and calls `Presenter::wake_with`.
- **Bridge turn handling**: On `bridge_finished`, call `take_ready`, check `fits`, and copy into a free SHM frame with `ReadyFrame::copy_to` inside `Target::paint_if`; if no free SHM frame is available, return it with `keep_ready`. Only one frame is out at a time—while `bridge_pending` is true, acquire no other. A failed frame is answered once by `take_ready` as `FrameError::Fatal` (the software fallback point). The worker starts before compatibility images are created (process refused at setup if spawn fails) and holds its own device handles so dropping `Presenter` does not wait.
- **Checked image creation**: New-size compatibility images and `layer::Painted::upload` resizes run inside `checked`, surfacing validation/OOM as `FrameError::Fatal` (keeping what was held before) instead of panicking. Linux unified-memory/GTT spillover can still `SIGKILL`. `Painted::upload`'s `queue.write_texture`, `Presenter::resize` (`surface.configure`), and compatibility readback `Vec` allocation run outside `checked`.
- **Surface commits & shell**: Direct presentation requests any Wayland frame callback before `submit` (`wgpu`'s `present` commits); SHM attaches and commits after successful submission. Shell apps opened with `seeddesk_app_commons::shell::Window::presented()` run `Application::present`, where `Target::native_lease` hands over the window owner, `request_frame` requests the frame callback and sets buffer scale, and `paint` attaches/commits SHM frames (handling Wayland commits or X11 uploads and pacing). `apps/gpu-canary` is the smallest complete example of both paths.

## Target lifetime

- `WindowTarget` has private fields; construct from `WindowLease` or `Presenter::for_leased_window`. It keeps the native window alive through GPU cleanup and rejects new presentation after accepted close.
- Separately managed Wayland windows may use unsafe `WindowTarget::from_raw_wayland` or `Presenter::for_wayland`, where the caller must keep the actual owner alive through cleanup and serialize close with native operations (cloning a surface proxy supplies neither guarantee).
