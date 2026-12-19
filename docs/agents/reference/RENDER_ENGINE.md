# SeedDesk render engine architecture

Architecture contract for SeedDesk's hot-reloadable rendering engine, which draws the desktop shell and themes and composites every window; every engine component implements these boundaries and invariants.

## 1. Standing product decisions

Maintainer-approved rules:

- **Arbitrary theme assets and programmable behavior.** Built-in and Asset Repository Theme Bundles 2.0 may ship fonts, vector art, textures, normal/roughness maps, 3D meshes, audio assets, standard WGSL materials/passes, and optional sandboxed WASM modules for custom control skins, window physics, and choreography.
- **Accessibility overrides across SeedDesk's pipeline.** High contrast, Reduce motion, Screen effects off, and `Ctrl+Alt+Shift+E` are enforced over every theme and custom material inside SeedDesk's composition pipeline (cannot force high contrast or stop animations inside third-party Wayland/X11 clients). Of these, only High contrast stops a theme's own WASM module ([THEMING.md](THEMING.md#what-stops-a-themes-own-program)). Swatch readability validates declared SeedDesk palette pairs through built-in effects—not custom WGSL `MaterialPass` shaders or third-party app pixels—holding shipped themes to WCAG 2 AA with high contrast off and on, and requiring every accepted theme's declared pairs to read with high contrast on.
- **Tiered hardware without crippling modern GPUs.** One engine runs on modern Vulkan (Tier 2), older OpenGL ES 3.0 / OpenGL 3.3 (Tier 1), and CPU software / headless (Tier 0), stepping down expensive effects via an automatic quality ladder instead of dropping old hardware or locking modern hardware to GLES 2.0.
- **One render engine for the desktop and window composition.** The render daemon draws the desktop shell and themes from the desktop's retained scene and composites every client window's buffers through one shared GPU context, glyph atlas, and compiled pipeline cache. Mutator and native apps draw their own windows.
- **`Original` stays pixel-exact with near-zero idle cost.** Mandatory: exact RGBA parity against `make style-gallery THEME=original AGAINST=<rev>` (zero tolerance), zero work when idle, hardware cursor plane, and direct scanout bypass for fullscreen video and games.

## 2. Crate topology and verified dependencies

New third-party dependencies pass `scripts/crate_standing.py`, the 30-day release-age policy, `Cargo.lock` pin compatibility, and permissive licenses (`MIT`, `Apache-2.0`, `Zlib`) with zero manual crate audits:

| Role | Crate / feature | Notes |
| --- | --- | --- |
| WGSL validation & cross-compile | `naga = 30.0.1` (`wgsl-in`, `spv-out`, `glsl-out`, `wgsl-out`) | Pinned; zero new crates. |
| Tier 2 Vulkan backend | `wgpu = 30.0.1` (`std`, `vulkan`, `wgsl`) | Pinned; zero new crates. |
| Tier 1 GLES 3 backend | `glow = 0.18.0`, `khronos-egl = 6.0.0` (`dynamic`) + `naga/glsl-out` | Pinned in root lockfile; supports `GL_TEXTURE_EXTERNAL_OES`, EGL DMA-BUF import, and native fence sync without `wgpu-hal/gles` bloat. |
| Vector graphics (all tiers) | `vello_cpu = 0.3.0` (`u8_pipeline`, `default-features = false`), `vello_common = 0.3.0` (`libm`), `svgtypes = 0.16.1` (`libm`, `default-features = false`) | Exact match for pinned `bytemuck 1.25.2` and `hashbrown 0.17.1`; zero `skrifa` conflict (avoids `vello_cpu/std` and `kurbo/std` while `skrifa` stays `0.49.0`); rasterizes SIMD sparse-strips into cached GPU atlas tiles (Tier 2/1) or CPU targets (Tier 0), with `svgtypes` path parsing for 2.5D/3D vector meshes. |
| 2.5D/3D math | `glam = 0.34.1` (`std`, `bytemuck`) | Zero extra transitive deps. |
| Sandboxed theme modules | `wasmi = 1.1.0` (`default-features = false`, `features = ["std"]`) | Pure Rust interpreter; deterministic fuel and memory limits. |
| Shared memory & FD passing | `rustix`, `bytemuck` | Pinned; zero new crates. |

Workspace crate boundaries preserve SeedDesk's one-way package rules (`tests/vm/test_desktop_package.py`, `tests/vm/test_mutator_package.py`):

- **`crates/seeddesk-scene`** (hardware-free shared library): retained scene tree, binary `SceneRing` delta codec, animation evaluator (keyframes, easings, springs, live pointer/time/window bindings), `shown_text` metadata carriers, and AT-SPI control identity carriers. Theme Bundle 2.0 descriptors (`ThemeBundleSpec`) live with the theme format in `crates/seeddesk-appearance`. Extends (rather than duplicates) `crates/seeddesk-core/src/scene.rs` and `scene_primitives.rs`.
- **`crates/seeddesk-render`** (tiered renderer library): `naga`-IR WGSL validator and static cost estimator, background shader/pipeline compiler and on-disk pipeline cache, instanced 2D SDF + glyph-atlas renderer (evolving `crates/seeddesk-mutator-paint/src/gpu/canvas.wgsl`), picture-tile cache, `vello`/`vello_cpu` vector pass, 2.5D/3D mesh/lighting/ping-pong pass graph, automatic quality ladder, RGBA16F linear SDR color pipeline, GPU-swatch readability evaluator, untrusted asset decode budgets, `wasmi` Theme Bundle sandbox, and Theme Bundle loader and atomic switcher.
- **`crates/seeddesk-renderer`** (hot-reloadable daemon executable): packaged in the replaceable generation bundle beside `seeddesk-desktop` (`{applications, seeddesk-desktop, seeddesk-renderer}`). Owns the session's single shared GPU context, serves the Broker <-> Renderer protocol, and runs without DRM master, libseat, or Wayland client FDs.
## 3. Broker <-> Render Daemon contract

### 3.1 Split ownership and hot reload

- **Stable broker (`seeddesk`) owns:** libseat DRM master, KMS modeset and atomic planes, `sdr_baseline.rs`, direct scanout bypass (including VRR and `ALLOW_TEARING`), hardware cursor plane (applying output 3x3 + 1D LUT on CPU to the 64-256 px cursor bitmap on change so pointer motion never forces full-frame repaints), `wl_display` and Wayland clients, `zwp_linux_dmabuf_v1` and `wp_linux_drm_syncobj_manager_v1` globals, `seeddesk-input`, `ScenePlane::Exclusive` lock isolation, `generation_bundle` lifecycle, and its own GLES renderer for every frame the daemon does not draw.
- **Broker-allocated output swapchain BOs:** On modeset, the broker intersects the CRTC primary plane's scanout formats with the daemon's renderable `importable_formats`, allocates 3 scanout-compatible GBM BOs (`GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING`, trying optimal scanout modifiers first and falling back to `DRM_FORMAT_MOD_LINEAR` when foreign multi-GPU import requires it or no optimal modifier matches), pre-creates DRM FBs, and exports their DMA-BUF FDs once to `seeddesk-renderer`, which imports them as `RENDER_ATTACHMENT`. This avoids driver-specific Vulkan scanout-modifier export pitfalls on NVIDIA and multi-GPU PRIME.
- **Client DMA-BUF import and explicit sync:**
  - **Vulkan (Tier 2) import:** Daemon enables `VK_KHR_external_semaphore_fd`, `VK_EXT_queue_family_foreign`, and `VK_EXT_physical_device_drm` via `wgpu_hal::vulkan::Adapter::open_with_callback`. Buffers in the 7 mapped RGB formats (`PROBED_DRM_FOURCCS`) import via raw `ash` (`VkImageDrmFormatModifierExplicitCreateInfoEXT`), including single-buffer multi-plane layouts (AMD DCC, Intel CCS), wrapped with `wgpu_hal::vulkan::Device::texture_from_raw` and explicit `VK_QUEUE_FAMILY_FOREIGN_EXT` ownership barriers via `CommandEncoder::as_hal_mut`.
  - **Cross-process sync & protocol v2:** Fence currency is Linux `sync_file` FDs. Broker holds a client commit on its explicit `drm_syncobj` acquire point or DMA-BUF kernel implicit read fence where provided (`hold_commit` in Wayland core); drivers lacking implicit fences or failing implicit wait setup fail open without a completion guarantee. Broker never renders into a slot KMS displays or queues (`TrackedOutput::next_free_slot`). `SubmitFrame` therefore carries no acquire/release fences and the daemon refuses frames with descriptors; protocol major 2 dropped fence fields and major 1 renderers are refused on first message. Completed frames export `sync_file` via `add_signal_semaphore` straight into KMS atomic commit `IN_FENCE_FD`. Displays unable to accept `IN_FENCE_FD` (legacy KMS, no `DRM_CAP_SYNCOBJ`) never scan out daemon frames (otherwise the broker would have to wait on its own thread).
  - **`zwp_linux_dmabuf_v1` feedback & refusal memory:** Global advertises everything the broker's EGL renderer imports (superset of daemon formats). Default feedback's first tranche is the subset the daemon also imports for sampling (`importable_formats` with `sampleable`) so clients following feedback return buffers both can draw; daemon takeover updates feedback on the same global (`set_default_feedback`), never a new global. Broker refuses without round trip any client DMA-BUF excluded by daemon `importable_formats` (`daemon_refuses_client_dmabuf`, mirroring `check_advertised_modifier`). Refused buffers are remembered per daemon (for DMA-BUF: by surface, size, and format, shared across the client's swapchain) and not re-offered on later commits; every display showing them uses the broker renderer while other displays stay on the daemon.
  - **Xwayland `zwp_linux_dmabuf_v1`:** X servers see a dedicated `zwp_linux_dmabuf_v1` global whose feedback lists only daemon-importable layouts for each format the daemon imports in any (`x_server_dmabuf_feedback`). Because DRI3 passes one layout list and Xwayland merges tranches per device and flag set (losing preference order so drivers pick NVIDIA compressed layouts Vulkan excludes), restricting feedback keeps X buffers importable at the cost of X compression on such devices. Formats the daemon imports in no layout keep all layouts, and the implicit layout stays. The global still accepts every broker-importable format (for pre-existing allocations), and already-shown X windows get restated feedback so Xwayland reallocates them.
  - **Format & refusal bounds:** `MemfdShm` buffers specify their `wl_shm` DRM fourcc (`ARGB8888`/`XRGB8888` sit blue-first; an `X` format's 4th byte is padding); omitted fourcc defaults to `ARGB8888`, unreadable fourcc is refused. Tier 2 keeps byte order (§3.3); Tier 1/0 swizzle and fill alpha into RGBA8. On Tier 2, SHM buffers exceeding the device texture limit are refused and broker-drawn. Client DMA-BUFs are refused (broker-drawn) if: larger than device texture limit or layout max extent; layout unconfirmed importable by device image-format query; planes span >1 buffer; linear row pitch < row width; or planes reach past buffer end.
  - **SHM upload pool (`ShmUploadPool`):** Broker copies each `wl_shm` commit into a surface upload memfd (at most `MAX_SHM_UPLOAD_SLOTS`, usually 2). Because the GPU may read a memfd in place arbitrarily many commits behind (so no fixed count alone is safe), `ClientBufferStatus` reports earlier buffers still read by GPU (`reading`); broker rewrites a memfd only once a later registration answer for that surface (staged candidate included) omits it. If all memfds are still read, a new one replaces the oldest so copies never wait or overwrite. Pools drop on daemon takeover (new daemon's answers say nothing about the old GPU). Daemon allows in-place GPU reads only for brokers at `RENDERER_SHM_READING_MINOR`. Every broker-side copy of a shared-memory picture—upload memfds (`sync_client_buffers`), Smithay's cached GLES texture (`forget_shm_texture_cache`), and colour-managed renderer's cached decode (`ManagedRenderer::enter`)—drops when the picture is removed, replaced by another buffer kind, or destroyed (not only on surface drop); any new per-surface copy must do the same.
  - **Incremental SHM damage (`PixelRegion`, `ClientShmDamage`):** Only changed pixels copy (`PixelRegion`: <= `MAX_PIXEL_RECTS` disjoint rects, joined rather than dropped past limit). Commit damage in buffer pixels (`ClientShmDamage`, from Smithay's `damage_since`) accumulates into what every upload memfd misses; the written memfd copies its missing set and then holds the whole commit. Full-buffer copy applies on: new/replaced memfd, changed size/stride/format, different `wl_surface`, history not reaching back, rotated buffer, non-integer logical pixel size, X server measured in device pixels, or changed buffer naming no damage.
  - **`RegisterClientBuffer` (minor 7) damage rects:** Names damage rects and the base buffer ID they count from (last buffer active daemon accepted); each commit keeps its own buffer ID for `reading` bookkeeping. Daemon takes the whole buffer if holding another buffer for that surface (after refusal, lost commit, release, or divergent candidate replay), on an earlier minor, when broker names none, or on replays (replays name none). Ignoring rects is always safe because the memfd holds the full buffer.
  - **Non-DMA-BUF fallback:** `HeadlessSession` (no `/dev/dri`), software Vulkan (`lavapipe`, lacking `VK_EXT_image_drm_format_modifier` and `VK_KHR_external_semaphore_fd`), and Tier 0 software mode use the exact same protocol over bounded `MemfdShm` backing slots.
- **Warmup-before-swap hot reload & crash isolation:**
  - Candidate `seeddesk-renderer` completes `RendererHello -> RendererReady`, passes the FP16 linear storage/blending probe (`tolerance = 0.004`) when source color management is active, imports active swapchains and live client buffers, and warms theme pipelines before atomic vblank frame-routing switch and `DrainAndExit` to the old daemon.
  - Every start, respawn, and candidate warmup runs off-loop (`daemon_warmup.rs`) from an owned state copy; concurrent loop changes replay in a further round before takeover. Generation reloads commit only once candidate warmup finishes (`daemon_reload.rs`). Reloads arriving during start/respawn or an earlier warmup are never refused; their candidate warms once that warmup ends.
  - At commit, a warm candidate swaps in whether or not the device's daemon is running; a device left without one moves its daemon to the new renderer. Only a candidate that failed warmup or a staged candidate abandoned since refuses the reload.
  - Staged candidates take every post-warmup broker change (swapchains, colours, viewports, client buffers, theme bundles) via `fan_out_to_candidate` after the active daemon: once the active daemon accepts it, or unconditionally for broker-retained changes (theme bundle, drop, release, removal). Active daemon alone decides what the broker retains; candidates never alter it. A staged candidate unable to take a change stops and records failure (refusing the reload like warmup failure), cleared if that reload aborts or a later reload does not ask that device for a candidate.
  - An abandoned candidate whose reload commit already relied on it (sorted staged or released awaiting vblank) cannot refuse; like a device left without a warm candidate by a committed reload, its daemon is replaced before the next frame by the new renderer warmed off-loop (like a respawn) while the broker draws all displays. Its host stays (preserving displayed swapchain slots and loop frame wake) and keeps the move until served across later reload starts/aborts. The move preserves start policy: missing or unstartable new renderers are given up for that device until a later generation brings another (like a failed first start), never retried on the respawn budget, and blame no theme. Cleanly refused client buffers are remembered as during warmup and fall back to broker rendering on affected displays once the candidate takes over.
  - Crash or watchdog timeout preserves Wayland clients while GPU/KMS stay healthy: after the bounded watchdog delay, the failed frame and subsequent frames until replacement warmup complete render on the broker's renderer; on `ScenePlane::Exclusive`, the broker draws the lock screen itself so no normal-plane pixel shows. Shared GPU hangs, TDR resets, or VRAM exhaustion can still disrupt clients and broker GLES fallback. Last-known-good daemon respawns at most `MAX_CONSECUTIVE_RESPAWNS` times within `RESPAWN_COOLDOWN`; past that the broker keeps drawing and retries once cooldown elapses.
- **Watchdogs:**
  - Every daemon-answer wait arms a named `clock::Watchdog` once the request is sent; expiry is read on that watchdog's clock, never decided by a kernel wait's timeout. `SeqpacketEndpoint::recv_event` takes `seeddesk_wait::Bound`; the kernel clock is private to `clock.rs`, reaching `clock::with_kernel_deadlines` callers only as the single syscall's deadline argument, with only that helper treating syscall timeouts as "look again". The caller's `wait` closure must return the syscall result unchanged and must not keep or return the deadline (review-enforced, not types; `wait_explicit_acquire` is the sole caller).
  - Send itself waits <= 5 s for full-socket space (`renderer_protocol.send`), excluded from the answer bound:
    - `broker.render_daemon_loop_frame` — 250 ms (`DAEMON_FRAME_WATCHDOG`): per-answer loop waits during frame draw on active daemon and staged candidate (`SubmitFrame`, `SubmitCapture`, `SceneRing` sync, client buffer registration).
    - `broker.render_daemon_loop_request` — 2 s (`DAEMON_REQUEST_WATCHDOG`): loop requests creating daemon resources (output swapchain, desktop raster upload; creating 3 GPU slots or uploading a 4K raster can outlast a frame on software/loaded devices, and failing it would repeat on every respawn's first request; raster uploads occur during frame preparation).
    - `broker.render_daemon_warmup_thread` — 10 s/answer (`DAEMON_WARMUP_WATCHDOG`): off-loop warmup `RendererHello`, replay, and final `Ping` (cold driver stack load + FP16 probe can take seconds under load; blocks no loop, only delays waiting reload commit up to 10 s/answer on a hung candidate).
  - Frame waits run serially (`submit_retained_scene_frame` in `outputs.rs`, syncing colours, rasters, theme): <= 2 s per raster upload (active daemon), <= 250 ms per client buffer on active daemon + staged candidate, <= 250 ms each for `SceneRing` sync and `SubmitFrame`, plus <= 5 s per full-socket send. Long waits occur only while unresponsive: the first timeout fails the daemon (as does any path unable to reach the active daemon) and stops subsequent requests to it.
  - Under the harness, watchdogs are disabled so loaded machines never fail answering daemons; watchdog tests opt into mocked time and have the mock daemon advance the clock past the limit.

### 3.2 Transport and message set

- **Control + FD channel:** Pre-connected non-blocking `AF_UNIX` `SOCK_SEQPACKET` (`MSG_CMSG_CLOEXEC`, payload <= 256 KiB, <= 32 FDs/message). Header: `{ magic: u32, proto_major: u16, proto_minor: u16, msg_type: u16, flags: u16, seq: u64, payload_len: u32 }`.
- **Scene payload ring (`SceneRing`):** Sealed 4 MiB `memfd` ring carrying retained scene deltas, evaluated tracks, damage rects, meshes, and color LUT blobs referenced by `(offset, len)` slices in `SubmitFrame`. Broker tracks potentially unread slices per message and places new slices only over read bytes; in-order daemon handling means any answer retires prior slices. When unread slices fill the ring, broker waits for one bounded `Ping`/`Pong` rather than overwriting. Daemon refuses a colour message whose table fails to decode and keeps the previous transform.
- **Core message groups:**
  1. `RendererHello` / `RendererReady` (backend, transport, device identity, `fp16_linear_verified`, importable `fourcc`/modifier table).
  2. `ConfigureOutputSwapchain` / `OutputSwapchainReady`, `SetOutputColor`, `SetSourceColorDescription` / `DropSourceColorDescription`.
  3. `RegisterClientBuffer` / `ClientBufferStatus` / `ReleaseClientBuffer`.
  4. `SubmitFrame` (target present time, swapchain slot, slot on screen, `ScenePlane`, ring slice, optional `particles_ring_slice` from protocol minor 13 carrying per-output broker-simulated particles; no fences, §3.1) / `FrameReady` (status, damage rects, `render_done_sync_fd`, pass timings).
  5. `SubmitCapture` / `CaptureReady` (canonical SDR sRGB before output LUT; from minor 12 (`RENDERER_CAPTURE_COMPOSITED_MINOR`), `composite_desktop: true` composites live `Normal` surfaces—bracketing Vulkan client DMA-BUFs with `VK_QUEUE_FAMILY_FOREIGN_EXT` barriers—output viewport/scale, desktop living background and static Theme Bundle 2.0 materials/accents, backdrop blurs, and sanitized theme module decorations while still omitting `Exclusive`, auth/credential sheets, magnification, screen post-processing, `PingPongSim` trails, `WaveField` simulations, and particles).
  6. `Ping` / `Pong`, `DrainAndExit`.

### 3.3 One GPU device and zero-copy paths

Implemented in `crates/seeddesk-renderer`:

- **Shared device and queue:** `VulkanDmaBufContext` (`dmabuf_vulkan.rs`) opens Vulkan with DMA-BUF and `sync_file` extensions via `open_with_callback`, handing shared `Arc<wgpu::Device>` / `Arc<wgpu::Queue>` (`shared_device`, `shared_queue`) to `SceneRenderer::with_shared_vulkan` so scene rendering, imports, and presents share one GPU context. If the broker did not request `DmaBufSyncFile` or the probe cannot provide it, the context drops and the renderer keeps the same device/queue using `MemfdShm`.
- **Zero-copy present:** `present_to_dmabuf_slot` records scene passes directly into the imported swapchain slot view on the shared device (no readback, CPU swizzle, or staging copy), bracketed by foreign-queue acquire/release barriers for the slot and all client images. Submission waits on nothing (§3.1), signals one semaphore, and exports it as `render_done_sync_fd` without blocking on the device.
- **Unchanged frames present nothing:** `SubmitFrame` names the on-screen slot (`shown_slot`, protocol minor 6) when the broker would flip it again for an unchanged frame: last flip was a daemon frame, none is queued, and no broker frame, VT switch, modeset, or abandoned commit occurred since (`reshows_displayed`, `RenderDaemonHost::submit_frame`). Each render-target drawing gets a `DrawingId` tracked per GPU slot (`OutputState::slot_drawings`), cleared on new swapchain, output colour change, or failed present. `handle_submit_frame` plans first (`SceneRenderer::plan_gpu_frame`); when `unchanged_drawing`, no theme/module keeps the display drawing, no client pixels uploaded, and `shown_slot` holds that drawing, it answers `ReusedIdle` with that slot (no present, semaphore, or fence) and the broker flips it with the updated pointer position. Otherwise it presents into the requested slot (including omitted `shown_slot`, older broker, or slot drawn by another daemon). Earlier-minor daemons ignore `shown_slot`; the broker accepts `shown_slot` only with `ReusedIdle` and no fence. Captures draw under their own render target and never touch a slot.
- **Zero-copy client sampling:** `RegisterClientBuffer` with DMA-BUF planes imports via `import_dmabuf_texture` and registers via `SceneRenderer::register_external_gpu_texture` (`ClientBufferResource::DmaBuf`). `collect_client_dmabuf_images` gathers all such images referenced by frame `ExternalSurface` and `MaterialPass` inputs for barriers.
- **Shared-memory client pixels (Tier 2):** `ShmUploads` (`shm_upload.rs`) owns one texture per surface (`Bgra8Unorm` or `Rgba8Unorm` matching byte order), registered as `ClientBufferResource::UploadedShm` and kept across commits while size and format hold. Memfds map and (where supported) import once, cached per surface by device and inode; each commit adds its damage to the texture's missing set, and the first frame or capture showing the surface copies missing regions from the newest memfd (`flush_shm_uploads`), clearing what it missed. First buffer, size/stride/format change, or damage counted from a buffer the surface does not hold marks the whole texture missing; failed in-place copies fall back to staging, and uncopied regions stay missing. `HostMemoryImporter` (`host_memory.rs`) imports mappings via `VK_EXT_external_memory_host` for `vkCmdCopyBufferToImage` (one region per rect); without the extension, on incompatible alignment/memory type, or for rows starting mid-pixel, `queue.write_texture` stages the same bytes. The texture is created below `wgpu` (preventing `wgpu` from clearing it before first draw after raw copy), with `transition_resources` keeping layout tracking true. For padding-4th-byte formats, an alpha-only pass over the same rects follows (`wgpu` has no view reading alpha as 1, and `SurfaceAlpha` resets every frame via `apply_source_alpha`). An imported buffer holds its mapping; once `wgpu` frees it after no submission reads it, Vulkan buffer, imported memory, and mapping drop in that order. A surface's last release, resize, or format change frees everything it held.

### 3.4 One pixel convention on every tier

- **Straight-alpha output:** All tiers return encoded sRGB RGBA8 with straight alpha (`RenderedFrame` and every present into a caller's GPU target). Tier 0 stores straight alpha; GPU working targets hold premultiplied colour and `PRESENT_WGSL` unpremultiplies on Tier 2 and Tier 1.
- **External surface alpha:** `register_external_surface`, `register_external_surface_shared`, and `register_external_gpu_texture` take a `SurfaceAlpha`. Wayland client buffers (SHM or DMA-BUF) register premultiplied (per protocol). Before each frame, `apply_source_alpha` (`server.rs`) reads a client buffer straight when its `ExternalSurface` names a colour description with `premultiplied == false`, and premultiplied otherwise. Every tier honors this (quad shaders, window/deform effects via `EffectUniforms::flags.z` marking premultiplied sources).
- **Custom material inputs:** Custom `MaterialPass` reads every input as straight-alpha encoded sRGB RGBA8 on every tier and in FP16 mode (matching its own target). Tier 2 and Tier 1 draw `Backdrop` (working target: premultiplied, linear in FP16) and premultiplied `Surface` through the present program with no output transform into an RGBA8 temporary (`straight_encoded_input`); Tier 0 reads straight backdrop directly and unpremultiplies premultiplied surfaces (`straight_texels`). `Resource` and `PingPong` already match. Enforced by `tier_parity_tests.rs` (with translucent inputs) and documented in `THEMING.md`.
- **Output colour transform across tiers:** `OutputColorTransform`'s primaries matrix, per-channel encode LUTs (one `R32Float` row per channel), and opacity apply in the present pass identically to Tier 0's `encode_linear_premul` in encoded and linear modes. Tier 1 always blends in encoded sRGB and reports no FP16 linear support. `tier_parity_tests.rs` holds Tier 1 and Tier 2 to Tier 0.
- **Translucent groups draw as one layer:**
  - `SceneTree::evaluate` folds group opacity into each leaf's `effective_opacity` and records every visible group with leaves whose own opacity < 1 in `EvaluatedScene::groups` (leaf span `nodes[first..end]`, own opacity this frame animated or not, and `effective_opacity` = own times enclosing groups).
  - `group_layers::isolates` selects isolated groups across all tiers: translucent, non-invisible, >1 leaf other than control anchors, containing no `BackdropBlur`, `MaterialPass`, `ExternalSurface`, or Deform-bent window (whose unready-pipeline stand-in is `ExternalSurface`).
  - Isolated leaves render into an offscreen layer covering their visual bounds at `leaf.effective_opacity / group.effective_opacity`; the layer composites at `group.effective_opacity / enclosing_layer.effective_opacity` (or as-is when unenclosed). Overlapping children never show through each other and each group's opacity applies once, even under a non-isolated translucent group; other groups keep opacity folded into leaves.
  - Tier 0 does this in its tree walk (per-layer opacity divisor); picture tile keys include that divisor and enclosing groups so isolated tiles are never served where drawn straight.
  - `DamageTracker` damages every leaf of a translucent group (before and after) when it appears, disappears, changes opacity, or changes its leaves or their kinds. Collected damage caps at 64 rects (`MAX_RAW_DAMAGE_RECTS`, collapsing to their bounding rect past that); propagation to `NodeKind::reads_backdrop` or damaged ping-pong chains caps at 16 rounds (`MAX_BACKDROP_ROUNDS`, collapsing to the full viewport past that), keeping the damage pass linear.
  - Tier 2 and Tier 1 walk nodes with `group_layers::GroupLayers` for per-leaf opacity inside open layers, using one viewport-sized scratch target per open layer (~33 MB at 3840x2160 RGBA8, 2x in FP16). Tier 1 attaches depth only when a layer holds a mesh and clears only the layer rect; Tier 2 clears the full target via render-pass load op (writing without shading; rect-sized targets would need screen-transform offsets in every pipeline).
  - Animated group-opacity fades isolate identically to static groups at the same opacity (Original shell fades: notifications, launch placeholders), and Mutator windows' static translucent box groups isolate on Tier 1 and Tier 2 matching Tier 0 and Mutator's own painter. Original's pixel-exact style gallery uses desktop and Mutator painters rather than `seeddesk-render`; `tier_parity_tests.rs` verifies static, animated, nested, under-straight, and layer<->straight parity, and `pass3d/tests.rs` covers meshes inside layers.
- **Damage and picture tiles:** Tier 0 merges damage rects after rounding out to whole pixels so each pixel is drawn and colour-transformed once. `TileCache::get_placed` serves picture tiles only at their rasterized origin and clipped size so differently sized outputs never share a truncated tile.
- **GPU pipelines ahead of use (`pipeline_builder.rs`):**
  - Default `PipelinePreparation::Background`: Tier 2 builds effect, mesh, and custom material pipelines on `seeddesk-pipeline-build` using the shared device; Tier 1 compiles/links programs there in a shared-object EGL context. Built-in pipelines queue at backend start, custom materials at registration, and present pipelines for every swapchain format at startup.
  - Frames encountering a building or failed pipeline skip that pass; an unready/failed window effect or bend stands in as the plain window (`effects::plain_window_stand_in`, applied in `SceneRenderer::stand_in_unready_windows`) so missing pipelines drop effects, never windows (screen effects, living backgrounds, particles, custom materials only decorate and are omitted). Such frames report `waits_for_pipelines` and redraw in full once ready.
  - With a `PipelineWaker` (`SceneRenderer::set_pipeline_waker`), the build thread invokes it once per omitted pipeline on completion and the frame omits `has_active_animations`; without one, `has_active_animations` stays set so frames keep coming. The daemon's waker writes an eventfd passed as `RendererReady`'s sole FD when hello minor >= `RENDERER_FRAME_WAKE_MINOR`. Broker watches each host's `FrameWakeRelay` (`daemon_host.rs`, an epoll set spanning respawns and hot reloads) and damages that daemon's displays on wake (`Runtime::render_daemon_woke`). Waiting client scenes stay dirty until drawn complete.
  - Userspace compilation runs on the background worker (except unexpected present-format or broker GLES fallback paths), though GPU drivers may still compile backend variants lazily on first draw. Daemon build thread runs at `SCHED_OTHER`, `nice = +10` (`RendererServerConfig::for_daemon`). `PipelinePreparation::OnFirstUse` builds inline for tests and offline whole-frame comparisons.
- **Tier 1 resources:** Keeps a GL copy per CPU external surface until its generation advances (updating same-size pixels in place) and reuses scratch targets (blurs, backdrop copies, material passes, group layers) across frames. Frames lend ping-pong simulations and the target out of the backend and return them on every path including mid-frame failure (no simulation restarts, no leaked layer targets); failed custom passes return converted inputs. Ping-pong targets released while the context cannot be made current are logged and deleted next time it can. All Tier 1 backends in a process share one EGL display; only the last backend terminates it.

### 3.5 Choosing the render mode

Developer switch without changing the broker environment: one word in `$XDG_CONFIG_HOME/seeddesk/render-mode`. Because the broker starts with a cleared environment and `HOME` set, on a SeedDesk desktop this is `~/.config/seeddesk/render-mode`, beside `graphics.json` (`src/compositor/hardware/gpu.rs`).

| Word | Render daemon |
| --- | --- |
| `auto` | Walks `RenderTier::LADDER` (Vulkan, GLES, CPU), same as no file. |
| `vulkan`, `gles`, `cpu` | Forces exact Tier 2, Tier 1, or Tier 0; inability to start fails daemon start. |
| `broker` | None runs; broker's GLES path draws every frame. |

- **Reading:** `rendering/render_mode.rs` reads <= 64 bytes, trims whitespace, ignores case; missing or empty = `auto`. Only regular files (including symlinks to regular files) are accepted: opened with `O_NONBLOCK`, rejecting FIFOs/devices so the broker thread never blocks. Unreadable or unrecognized files fall back to `auto` and log `render_mode_unreadable` with the reason. `RenderModeState` (`hardware/render_mode.rs`) reads at startup and logs `render_mode` (`mode`, `path`); the headless harness never reads it and runs `auto`.
- **Every start uses it:** `RenderDaemonConfig::forced_tier` flows into every launch (first start, respawn, hot-reload candidate, restart via `launch_and_greet`); `SubprocessDaemonLauncher` passes `RENDER_TIER_FLAG` (`--seeddesk-render-tier vulkan|gles|cpu`, words from `RendererBackendKind::word`). The renderer sets `RendererServerConfig::forced_tier` and `initialize_renderer` opens only that tier (`RendererHello` fails instead of stepping down). Failed first start detaches the host until mode changes or a generation brings another renderer (`render_daemon_start_failed` with `render_mode`); failed restart (including mode change) gives up similarly while keeping the host (`render_daemon_restart_failed` naming the renderer; the preceding `render_mode` record names the mode). Later crashes of a running daemon respawn in the same tier. Renderers older than the flag refuse it the same way and the broker draws. While source colour management is active, daemons must pass the FP16 linear probe, which Tier 1 never does, so `gles` cannot start then.
- **Live changes without Restart SeedDesk:**
  - `RenderModeWatch` watches the file's directory and parent config directory for entries only (`Changes::watch_entries_key`), and whatever occupies the file path for write+close (`Changes::watch_writes_key`, re-made on entry change) via `seeddesk_wait::Changes` as one calloop source without polling. Sibling files (`graphics.json`) and files above wake the broker only on create/move/remove, never on writes.
  - Changes trigger on write+close, move in/out, remove (`Change::settled`, `removed`), or create when something exists in place at read time (`created`, covering `ln new render-mode && rm new`; `ln -sf` renames a new link over the file). Initial truncation in `echo word > render-mode` is not read as empty; creating a file where none existed may read empty once (`auto`, matching missing) then re-read on close. Writing via another hard link counts; writing a symlink's target does not (the symlink itself is watched—replace the link or write `render-mode` as a regular file). Backup-rename editors (rename old away, write new) pass through `auto` (one extra restart) before settling on the written mode.
  - The broker creates the config subdir at startup if missing; if moved or removed, its watch is removed (`MOVE_SELF` would otherwise keep tracking the moved dir) without recreating it, and the parent watch re-attaches when it reappears. This reaches one level up only: moving `$XDG_CONFIG_HOME` itself or retargeting a symlinked config dir takes effect on next Restart SeedDesk.
  - On change, `RenderModeState::follow_file` rereads; if the mode changed, each device host runs `RenderDaemonHost::apply_render_mode`: daemon modes restart as `restart_on` (`render_daemon_restarting_for_render_mode`); `broker` suspends the host (killing daemons as on failure, `render_daemon_stopped_for_render_mode`, suppressing start/respawn/candidate/restart while suspended). The host stays so displayed swapchain slots hold until broker frames replace them and clients remain intact. Old-mode candidates are given up; their reload moves the device to the new renderer at commit in the new mode. Previously failed-to-start devices retry. If watch setup fails (`render_mode_unwatched`), changes apply on next Restart SeedDesk.
- **Untested KMS wiring:** Because the headless harness has no graphics device, KMS runtime wiring is untested beyond called helpers: `Runtime::daemon_presentation` choosing scanout vs upload, `try_daemon_upload`, dropping the texture on leaving upload, and `watch_render_mode`'s calloop source. Decision logic (`shows_memfd_frames`, `upload_daemon_frame`, `RenderModeWatch`, `RenderModeState::follow_file`, daemon host) is tested directly.
- **Seeing active mode:** `journalctl -t seeddesk -b -o cat | grep '"event":"render_'` (identifier `seeddesk`). Newest `render_mode` gives the mode; `render_daemon_started` gives `render_mode`, `backend` (`Vulkan`, `Gles3`, or `Cpu`), `transport`, and `device_identity` per daemon.
- **What reaches the screen:**
  - `Runtime::daemon_presentation` decides per display and frame:
    - `DaemonPresentation::Scanout`: DMA-BUF swapchain with KMS FBs (Tier 2 with `VK_EXT_image_drm_format_modifier` and `VK_KHR_external_semaphore_fd` only).
    - `DaemonPresentation::Upload` (`rendering/daemon_upload.rs`): `MemfdShm` swapchain (Tier 1, Tier 0, Tier 2 lacking those extensions, or failed DMA-BUF alloc/import) when render mode forces a tier; in `auto`, the broker draws such displays. Because these daemons answer `SubmitFrame` only after CPU render or Tier 1 readback while the broker loop waits up to `DAEMON_FRAME_WATCHDOG`, making upload default requires moving submission off the loop first.
  - Upload copies the frame's slot into one persistent GLES texture per display and draws it with `rendering::pointer_elements` via Smithay's DRM compositor. The first frame of a run—new swapchain generation, another daemon (`RenderDaemonHost::daemon_serial`), or plane switch (daemon keeps `Normal` and `Exclusive` frames/damage apart, so the first desktop frame after lock screen or credential sheet copies whole even when reused)—copies whole; later frames copy only whole-row bands covering `FrameReady` damage (`damaged_rows`), unchanged frames copy nothing, and texture damage names those rows so only they repaint. Daemon frames already hold screen effects and the output colour transform (neither re-applied).
  - Upload needs none of scanout's KMS conditions (cursor plane, atomic commits, `IN_FENCE_FD`) and shares all content conditions (retained scene, no held desktop or broker notice, no zoom/mirror/rotation, no broker-only window); colour-managed sessions stay on the broker path (copy holds encoded sRGB).
  - Developer-mode broker-thread costs: `update_memory` uploads each band after waiting for the GPU to finish reading the texture's previous frame; full-damage 4K copies ~33 MB (`measure_daemon_frame_upload_at_4k`); sequential per-display waits allow N displays to block up to N * 250 ms before failing a stalled daemon. The larger zero-copy follow-up is Tier 1 rendering directly into imported DMA-BUF swapchain slots and signalling an EGL native fence as `render_done_sync_fd`.
  - Visual distinction across modes: daemon-only Theme Bundle elements (Sci-Fi or Conversation Pit corner emblem, 2.5D mesh plinth, WGSL materials) disappear in `broker` mode.

### 3.6 Why the broker draws a display

Every broker-drawn frame records a `BrokerFrameReason` (`seeddesk-core`'s `performance.rs`); surface reasons attach `SurfaceFacts` (`hardware/broker_frames.rs`): X11 or Wayland, launch application ID, buffer kind, format, layout, planes, size, scale, transform, and refusal—never titles or text. Info-level journal events log per-output drawer transitions (`render_daemon_kms_scanout_left` when leaving the daemon, `render_daemon_kms_scanout_away` when the reason changes or the daemon never drew it, `render_daemon_kms_scanout_active`), each naming the output; window resizes alone are not changes. Each display writes at most 8 lines/minute; `unlogged_changes` counts suppressed changes, and any unreported state emits once the minute passes. Frame counts appear in the minute record (`PERFORMANCE.md`).

At 144 Hz, 4K costs the broker renderer ~10 ms/frame against a 6.9 ms period, so persistent reasons miss frames. Window bend/effect programs, magnification, rotation, mirroring, and fitted pictures remain broker-only reasons. A client cursor denser or coarser than its display is resampled for the cursor plane and is not a reason.
## 4. Always-busy host pacing and scheduler protection

Chat agents and gate drivers run in `seeddesk-background-work.service` (`CPUWeight=idle`, `IOWeight=10`, excluded from 25% of foreground physical LLC cores). Two non-root controls target 144+ Hz frame pacing under heavy build load (best-effort, not hard real-time: userspace cannot govern GPU queues, VRAM/memory reclaim, or kernel/driver latency; `rtkit` degrades to `SCHED_OTHER` if unavailable or after `SIGXCPU` demotion; synchronous broker watchdogs/uploads remain):

1. **Per-CRTC Just-in-Time (JIT) vblank latching:** Instead of eager `N+1` submission inside `DrmEvent::VBlank`, each fixed-refresh output arms a per-CRTC `CLOCK_MONOTONIC` timer at `T_latch = T_next_vblank - T_frame_budget` (adaptive EWMA + P99 margin, clamped to `[1.5 ms, 0.8 * refresh_period]`, `+1 ms` on missed vblanks). VRR, `ALLOW_TEARING`, and outputs whose unclamped budget reaches `0.8 * refresh_period` submit immediately on damage (full refresh; latching resumes once the 32-frame window and missed-vblank bump need less). When an empty frame queues no flip on a phase-locked fixed-refresh output, idle frame-callback wake-up arms for the next predicted refresh (when a flip would answer waiting clients), falling back to the mode's refresh period under VRR, tearing, or before phase lock.
2. **Non-root `rtkit` realtime priority for the three frame-critical threads:** Set `RLIMIT_RTTIME` hard = `min(200_000 us, rtkit.RTTimeUSecMax)`, soft = half (`rtkit` checks hard only). A runaway loop hits soft first: the `SIGXCPU` handler sleeps once while still realtime (kernel zeroes a thread's count only on realtime wake), returns all promoted threads to `SCHED_OTHER`, resets the soft limit (raised past hard by the kernel) to half of hard, and the main loop logs `thread_realtime_demoted`; hard-limit `SIGKILL` stays as backstop if demotion fails. Off-loop, the broker retries restoration ≤ 5 times per lifetime (`RealtimeRestoration`: 5 s after demotion, 3× backoff each time); threads are promoted only while blocked and count as restored once blocked as realtime. Demoted renderers stay at normal priority until restart. Held-desktop readbacks and GLES redraws are each separated by a loop-thread sleep (`hardware/realtime_rest.rs`) so screenshots stay inside the limit. At startup, request `SCHED_RR | SCHED_RESET_ON_FORK` via `org.freedesktop.RealtimeKit1`:
   - `seeddesk-input`: `min(10, MaxRealtimePriority)`
   - Broker KMS/vblank loop: `min(8, MaxRealtimePriority)`
   - `seeddesk-renderer` frame-submit thread only: `min(6, MaxRealtimePriority)`
   - Shader/pipeline compilation workers stay `SCHED_OTHER`, `nice = +10`; without `rtkit-daemon`, fall back to `seeddesk-privileged-priority` (`nice = -10`).

## 5. Retained scene graph and animations

- **Scene nodes:** `Group` (2D/3D transform, clip, opacity, tile-cache hint), `SdfBox` (rounded/cut corners, solid/linear/radial fill, interior border, analytical shadow/glow — unifying 4 duplicated SDF implementations), `GlyphRun` (atlas glyphs + `ShownLine` copyable-text metadata; missing glyphs counted in `TextureAtlas::missing_glyphs`), `SolidRuns` (≤ `MAX_SOLID_RUNS_PER_NODE` axis-aligned rects, each premultiplied 8-bit color, painted as square solid `SdfBox`es), `VectorPath` (SVG/Bezier paths), `Image` / `ExternalSurface` (DMA-BUF or SHM texture), `Mesh3D` (vertices, normals, roughness, dynamic lights), `MaterialPass` (validated WGSL shader + ping-pong target), `BackdropBlur`, `ControlAnchor` (stable control ID + `Source { file, line, col }` for AT-SPI).
- **The desktop's shell art:** `seeddesk-desktop`'s retained scene sends the daemon the same solids (including coverage runs) that the broker paints, coalesced into `SolidRuns` nodes with run-chosen boundaries so edits re-send only nearby nodes. Its text uses those runs; `GlyphRun` nodes carry `ShownLine` metadata only (no glyphs).
- **Engine-evaluated animations:** Numeric, color, and transform properties accept curves (keyframes, cubic Bezier, spring, loop) or live bindings (time, pointer position/velocity, window geometry, transition progress), evaluated at `target_present_ns` on each output's native refresh rate with zero generation/app round trips. Under Reduce motion, keyframe and spring tracks show settled state regardless of sender's `reduce_motion_snap`, and clock bindings do not apply (property keeps its node value and requests no frames).
- **The shader clock:** Shaders (`mp.time`, built-in effects' clock) and `LiveSource::TimeSeconds` read `seeddesk_scene::shader_clock_seconds`: monotonic time wrapped at 1 hour (`SHADER_CLOCK_PERIOD_NS`) in whole nanoseconds, then converted to `f32` seconds — exact to 0.25 ms at any uptime (vs. 7.8 ms step after a day for absolute seconds). Rates whose period divides 3600 s never jump; others jump once/hour.
- **Retained tree and buffer refusal invariants:** `SceneTree` is a strict tree (≤ 1 parent group/node, appears once in children → linear root walks); listing a node held by another group moves it; batches apply atomically via undo log (no tree copy). A refused client buffer stands per offer and per daemon: broker re-offers it only on a new client commit (same-surface/size/format DMA-BUF stays refused, §3.1) or on daemon takeover — never every frame. Standalone runs and headless style-gallery fixtures render the exact same scene tree locally via `seeddesk-render`.

## 6. Safe WGSL materials, Theme Bundles 2.0, and GPU-swatch readability

Limits for each piece are in [THEMING.md](THEMING.md#theme-bundles-20) and [ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#theme-bundles-20).

- **Bundle descriptors (`crates/seeddesk-appearance`, `theme/bundle.rs`):** `Theme.bundle: Option<ThemeBundleSpec>` (`BUNDLE_SCHEMA = 2`, alongside unchanged `FILE_SCHEMA = 1`) holds `BundleAsset` (`BundleAssetKind`: font, SVG, texture, normal/roughness map, 3D mesh, audio), `BundleMaterial` (`BundleMaterialRole`), and one `BundleWasmModule` (`WasmOriginPolicy`, `WasmDecorationLayer`s). `ThemeBundleSpec::validate` validates counts, sizes, ids, normalized relative paths, and SHA-256 digests before any file read. `WasmOriginPolicy::check_allowed` governs loading per `WasmTrustContext`. `Original` refuses bundles (file and pixels unchanged).
- **Untrusted asset budgets (`vector/budgets.rs`):** Header-only checks refuse pixel bombs, deep/scripted SVG, and oversized meshes, fonts, audio, and modules under `AssetDecodeBudgets` before decoder allocation; `BundleBudgetTracker::add_bundle_asset` checks/counts each bundle file of any kind, including planned SVG raster texture memory. Single definitions live in `seeddesk-appearance`:
  - `theme/bundle.rs`: `DEFAULT`, `STRICT_UNTRUSTED`, `MAX_MATERIAL_WGSL_BYTES`, `budgets_for_trust`, and sandbox limits (`MAX_WASM_FUEL_PER_FRAME`, `DEFAULT_WASM_FUEL_PER_FRAME`, `MAX_WASM_MEMORY_BYTES`, `WASM_PAGE_BYTES`).
  - `theme/bundle_assets.rs`: checks, tracker, SVG scan, and raster plan (`plan_svg_document`); `std` + `serde` only (no new dependencies: asset-repository apps link `seeddesk-appearance` and build `--locked` from their own lockfiles).
  - SVG path data is counted via caller's `SvgPathCommands` (renderer and installation pass `seeddesk-scene`'s `count_svg_path_commands`) against those path budgets. Refusals classify via `AssetCheckKind` (over budget, damaged, or disallowed theme content: SVG scripting, declarations, event handlers, external file links; unsupported JPEG kinds; audio lacking recorded length), reported in plain words by installation and preview with human-readable sizes, counts, and durations. `seeddesk-render` re-exports the checks under old names, adds the decoded-mesh finiteness check, and draws the planned raster (`svg_document::draw_svg_plan`).
- **Static WGSL validation via `naga` (`wgsl/`):** Theme shaders parse to `naga::Module` under `ShaderPolicy::theme_material()`: no recursion, statically bounded loops, bind groups 0–1 only, no storage buffers/textures, no atomics/compute, plus static per-pixel cost score. `ShaderQualityClass` feeds the quality ladder (`pass3d::custom_pass_shader`): passes above `QualityBudget::max_shader_class` (Ultra: `Excessive`, High: `High`, Medium: `Medium`) draw nothing; Low and Minimal run no material passes and draw none. `ShaderCompileWorker` compiles off the frame-submit thread (`seeddesk-shader-compile`) to SPIR-V (Tier 2) and GLSL ES 3.00 (Tier 1). GLSL ES compiles from a copy whose dynamic indices and texel loads `wgsl/restrict.rs` clamps in-range (`ShaderPolicy::restrict_gles_bounds`); Tier 2 compiles WGSL via `wgpu` (self-restricting). `DiskShaderCache` stores results atomically per driver fingerprint and cache key.
- **Vector and 2.5D/3D passes:** `vector/raster.rs` rasterizes scene vector paths via `vello_cpu` sparse strips into cached atlas tiles. `vector/triangulate.rs` parses SVG paths via `svgtypes` within budgets, triangulating/extruding them into meshes. `pass3d` draws `Mesh3D` with PBR-lite lighting (GGX-lite specular over Lambert diffuse, ≤ `MAX_SCENE_LIGHTS = 8`/mesh) on every tier, runs custom `MaterialPass` shaders from `CustomShaderRegistry`, and keeps persistent `PingPongPool` simulations (≤ 16 `MAX_PING_PONG_TARGETS`, ≤ 4,194,304 px each `MAX_PING_PONG_PIXELS`, shared across all displays).
- **Sandboxed WASM modules (`sandbox/`, `wasmi 1.1.0`):** `ThemeSandbox` accepts imports only from `"seeddesk_theme_v1"` (read-only frame input, visual-only emitters, no host I/O). Limits: per-call fuel (`DEFAULT_FRAME_FUEL = 500_000`, `MAX_FRAME_FUEL = 2_000_000`), linear memory ≤ `MEMORY_LIMIT_BYTES` (16 MiB), ≤ `MAX_SANDBOX_NODES = 1024` nodes/frame with IDs from `SANDBOX_NODE_ID_BASE`; trap or fuel exhaustion permanently quarantines the sandbox. Modules name only their bundle's assets/materials (`ThemeSandboxConfig::allowed_materials`, `allowed_resource_ids`; empty allows none), each material only its own simulation, and frames stay within `MAX_SANDBOX_MATERIAL_PASSES` and `SANDBOX_FRAME_FILL_OUTPUTS` of on-output area weighted by `SandboxMaterial::fill_weight = max(declared quality_cost, measured_quality_cost)` (1 per `COST_SCORE_PER_FILL` (128) points of WGSL validator `cost_score`, preventing omitted/understated declarations from underpricing expensive shaders).
  - `ThemeModuleRunner` (`sandbox/runner.rs`): one per render daemon (per GPU); runs one instance per driven output on its own clock on `seeddesk-theme-module`. Trap/fuel exhaustion in any output's instance sets `ModuleState::Quarantined` (`runner.rs`) across every display that daemon drives, dropping all instances, pending requests, and finished results (`latest` returns nothing; subsequent frames omit its decorations). It calls `set_waker` (daemon's frame wake, §3.4) unlocked so the broker damages every driven display (idle included) to redraw without them. Brokers without a frame wake (older than `RENDERER_FRAME_WAKE_MINOR`, or daemon failed to make one) are not woken: displays keep last decorations until damaged, including the display that drew them (§8, *Ticking theme modules keep frames coming*). Only re-installing a module starts one. Quarantine is daemon-local (broker not told), so a respawned/hot-reloaded daemon restaged by broker starts the module afresh and quarantines again on first trap.
- **Anti-UI-spoofing (`sandbox/anti_spoof.rs`):** `sanitize_decorations` strips `GlyphRun`, `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, any node carrying `shown_text` or a control anchor, undeclared layers, and foreground/chrome decorations overlapping `HostProtectedZones` (host text, control hit areas, all live client windows, panels, overlays, Mutator approval cards, and dialogs). `SandboxPlanePolicy::ExclusiveLock` (`ScenePlane::Exclusive`) runs no module code.
- **Pipeline accessibility overrides:** Over SeedDesk's composition pipeline only (not third-party Wayland/X11 client internals), `AccessibilityOverrides` strips custom `MaterialPass`es and ping-pong simulations under High contrast or `screen_effects_off`, and holds them still under Reduce motion. Sandbox runs nothing under High contrast and drops material and ambient-foreground decorations under Reduce motion or `screen_effects_off` (not Settings' "Screen effects" switch; [THEMING.md](THEMING.md#what-stops-a-themes-own-program)).
- **GPU-swatch readability verification (`theme_readability.rs`):** `evaluate_theme_readability` and `evaluate_theme_with_effects` render declared SeedDesk palette pairs as bounded swatches via `SceneRenderer`, built-in screen-effect passes, and living background (not custom WGSL `MaterialPass` shaders or third-party app pixels), measuring WCAG 2.1 contrast with High contrast off and on. Tests run every shipped theme both ways on CPU tier without GPU.
- **Atomic theme apply (`theme_bundle/`):** `ThemeBundleLoader` builds `PreparedThemeBundle` off-frame without touching the active theme: checks files/modules under theme budgets/origin, plans every SVG emblem, runs one `ThemeContentPreparer` (`theme_bundle/preparation.rs`) request to compile all materials, check the material-pass interface, and draw all emblems, instantiates the sandbox, and renders both readability reports.
  - *Repository content is prepared in a child:* SeedDesk's own themes prepare in-process on the shader compile worker. Repository themes' materials and emblems (all trust levels and previews) prepare in a short-lived `seeddesk-renderer` child (`theme_child.rs`): `/proc/self/exe --seeddesk-prepare-theme <fd>`, stdin memfd request, separate answer and stderr memfds, inheriting nothing else. Limits: `RLIMIT_AS` 512 MiB, `RLIMIT_CPU` 10 s (soft = hard → `SIGKILL`), `RLIMIT_FSIZE` = answer max, no core dump, `MALLOC_ARENA_MAX=1`, one work thread with 4 MiB stack (`THEME_PREPARATION_STACK_BYTES`), own session, `PR_SET_PDEATHSIG`. On Vulkan tier, it also runs `wgpu`'s `naga` passes on each material's normalized WGSL with Vulkan device facts from request (parse, validation, per-stage compaction, SPIR-V writes for both bounds-check choices) so panics/blow-ups happen in the child first; non-crashing errors refuse nothing. Crash, panic, stack overrun, or limit hit refuses the theme like any failed preparation: theme draws without its bundle, another theme's bundle drops at next vblank, journal logs reason + child stderr labelled `repository_text` cut at 4 KiB total, daemon keeps running (broker sees no death). `theme-prepare` waits on child pidfd, a `Wake` raised by a newer request after updating `latest` (wake for request's own sequence number ends nothing), and a stop `Flag` raised on worker drop; newer request or stop kills and reaps child with no outcome. Not a sandbox: runs SeedDesk's own code on content; daemon trusts its answer like its own compile threads.
  - *The answer is capped:* Each normalized WGSL and GLSL ES text ≤ 1 MiB; bundle total ≤ 16 MiB; each picture exactly `width × height × 4` bytes matching daemon's plan. Daemon checks memfd length before reading answer and each part's length before reading that part; refuses unparseable answers, wrong material/picture counts, any SPIR-V payload, or cap violations. Repository materials store no SPIR-V: Vulkan tier passes WGSL to `wgpu`, and disk shader cache (only other `spirv` reader) is not daemon's — repository materials must never enter it. Pipeline builder thread (passing answered WGSL to `wgpu`) gets 2× child's stack (`PIPELINE_THREAD_STACK_BYTES`).
  - *Commit:* `AtomicThemeSwitcher` stages it; `RendererServer` commits atomically on a single vblank during `SubmitFrame` (installing all new shaders/textures and removing old bundle's, or rolling back new ones to keep previous bundle active) and passes `ExclusiveLock` on the exclusive plane.
- **Live sandbox compositing (`seeddesk-renderer`, `server.rs`):** On `Normal` frames, renderer builds `frame_protected_zones` from retained tree and live surfaces, draws newest finished decorations from output's module instance (re-checked against those zones and frame accessibility settings), and requests next frame's; module never runs on drawing thread. `compose_theme_decorations` draws sanitized decorations from a one-frame tree copy under a reserved identity root in order: `Background`, desktop root, `WindowChromeDecoration`, `AmbientForeground` (retained tree never holds sandbox nodes). Desktop ID collision or tree-budget overflow drops that frame's decorations instead of a host node. `Exclusive` frames and High contrast draw no decorations. The administrator prompt arrives as a modal-plane `Normal` frame; desktop anchors each display's curtain for it, so sanitizer drops chrome/foreground decorations and the opaque curtain hides background ones. Canonical captures render the retained tree without decorations.

Section 8 lists what is wired and what is still open.

## 7. Performance telemetry contract (schema 8)

All additions to `crates/seeddesk-core/src/performance.rs` use `#[serde(default)]` without bumping `SNAPSHOT_SCHEMA = 8` and remain strictly content-free (never recording shader source text, hashes, asset-repository names, or forbidden JSON key `"name"`):

- **GPU passes:** `GpuPass` enum (`shell`, `windows`, `backdrop_blur`, `screen_effect`, `window_effect`, `living_background`, `particles`, `color_transform`, `capture`), `MeasurementReport.gpu_passes`, `<conn>.gpu` output tallies, `RenderDeviceReport.gpu_timing`, counters `gpu_timings_unavailable` / `gpu_timings_disjoint`. Render daemon frames use `<conn>.daemon_frame` and `<conn>.daemon_gpu` instead (`RendererPassTimings.completed_gpu`, read from render-done fences; see [PERFORMANCE.md](PERFORMANCE.md#gpu-time-and-program-compilation)).
- **Shader/pipeline compilation:** `Phase::GpuProgramPrepare`, `KeyedGroup::GpuProgram` (`gpu_programs`, keyed strictly by fixed program kind), counters `gpu_programs_compiled`, `gpu_program_cache_hits`, `gpu_program_compile_failures`.
- **Active theme context:** Generation reports `ThemeTag::{BuiltIn(String), AssetRepository, Unknown}` (validated by `valid_sample_name`); published in `Snapshot.appearance` (`theme_source`, `theme: Option<String>` built-in only, `screen_effect`, `window_effects`, `living_background`).
## 8. What the render engine does today

- **Foundations:** crates, renderer contract, busy-host pacing, retained scene, materials,
  sandbox, and atomic theme apply (sections 2–6).
- **The theme engine, live:** anti-spoofed sandbox compositing on `Normal`, `Exclusive`
  isolated (section 6). `seeddesk-renderer` receives frames (`submit_retained_scene_frame`) and client
  buffers only for outputs with `render_daemon_drives_kms_scanout` active (no blocking
  shadow double-rendering alongside broker GLES). Broker GLES (`src/compositor/rendering/`)
  stays intact for all other frames (`HeadlessSession`, VKMS, generations without a
  retained scene, missing/failed daemon); its two module-wide `allow(dead_code)`s
  (`linear.rs`, `color_encoding.rs`) cover only `Debug`/test-read members. Paper, Sci-Fi,
  and Conversation Pit ship Theme Bundles 2.0; Original has no bundle and stays byte for
  byte unchanged.
- **The render daemon drives the screen:**
  - *Live performance:* daemon frame-pacing, ring, and respawn fixes; an abandoned frame or
    pre-frame IPC error respawns the daemon off-loop instead of stalling a display.
  - *Zero-copy KMS scanout:* `RENDER_DAEMON_KMS_SCANOUT_WIRED = true`
    (`src/compositor/hardware/outputs.rs`). Outputs route frames to the daemon only while
    all scanout invariants hold (`Runtime::daemon_presentation`): KMS atomic commits scan
    out daemon swapchain BOs directly; `MemfdShm` frames copy into a broker-drawn texture
    (§3.5). All other frames use only broker GLES, never both.
  - *Off-thread bundle staging:* Group 9 `StageThemeBundle` (`renderer_protocol.rs`) names
    the active theme and, for asset-repo themes, its materialized bundle dir under
    `ASSET_THEME_BUNDLES_REL_DIR` (or preview). `RendererServer` prepares off the vblank
    submit thread and commits via `AtomicThemeSwitcher` (section 6).
  - *Built-in bundles:* broker chooses compiled-in effects independently of repository files,
    watches, and user decisions. Protocol minor 10 sends `BuiltIn` (ordinary bundles) or
    `BuiltInGranted` (exact embedded SHA-256 + effect inputs); daemon checks its own file
    before using those inputs; peers below minor 10 receive `Clear`
    ([built-in effects](THEMING.md#built-in-effects)).
  - *Asset-repository bundles:*
    - *Staging & protocol:* the installer publishes installed/previewed bundle files beside
      catalogue entries (`theme::repository::bundle_dir` / `preview_bundle_dir`, keyed by
      repository, id, exact commit). Generations supply reference, commit, and preview
      flag; broker independently resolves directory, repo trust, and external module
      approval, matching a watched package declaration to the person's exact decision
      before staging; frame path reads from memory
      ([theme decisions](ASSET_REPOSITORY_THEMES.md#recording-a-decision)). Protocol minor
      11 adds `AssetRepoGranted` (request digest distinguishes approvals and preview owners
      even with identical path/permissions); daemon verifies SHA-256 of parsed bytes before
      preparing content. Older repo modes confer no permissions; peers below minor 11
      receive `Clear` with no directory, including on replay and replacement-daemon warmup.
      Daemon strips forbidden layers, screen passes, and programs before
      `ThemeBundleLoader::prepare` can start a sandbox (external programs also require the
      approved module digest). Permissions follow the bundle through the worker and
      activate only on successful vblank. The first normal frame after a new request drops
      the old privileged bundle, module, and cached frames on every output even if the
      worker is busy or fails — including module-less screen passes and co-developed
      packages.
    - *Validation & budgets:* install and preview (`gate/theme_preview/bundle.rs`) run the
      renderer's exact apply checks and budgets — except preparation-child limits and
      answer caps (e.g., material compilation) apply only during renderer preparation — via
      shared `budgets_for_trust` (`seeddesk-appearance`). Installer uses broker apply trust
      (co-developed: approved; external: module the person approved at the exact approved
      commit); previews use broker draw trust from the same asset-repo list (listed
      co-developed -> co-developed; listed external, unlisted, or unreadable -> external,
      never approved), at the gate and again when Try publishes. Pre-read: no built-in
      module claim, module origin passes `WasmOriginPolicy::check_allowed` (external only
      when approved), assets <= `max_bundle_asset_count`. Per-file/aggregate: read up to
      declaration; kind size (WGSL material <= `MAX_MATERIAL_WGSL_BYTES`, 256 KiB; module
      <= `max_wasm_bytes`); total <= `max_bundle_total_bytes`; every asset in bundle order
      via `BundleBudgetTracker::add_bundle_asset` (SVG path data read by `seeddesk-scene`);
      module via `validate_wasm_header`. Budgets: SeedDesk/co-developed use
      `AssetDecodeBudgets::DEFAULT` (= `ThemeBundleSpec::validate`: 16 MiB
      textures/normal/roughness maps, 8 MiB fonts/meshes, 4 MiB sounds, 1 MiB SVG, 2 MiB
      module, 256 assets, 128 MiB total, 4096 px/side); external repos use
      `STRICT_UNTRUSTED` (half every size, 128 assets, 64 MiB total, 2048 px/side),
      refusing excess with a sentence naming the limit.
    - *Kept-theme & preview re-validation:* whenever recorded repo validation used another
      trust, approval, or SeedDesk build, each install pass first re-checks kept themes
      (`drop_themes_beyond_trust`), removing and reporting failures (keeping the last
      working version never retains a renderer-refused theme). Passing kept themes record
      exact commit + validator (`KeptTheme` in attempt record, surviving retried discovery)
      like fresh validations, avoiding re-reads while repo commit stays unreached;
      unreadable ones stay on presence checks and unrecorded (all files open before any
      read, so re-checks read nothing). Each pass (run on any asset-repo list change) then
      publishes the catalogue and withdraws previews failing current repo trust
      (`theme_preview::hold_preview_to_trust`): reads selection, removes preview whether or
      not the appearance service answers, and restores prior selection against the new
      catalogue (as when Try ends). `ended_preview` in attempt record — plus any inability
      to restore prior selection — stays in that repo's Settings status until Try publishes
      another preview, even when no pass reaches the repo. Passing preview bundles record
      their validator (`CheckedPreview::bundles`), re-reading showing previews only on
      preview, repo-trust, or build changes (approvals do not affect previews), plus any
      unreadable bundle alone.
  - *Crashing bundles are quarantined:* staged non-`Clear` bundles stay unverified on the
    broker (`daemon_host.rs`, keyed by theme name + bundle dir) until `FrameReady` reports
    `theme_settled: true` on a drawn `Normal` frame (covering off-thread prep, atomic
    vblank commit, first draw), re-arming on replay to a replacement or hot-reload
    candidate. Earlier daemon death quarantines the bundle, warms the replacement with
    `Original` (`Clear`), and stops staging it while quarantined (no crash loop). If the
    daemon dies/hangs owing an answer for a client buffer or desktop raster,
    `spared_theme` spares the unsettled bundle once (replayed and re-armed unverified); a
    second such death before settling quarantines it regardless of what was owed (daemon
    still runs part of the theme). Settling, staging another bundle, or quarantine clears
    the spare.
  - *Restart failing with a bundle retries without it:* if restart warmup onto a new
    renderer fails after taking the retained bundle, the broker withholds it
    (`withheld_theme`), retains Original, and retries once. If the retry takes over, the
    bundle is quarantined until Restart SeedDesk
    (`render_daemon_theme_bundle_quarantined`). Any other end (retry failure, or
    abandonment via `stop_old_renderer`, a committed candidate, or broker render mode)
    restores the bundle as retained, with failure proceeding to `restart_failed` (a broken
    renderer never costs the person's theme). Picking another theme during the retry drops
    `withheld_theme` so the pick stays retained regardless of outcome.
  - *Active theme hint:* every composition sets `GpuScene::theme_hint` (`ActiveThemeHint`,
    `retained_scene.rs`): theme reference, catalogue exact commit + preview flag
    (asset-repo themes), and real High contrast / Reduce motion overrides. Unlisted repo
    themes declare as Original so validation always passes. Updates even when scene nodes
    are unchanged; `manifest::desktop_appearance` carries it across migration.
  - *Live bundle scene nodes:* visible scenes derive ids bit for bit like the renderer
    loader (`bundle_shader_id` / `bundle_resource_id`: SHA-256 under tags `0x5EB5` /
    `0x5EBA`, salted past built-in effect ids). Living-background, surface
    (`MaterialInput::Backdrop`), and ping-pong (`MaterialInput::PingPong`) materials sit in
    the living-background layer (behind desktop art and all windows); screen-post materials
    sit in the screen-effect layer. Each output's lower-right corner renders the bundle's
    first SVG as a faint `Image` emblem (opacity 0.14; empty `source_rect` samples the full
    rasterized picture at any raster size) with a theme-drawn `VectorPath` frame; Sci-Fi
    and Conversation Pit add a flat-shaded 2.5D `Mesh3D` plinth under a fixed directional
    light. No bundle nodes draw for Original, `Exclusive`, credential prompts, High
    contrast, or Screen effects off; capture scenes carry the desktop living background,
    static desktop bundle materials, and corner accents while omitting `PingPongSim`
    pointer trails, `WaveField` simulations, and `ScreenPost` passes. A user-chosen picture/colour draws
    above the living-background layer, so bundle desktop materials are omitted while no
    display shows the theme's own background (`living_background::shows_built_in`) and
    corner accents on every display not showing it (`output_shows_built_in`); screen-post
    materials stay.
  - *Screen and pointer inputs:* each frame before drawing any scene,
    `material_input_limits` applies independent bundle permissions via
    `SceneRenderer::set_material_input_limits`. Without `read_screen`, `plan_custom_pass`
    gives screen passes no inputs (both slots transparent; working-target copy skipped).
    Without `read_pointer`, shader uniforms, animated bindings, and module input get zero
    pointer position/velocity; private-surface withholding overrides `read_pointer` on
    every output. Changes leave shader generation unchanged and invalidate idle reuse.
  - *Private input pauses external theme effects:* on every output showing
    `ScenePlane::Exclusive` or an administrator/credential prompt
    (`seeddesk_scene::AUTHENTICATION_CONTROL_ROLE`), the daemon suppresses every theme
    (built-in and external alike), setting `screen_effects_off` and stopping module ticks
    and decorations. On outputs showing a marked SeedDesk dialog, open card, private field,
    or On-screen Keyboard, the daemon applies that suppression only while an external Asset
    Repository theme is active or preparing; built-in themes and Original keep running
    across those non-exclusive surfaces. Idle reuse keys on effective overrides; without a
    module, scenes cache only logical private-input marks (invalidated per applied batch),
    while live card placements and viewport transforms apply afresh per output
    (`frame_protected_zones`, `server.rs`).
    - *Marks:* desktop anchors each dialog with `ControlAnchorNode` role
      `seeddesk_scene::DIALOG_CONTROL_ROLE` (and each administrator prompt curtain with
      `seeddesk_scene::AUTHENTICATION_CONTROL_ROLE`): `skin::dialog` -> `Painter::dialog_plate` ->
      `shown_text::record_dialog` -> `emit_private_input_marks`, covering every skin-drawn
      dialog. Mutator marks surfaces showing approval, question, or Quarantine cards, Merge
      Manager decision cards, or its open Take Over panel via `seeddesk-host-card-v1`
      (persistent header VM/Try/Merge buttons keep Original `TrustedSurface` layout and
      presentation-bound guards without declaring `host_card`), and
      Settings marks its window while Asset Repositories is open (`Desk::declare_host_card`).
      Card marks — and destroying a card marker (broker keeps committed answer until next
      buffer commit) — are double-buffered on surface commit, honoured only from Mutator
      and built-in Settings, and carried as `CompositedSurfacePlacement::shows_host_card`.
      Dialog/card marks arrive with their first visible frame (already free of external
      overlays). From manager v2, any client may
      call `set_sensitive_input` on its toplevel for a visible private field without caret,
      keyboard focus, or input method (same buffer-commit lifecycle, independent of card
      mark so clearing either keeps the other; consulted only for presented windows that
      used it). Suppression also covers windows of focused native `text-input-v3` fields
      declaring `Password`, `PIN`, `HiddenText`, or `SensitiveData` (broker checks
      committed type against actual keyboard focus) and every active field of the focused X
      server's bridge (XIM gives no field purpose); native apps declaring neither field nor
      card cannot be identified this way. Broker marks the whole window and its popups in
      the render snapshot; this flag only restricts effects and grants no authority to
      display a SeedDesk card. `DesktopTargetGeometry` carries field/card flags and
      desktop-laid-out marked-window rects even with geometry observation off, with no
      text. The first private composition supersedes a held text selection's old image
      without passing its release to a new control.
    - *Per-output vs global suppression:* while an external Asset Repository theme is active,
      broker omits the marked window's visual transform and, on displays a marked window
      reaches, window shaders/bends able to paint beyond another window (`window_snapshots_on`),
      and pauses shared screen effect, background program, and theme-declared particles on each
      reached display (`PrivateShown`, `src/compositor/windows.rs`); built-in themes and Original
      keep running there. SeedDesk's user-enabled pointer effects (Pointer Swing, Cursor
      Sleep, Pointer Companion, Dizzy, Comet, broker pointer particles) and built-in typing
      sparks (`ParticleEmitter::built_in` + streak counter) are decoupled from
      `private_input` and built-in bar notices so they keep running over Mutator windows, open
      cards, Settings pages, unfocused sensitive fields, ordinary shell dialogs, and bar notices
      (pausing on `ScenePlane::Exclusive`, administrator/credential prompts, and—for typing
      sparks—focused sensitive carets via `focused_caret_sensitive`; sparks render behind shell
      art, and the streak counter avoids overlapping visible bars and protected notice, dialog,
      and OSK plates).
      From `DesktopTargetGeometry::private_areas`
      (marked windows + popups), external Asset Repository themes pause pointer trails/clicks
      on reached displays, draped-window fabric where a window stands on one, concertina
      bends, theme programs (`theme_access`), and hover/title-bar animations, while built-in
      themes keep running across cards, fields, dialogs, On-screen Keyboard, and bar notices.
    - *Pre-composition masking:* because a private client commit can precede desktop's next
      composition, visible compositions mark decorative solid ranges in
      `GpuScene::scene_decorations` (each shaped box belongs to the range holding its
      ordering marker). While an external Asset Repository theme is active (or on
      `ScenePlane::Exclusive` / an administrator prompt), broker masks those slots without
      moving rasters/controls and keys cached shell art on the mask. The retained producer
      splits solid runs at those boundaries and tags them, their boxes, and extra hover/press
      animations above chrome with `DESKTOP_DECORATION_TAG`; when suppressing an external
      theme or on an exclusive/authentication frame, the daemon omits tagged children, live
      title-bar effects, and animated pointer flair from its frame copy, keeping the source
      tree for later deltas.
  - *Pointer stays private during input:* external Asset Repository themes with pointer
    permission receive zero pointer position/velocity through module, material inputs, and
    live animation bindings on all displays while any shows a marked dialog/field/card or the
    On-screen Keyboard — marked by desktop with `ControlAnchorNode` role
    `seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE`
    (`HostProtectedZones::shows_private_input`). Built-in themes keep reading the pointer on
    those non-exclusive surfaces, and every theme loses the pointer on `ScenePlane::Exclusive`
    or an administrator prompt (`AUTHENTICATION_CONTROL_ROLE`). Because desktop owns keyboard
    visibility and broker forwards its scene undecoded, the mark rides in the frame's tree;
    because a card may sit on a broker-drawn display, `SubmitFrame` also carries
    `host_card_shown` (broker's state across all shown windows). Afterwards the daemon
    withholds the pointer while at the exact last protected position (`pointer_withheld_at`),
    reporting the first different position however near the last key or answer;
    `pointer_withheld_at` is daemon-owned, survives theme changes, and is unset if the daemon
    drew no such frame or restarted since. Keyboard/dialog marks occupy a priority segment
    admitted ahead of all other nodes (`emit_private_input_marks`), so scenes never crowd
    them out and oversized scenes are replaced by them alone. `frame_seq` is each output
    instance's own tick count, never protocol message sequence.
  - *Reduce motion and bundle materials:* under Reduce motion, only
    `kept_under_reduce_motion` materials remain (drawn still) and no bundle node animates.
    Sci-Fi's grid sweeps with the clock; its phosphor trail follows the pointer.
  - *Bundle SVG emblems draw:* `ThemeBundleLoader::prepare` plans each bundle SVG; preparer
    rasterizes off the frame thread with `vello_cpu` (repo themes in their preparation
    child, whose early exit refuses the theme) at 2× size within bundle decode budgets;
    `commit_on_vblank` registers them via `register_raster_image` with the bundle.
  - *Static custom materials stay idle:* custom WGSL `MaterialPass` keeps drawing only with
    `ping_pong_id` or a time binding, and redraws on pointer motion only with pointer
    bindings. Paper's `paper-rag-fiber` and Conversation Pit's `pit-warm-weave` omit
    `mp.time`, `mp.pointer`, and `ping_pong_id`, so unchanged desktops reuse frames
    (`FrameStatus::ReusedIdle`) without vblank wakeups.
  - *Per-display simulations:* ping-pong pool keys by `(render_target_key, ping_pong_id)`,
    so each display steps its own target pair at its own size once per frame without
    sharing or reallocating.
  - *Multi-display passes:* custom material bounds may exceed the drawn display (like
    desktop materials). Targets hold only that display's slice, so every tier reads target
    subrect and destination rect from `CustomPassPlan::shown` (clipped once to the
    display); `uv` and `mp.rect` still measure full bounds.
  - *Per-display quality ladder:* each output keeps its own `QualityLadder`
    (`frame_timing::OutputFrameClock`) judged against its own refresh and draws at its own
    level. Unknown refresh
    (`refresh_mhz` 0) holds level instead of assuming 60 Hz. Step-ups have 60-frame
    probation: one overrun steps back and doubles next step-up headroom (max 960 frames).
    Zero-copy Vulkan frames time from frame start to the render-done `sync_file` signal
    time read on the output's next submission (its GPU work waits on no fence, §3.1),
    stepping down GPU-bound displays. Tests use
    `RendererServerConfig::scripted_frame_times`.
  - *Ticking theme modules keep frames coming:* `FrameReady::has_active_animations` counts
    a running `Normal`-plane theme module (`theme_module_animating`, `server.rs`;
    decorations render one frame after production), except on the lock screen, under High
    contrast, Reduce motion, or `screen_effects_off`, or when sandbox-quarantined. A frame
    that drew decorations of a module already quarantined at decision time counts as
    animating regardless of settings to request one clearing frame without them (no further
    frames under suppressed settings, frame wake or not). Because the module ticks
    alongside the frame, a trap after that check relies on the frame wake (§6) to schedule
    the clearing frame; without one under High contrast, Reduce motion, or
    `screen_effects_off`, stale decorations remain until display damage. Tests enforce
    deterministic ordering via `theme_module_ticks_within_frame` (tests only), awaiting the
    frame's tick before deciding.
  - *Theme preparation keeps no frames coming:* the preparation thread calls the daemon's
    frame waker (§3.4) after returning a prepared or refused theme to request the commit
    frame; pending preparation counts in `has_active_animations` only when the broker took
    no frame wake.
  - *Built-in effect ids:* `material_shader_id` clears `STILL_CLOCK_BIT` (63) and
    `GROUND_ONLY_BIT` (62) from a material URI's FNV-1a hash (matching `effects::name_hash`)
    so hash bits never draw an effect frozen or a background ground-only.
    `still_material_shader_id` sets bit 63 for still passes (non-moving living backgrounds;
    screen effects under Reduce motion or on battery). Multi-layer theme effects emit one
    `MaterialPass` per layer (`seeddesk:screen/<layer>`) with each layer's parameters.
- **Still open:** bundle `WindowEffect` materials (need a per-window transition binding).
