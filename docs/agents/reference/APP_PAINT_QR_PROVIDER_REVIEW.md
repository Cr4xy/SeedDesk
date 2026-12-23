# Internal QR provider review

Paint implements deliberate QR reading via a finite native mode and a read-only review panel; [QR_HANDOFF.md](APP_PAINT_QR_HANDOFF.md) describes the app contract.

## Native provider and ownership

The provider is system ZXing linked through Paint's MIT C++ shim. The app remains one runtime executable; each admitted Decode starts its own finite private mode (no idle decoder, network, camera or temporary image file is added).

- `build.rs`: uses system `pkg-config`, C++17 and `ar` to compile SeedDesk's MIT shim and link system ZXing/C++ libraries; installs nothing during build or launch.
- `native/qr_shim.cpp`: catches exceptions at its C ABI; `src/lib.rs` and `qr_native.rs` hold the reviewed `unsafe` boundary (the binary still forbids `unsafe` code; RAII owns returned allocations).
- `qr_provider.rs`: owns finite self-execution, framed I/O, cancellation and reaping; `main.rs` dispatches that mode before normal shell startup; `qr_review.rs` and `qr_panel.rs` own app integration and UI.

## Host requirements and memory

Native needs belong to `config/host-requirements.json` and Paint's standard-job inputs: ZXing headers/runtime, the actual C++ compiler/header/runtime packages, `pkg-config` and binary tools. Ubuntu/Mint use `libzxing-dev`/`libzxing3`; Arch uses `zxing-cpp` and its actual native closure. Both job-template expanders must carry build needs into production build/check, Clippy and Rust test builds (a dependent job does not inherit another job's host environment merely by depending on it). Keep parity fixtures and runtime test needs current when changing this boundary.

A versioned ZXing runtime alone cannot compile/link the shim: headers, a development library and `pkg-config` metadata are required. Diagnose declared inputs with `python3 scripts/host_requirements.py check --tier install`; host installation belongs to the person's ordinary explicit dependency-claim procedure.

Decoding holds one byte per selected pixel in both Paint's grayscale buffer and the helper's input, in addition to the existing picture; ZXing and result processing allocate further memory.

## Third-party notices and manual distribution review

ZXing (`Apache-2.0`), libzueci (`BSD-3-Clause`) and Unicode data notices are retained under `apps/paint/third-party/license-evidence/native/`. Arch's ZXing can also load Zint, libpng and zlib; actual selected inputs, not a package-wide label, decide the notice review. Keep exact notice provenance and header identities in `apps/paint/third-party/license-evidence/sources.json`; see [THIRD_PARTY.md](../../../THIRD_PARTY.md).

Standard build, production-check and test goals read retained notices, and app notice/license checks validate retained material rather than the complete final native link. Before distribution, review the actual compiler dependency list, linker map/inputs and exact executable's dynamic closure against matching notices (`readelf` alone misses compiled header/static material; GCC header Runtime Library Exception evidence remains with matching toolchain notices).

## Provider boundary

The provider borrows one-byte luminance pixels, requests QR, Micro QR and rMQR only, and uses `setMaxNumberOfSymbols(0)` to avoid ZXing's default symbol cutoff. Dimensions, products and block rounding must fit its signed-`int` representation; refuse unrepresentable input without truncating pictures, payloads or result lists. The private protocol checks magic/dimensions, one complete input and length-framed rows; scoped reader/writer threads drain pipes while `OwnedChild` retains the actual finite child through cancellation and reap.

`build.rs` records complete `-MD` header dependencies, recursively selected `pkg-config` files, direct native-library paths/canonical targets and tool executables. Changes to `PATH`, `PKG_CONFIG_PATH`, `PKG_CONFIG_LIBDIR` or `PKG_CONFIG_SYSROOT_DIR` invalidate the build; keep these inputs current after native upgrades. Known-QR fixtures have SeedDesk-owned payloads, material declarations and reproduction recipes; native/process tests cover actual decoding, raw payloads, representation bounds, framing and cancellation.
