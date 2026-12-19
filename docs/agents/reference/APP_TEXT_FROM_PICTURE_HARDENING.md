# Text from Picture: OCR hardening and large pictures

## OCR model arithmetic hardening

- RTen 0.26 multiplies model-declared dimensions/strides unchecked; without overflow checks, products and runtime storage-length validation can wrap, letting safe callers reach unchecked out-of-bounds accesses (tensor construction/indexing, Expand, padding, binary elementwise kernels, constant loading).
- Production release profile enables overflow checks for every lockfile RTen package, OCRS, and this app, with panic strategy `abort`: ordinary integer overflow terminates the OCR process before a wrapped size authorizes invalid access. Keep package overrides current on dependency upgrades; this does not repair upstream unchecked accesses or protect explicit wrapping arithmetic.
- `scripts/cargo.sh` owns the separate checked-test/Clippy compilation policy. The app retains ThinLTO and 16 codegen units; named package overrides stay active when the opt-in performance recipe disables global-profile overflow checks. Cargo's test harness unwinds even when the shipped executable aborts.
- Static/dynamic tensor-construction regressions supply shape `[65536, 65536, 65536, 65536]` and empty storage, require an arithmetic panic, never index the tensor, and carry no model fixture. `overflow-probe` runs them with global release checks and debug assertions disabled, ThinLTO, and 1 codegen unit to distinguish package hardening from wrapper checked-test defaults:
  ```sh
  make focused CMD='make -C apps/text-from-picture overflow-probe'
  ```
- Both models compile in via `include_bytes!` (hashes: `apps/text-from-picture/third-party/ocrs-models/NOTICE.md`); the app accepts pictures, not replacement model files.
- Outside overflow-check detection: per-axis `quantize_linear` lacks zero-point length validation, and `global_pool` can expose uninitialized output on zero-sized spatial dimensions. Replacing embedded models still requires reviewing runtime suitability.
- Opt-in `ocr.line` and `ocr.desktop` workloads read the ordinary OCR tests' rendered pictures, include embedded-model loading and inference (excluding fixture construction and PNG decoding), and assert recognized text ignoring whitespace; scale counts consecutive OCR conversions:
  ```sh
  make focused CMD='python3 scripts/performance.py run --select ocr. --scales 1 --samples 31 --exploratory'
  ```

## Picture storage and detector preparation

- OCRS 0.13 pads pictures smaller than the text detector's fixed input along an edge before resizing; RTen materializes that padded tensor. An 8×8,388,608 px source (or transpose) can request ~20–27 GB despite fitting the in-memory decoder. Never pass an unchecked source shape to that preparation path.
- Pictures within the in-memory decoder limit and padded-area check use the in-memory path; budget is 64 Mi pixels (`MAX_PIXELS`, `MAX_PREPARED_PIXELS`), computed as `max(height, detector height) * max(width, detector width)`. Header and EXIF-oriented dimensions both participate in routing; decoded dimensions are authoritative.
- Larger pictures use the shared indexed decoder: one operation-private, anonymous 0600 file (unlinked while open; released on helper close/kill) stores raster and codec planes under an owner-checked 0700 account cache directory—no pixel pathname, durable OCR cache, fsync, or idle retry.
- Accept only known local disk filesystems (ext2/3/4, XFS, Btrfs, F2FS, ZFS, bcachefs); refuse tmpfs, ramfs, and overlay (RAM-backed rasters retain the RAM hazard). Unavailable storage, I/O errors, and exhausted disk fail conversion explicitly.
- Store cache: shared 16 MiB (256 × 64 KiB blocks)—a cache bound only, not process RSS or kernel page cache (codec state, models, inference, geometry, normalized lines, and bounded detector inputs also consume memory).
- Decoding matches in-memory reconstruction rules: PNG (including Adam7), BMP (including RLE), first-frame GIF, ICO choice/masks, progressive/noninterleaved JPEG, and both WebP codecs. EXIF orientation uses inverse source indexing (no whole rotated copy); one global alpha/luma calculation chooses the same contrasting matte for every sampled region.
- Detection: one 600×800 overview (probability mask stays at overview extent) plus local regions (2048-px cores, 64-px halos). Merge source-coordinate geometry before one global layout pass; retain repeated text at separate coordinates.
- Recognition: sample complete line polygons directly from source (including page/polygon mask at the four half-pixel bilinear neighbors). Normalized line width is at most 2400; reduce proposed width to a floating-point normalization fixed point before source sampling so OCRS never silently resizes it again. Public float adapter retains small intensity-bias rounding and adds no byte quantization.
- Prohibited intermediates: no whole-source tensor, padded page, whole-line bounding-box raster, or concatenation of independently recognized tile strings.
- Source decoding, indexed I/O, proposal expansion, and line sampling add work; large conversions may genuinely time out or fail on slower/full machines. Desktop declares (`TEXT_FROM_PICTURE_TIMEOUT_MILLIS`, `TEXT_FROM_PICTURE_MAX_BYTES` in `crates/seeddesk-desktop/src/desktop/constants.rs`) and broker enforces the 20-second timeout and 256 KiB output bound. Bounded workspaces imply no fixed RSS, universal timing, detector recall, or perfect reading guarantee.
- Helper buffers the complete result before stdout; broker failure/cancellation retains the original selection and never inserts partial text. Repeated paste of the same copy reuses the broker's retained result without writing scratch.
- The paste helper has no memory controller or address-space limit of its own: keep the in-memory preparation guard, and never fall back on the large path to a full raster or whole-page intermediate in RAM.
